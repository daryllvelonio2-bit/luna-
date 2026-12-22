//! Everything the event loop does on a tick or a channel message.

use colored::Colorize;
use harness_core::SessionStore;
use tokio::sync::oneshot;

use super::super::helpers::redraw_transcript;
use super::super::prompts::prompt_approval_choice;
use super::super::prompts::prompt_sudo_password_dialog;
use super::super::render::{
    background_job_resume_prompt, background_subagent_resume_prompt, format_approval_verdict,
    format_elapsed_secs, format_job_notification, format_job_system_message,
    format_subagent_system_message, format_tool_call, right_aligned_user_message, TurnProcessItem,
};
use super::super::status::{refresh_antigravity_quota_owned, QUOTA_REFRESH_INTERVAL};
use super::super::turn::{can_auto_resume, drain_queue, launch_internal_turn};
use super::super::ui::{get_terminal_width, ChatUi, QUOTA_CLOCK_INTERVAL};
use super::state::{Env, KeyRx, ReplState};
use crate::commands::approval::ApprovalChoice;

/// Next idle wake for the quota countdown: one clock interval from `now`, but never
/// past the next timed quota fetch.
///
/// Idle loops sleep until their earliest deadline. A countdown shown in the status line
/// must be re-rendered every [`QUOTA_CLOCK_INTERVAL`] (its text turns over on a minute), so
/// this returns the earlier of the two rather than letting the fetch deadline hide the clock.
pub(super) fn quota_clock_deadline(
    quota_refreshed_at: std::time::Instant,
    now: std::time::Instant,
) -> std::time::Instant {
    (now + QUOTA_CLOCK_INTERVAL).min(quota_refreshed_at + QUOTA_REFRESH_INTERVAL)
}

/// Whether an animation tick must refresh the cached TUI snapshot.
///
/// `tui_snapshot` reads [`std::time::Instant::elapsed`] for every live timer (tool,
/// reasoning, compaction, distillation), but the TUI loop serves those from its cache
/// unless the snapshot version moved. A waiting tool produces no `notify_tui`, so without
/// a bump on every animation tick the elapsed readout freezes at its first paint while the
/// spinner (driven by the loop's own tick) keeps turning.
pub(super) fn animation_refreshes_snapshot(ui: &ChatUi) -> bool {
    ui.is_tui_mode()
}

/// Repaint every row at the new width: transcript, live turn rows, transient error, composer.
pub(super) fn reflow(env: &Env<'_>, st: &ReplState) {
    let Env {
        ui,
        in_flight_tools,
        ..
    } = env;
    let ReplState {
        turns,
        process_expanded,
        active_turn,
        current_query,
        ..
    } = st;
    crate::commands::clear_screen();
    redraw_transcript(turns, *process_expanded);
    if *active_turn {
        if !current_query.trim().is_empty() {
            println!();
            println!(
                "{}",
                right_aligned_user_message(current_query, get_terminal_width())
            );
        }
        let tools = in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for item in &tools {
            println!("{}", item.call_formatted);
            if !item.result_formatted.is_empty() {
                println!("{}", item.result_formatted);
            }
            for diff in &item.diff_lines {
                println!("{}", diff);
            }
        }
    }
    if let Some(ref err) = ui.transient_error() {
        println!();
        println!("{}", err);
    }
    ui.handle_resize();
}

/// The animation tick: settle the live region, refresh the quota, drain the queue, and run the
/// idle memory pass.
pub(super) fn animation(env: &mut Env<'_>, st: &mut ReplState) {
    let Env {
        ui,
        cred_manager,
        plan_mode,
        compacting,
        in_flight_tools,
        config,
        session_id,
        current_provider,
        current_model,
        web_bridge,
        approval_policy,
        ..
    } = env;
    let ReplState {
        turns,
        process_expanded,
        queue,
        current_cancel,
        active_turn,
        active_goal,
        current_query,
        turn_start,
        quota_refreshed_at,
        idle_pass,
        pending_job_turn,
        pending_delegate_turn,
        pending_images,
        ..
    } = st;
    ui.animate_tick();
    // In TUI mode `animate_tick` early-returns and nothing else bumps the snapshot
    // version while a tool merely waits, so the cached elapsed readouts would freeze.
    // Bump it here: the next frame re-reads every `started.elapsed()`.
    if animation_refreshes_snapshot(ui) {
        ui.notify_tui();
    }
    // The countdown is rendered from the bucket's reset time, so an idle composer — one
    // with no live rows to animate — paints nothing and would show a frozen clock.
    ui.refresh_quota_clock();
    // The same tick re-reads the account's quota once its snapshot has aged out. It is
    // spawned rather than awaited: a metered endpoint that is slow or down must never
    // be something the composer stalls behind.
    if quota_refreshed_at.elapsed() >= QUOTA_REFRESH_INTERVAL {
        *quota_refreshed_at = std::time::Instant::now();
        tokio::spawn(refresh_antigravity_quota_owned(
            ui.clone(),
            current_provider.clone(),
            current_model.clone(),
            cred_manager.clone(),
            Some(session_id.clone()),
        ));
    }
    // The queue's second drain path: a fold the user asked for ends without a turn-end
    // event, so the tick is what notices the agent is free and sends what was held.
    let lvl =
        harness_core::approval_policy_of(approval_policy).effective_level(config.tools.approval);
    let bridge_opt = web_bridge.as_ref();
    if !compacting.load(std::sync::atomic::Ordering::SeqCst) {
        if let Some(bridge) = bridge_opt {
            drain_queue(
                queue,
                ui,
                turns,
                *process_expanded,
                pending_images,
                plan_mode,
                bridge,
                session_id.as_str(),
                lvl,
                if plan_mode.load(std::sync::atomic::Ordering::SeqCst) {
                    "plan"
                } else {
                    "build"
                },
                in_flight_tools,
                current_cancel,
                current_query,
                turn_start,
                active_turn,
            );
        }
    }

    // A completion that arrived while the composer was busy waits for this tick.
    // A turn that started after the notification already replayed the stored
    // system message, so it covers the job and the flag is cleared rather than
    // starting a second, redundant turn.
    if let Some((pending_session, at)) = pending_job_turn.take() {
        if pending_session != session_id.as_str() {
            // The completion lives in the session it arrived in; a switch means this
            // loop's next turn would not replay it.
        } else if *active_turn && *turn_start > at {
            // A turn that started after the notification already replayed it.
        } else {
            let draft = ui
                .input_buf
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let images = pending_images
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len();
            if active_goal.is_none()
                && can_auto_resume(
                    *active_turn,
                    compacting.load(std::sync::atomic::Ordering::SeqCst),
                    queue.len(),
                    &draft,
                    images,
                    ui.modal_active(),
                    plan_mode.load(std::sync::atomic::Ordering::SeqCst),
                )
            {
                if let Some(bridge) = bridge_opt {
                    launch_internal_turn(
                        &background_job_resume_prompt(),
                        ui,
                        bridge,
                        session_id.as_str(),
                        lvl,
                        "build",
                        in_flight_tools,
                        current_cancel,
                        current_query,
                        turn_start,
                        active_turn,
                    );
                }
            } else {
                // Still busy: put it back unchanged so the next tick asks again.
                *pending_job_turn = Some((pending_session, at));
            }
        }
    }

    // The delegate twin of the block above: a subagent that finished while the composer was
    // busy gets its reacting turn here, on the same idle conditions.
    if let Some((pending_session, at)) = pending_delegate_turn.take() {
        if pending_session != session_id.as_str() {
            // Stored in the session it belongs to; a switch means this loop's next turn
            // would not replay it.
        } else if *active_turn && *turn_start > at {
            // A turn that started after the notification already replayed it.
        } else {
            let draft = ui
                .input_buf
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let images = pending_images
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len();
            if active_goal.is_none()
                && can_auto_resume(
                    *active_turn,
                    compacting.load(std::sync::atomic::Ordering::SeqCst),
                    queue.len(),
                    &draft,
                    images,
                    ui.modal_active(),
                    plan_mode.load(std::sync::atomic::Ordering::SeqCst),
                )
            {
                if let Some(bridge) = bridge_opt {
                    launch_internal_turn(
                        &background_subagent_resume_prompt(),
                        ui,
                        bridge,
                        session_id.as_str(),
                        lvl,
                        "build",
                        in_flight_tools,
                        current_cancel,
                        current_query,
                        turn_start,
                        active_turn,
                    );
                }
            } else {
                *pending_delegate_turn = Some((pending_session, at));
            }
        }
    }

    // The idle memory pass. A short session can end before the every-N-turns interval
    // fires, so once the conversation has been quiet for a while the tick runs one
    // pass over what is already there.
    let busy =
        *active_turn || compacting.load(std::sync::atomic::Ordering::SeqCst) || !queue.is_empty();
    if idle_pass.tick(
        turns.len(),
        busy,
        config.memory.background_idle_secs,
        std::time::Instant::now(),
    ) {
        // Web-only: memory passes run on the daemon; the classic tick only
        // notes idleness. The daemon's background saver owns the pass.
    }
}

/// A tool wants a verdict.
pub(super) async fn approval(
    env: &Env<'_>,
    key_rx: &mut KeyRx,
    maybe_approval: Option<(
        Option<String>,
        harness_core::ApprovalRequest,
        oneshot::Sender<harness_core::ApprovalDecision>,
    )>,
) {
    let Env {
        ui,
        in_flight_tools,
        ..
    } = env;
    let (_sid, request, mut decision_tx) = match maybe_approval {
        Some(pair) => pair,
        None => return,
    };

    if decision_tx.is_closed() {
        return;
    }

    // The popup owns the screen while it is up and gives it back on the way out; the
    // verdict below is what lands in the transcript.
    let choice = prompt_approval_choice(key_rx, &request, &mut decision_tx, ui).await;
    if matches!(choice, ApprovalChoice::AllSession) {
        // Sticky "approve all": approvals off for this session (approvals
        // only — the working mode is untouched).
        env.set_approvals_enabled(false);
    }
    let is_run = matches!(choice, ApprovalChoice::Once | ApprovalChoice::AllSession);
    let decision = if is_run {
        harness_core::ApprovalDecision::Run
    } else {
        harness_core::ApprovalDecision::Deny
    };
    if !is_run {
        let verdict_str = format_approval_verdict(false, &request);
        ui.emit_above(&verdict_str);
        in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(TurnProcessItem {
                tool_name: "approval".to_string(),
                call_formatted: verdict_str,
                result_formatted: String::new(),
                diff_lines: Vec::new(),
                output: String::new(),
                output_dropped: 0,
                arguments: None,
                duration_secs: None,
                is_error: false,
                diff_counts: None,
            });
    }
    if is_run {
        let args = request.arguments.clone();
        ui.start_activity(
            &format_tool_call(&request.tool, &args),
            &request.tool,
            &args,
        );
    }
    let _ = decision_tx.send(decision);
}

/// A tool wants the sudo password.
pub(super) async fn sudo(
    env: &Env<'_>,
    key_rx: &mut KeyRx,
    maybe_sudo: Option<(Option<String>, String, oneshot::Sender<Option<String>>)>,
) {
    let Env { ui, .. } = env;
    let (_sid, command, decision_tx) = match maybe_sudo {
        Some(pair) => pair,
        None => return,
    };

    // The dialog owns the screen while it is up (see `prompt_sudo_password_dialog`):
    // nothing to clear here, and it prints its own outcome on the way back.
    let password = prompt_sudo_password_dialog(key_rx, &command, ui).await;
    let _ = decision_tx.send(password);
}

/// The model wants a clarification.
pub(super) async fn clarify(
    env: &Env<'_>,
    key_rx: &mut KeyRx,
    maybe_clarify: Option<(
        Option<String>,
        crate::commands::clarify::ClarifyRequest,
        oneshot::Sender<crate::commands::clarify::ClarifyResponse>,
    )>,
) {
    let Env { ui, .. } = env;
    let (_sid, request, response_tx) = match maybe_clarify {
        Some(pair) => pair,
        None => return,
    };

    // Nothing is cleared and no box is drawn on the way out: the question is asked on
    // the alternate screen, which leaves the transcript and the composer untouched,
    // and the lines it records on the way back restore the composer themselves. A
    // second `draw_initial_box` here would draw a second box over the live one.
    let response = crate::commands::clarify::prompt_clarify_choice(key_rx, &request, ui).await;
    let _ = response_tx.send(response);
}

/// A background job finished: store it, show it, and start the turn that reacts to it.
pub(super) async fn job(
    env: &mut Env<'_>,
    st: &mut ReplState,
    maybe_job: Option<harness_core::tasks::JobCompletion>,
) {
    let Env {
        ui,
        store,
        plan_mode,
        compacting,
        in_flight_tools,
        session_id,
        web_bridge,
        approval_policy,
        config,
        ..
    } = env;
    let ReplState {
        queue,
        current_cancel,
        active_turn,
        active_goal,
        current_query,
        turn_start,
        pending_job_turn,
        pending_images,
        ..
    } = st;
    let Some(completion) = maybe_job else {
        return;
    };

    let is_ok = completion.status.starts_with("completed");
    let glyph = if is_ok {
        "✔".green().bold().to_string()
    } else {
        "✖".red().bold().to_string()
    };
    let notice = format_job_notification(
        &glyph,
        &completion.id,
        &completion.command,
        &completion.status,
        &format_elapsed_secs(completion.elapsed_secs),
    );

    // Store the full result before any turn can replay it. A turn already running
    // loaded its history before this row existed, which is what the deferred
    // auto-resume below is for; the next turn will see it either way.
    //
    // A job belongs to the session that started it: another session's completion is stored
    // in that session's transcript and wakes nothing here.
    let message = harness_core::Message::system(format_job_system_message(&completion));
    let owner = completion
        .session_id
        .clone()
        .unwrap_or_else(|| (*session_id).clone());
    let stored = match store.append(&owner, &message, false).await {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!("failed to store background job completion: {}", error);
            false
        }
    };
    if owner != **session_id {
        return;
    }
    ui.emit_above(&notice);

    // Only a stored completion can drive a turn: the model reads it from the replay,
    // and a turn started without that row would have nothing to react to. If the
    // write failed, the notice above is still there and the job remains pollable.
    if stored {
        let draft = ui
            .input_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let images = pending_images
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        if active_goal.is_none()
            && can_auto_resume(
                *active_turn,
                compacting.load(std::sync::atomic::Ordering::SeqCst),
                queue.len(),
                &draft,
                images,
                ui.modal_active(),
                plan_mode.load(std::sync::atomic::Ordering::SeqCst),
            )
        {
            let lvl = harness_core::approval_policy_of(approval_policy)
                .effective_level(config.tools.approval);
            if let Some(bridge) = web_bridge.as_ref() {
                launch_internal_turn(
                    &background_job_resume_prompt(),
                    ui,
                    bridge,
                    session_id.as_str(),
                    lvl,
                    "build",
                    in_flight_tools,
                    current_cancel,
                    current_query,
                    turn_start,
                    active_turn,
                );
            }
        } else {
            // Busy now: remember the moment and the session so the tick can act once
            // the composer is quiet, unless a turn started after it and replayed the
            // message.
            pending_job_turn.get_or_insert_with(|| (session_id.clone(), std::time::Instant::now()));
        }
    }
}

/// A delegated subagent finished: store its result, and start the turn that reacts to it.
///
/// The mirror of [`job`]. The one-line notice above the composer was already drawn by the
/// completion notifier; what was missing — and what this adds — is storing the child's full
/// result in the transcript and waking the parent session that spawned it when that session
/// is idle, instead of leaving the notice stranded in a steer queue nobody drains.
pub(super) async fn subagent(
    env: &mut Env<'_>,
    st: &mut ReplState,
    maybe_record: Option<harness_core::tools::delegate::SubagentTaskRecord>,
) {
    let Env {
        ui,
        store,
        steer_handle,
        plan_mode,
        compacting,
        in_flight_tools,
        session_id,
        web_bridge,
        approval_policy,
        config,
        ..
    } = env;
    let ReplState {
        queue,
        current_cancel,
        active_turn,
        active_goal,
        current_query,
        turn_start,
        pending_delegate_turn,
        pending_images,
        ..
    } = st;
    let Some(record) = maybe_record else {
        return;
    };

    let steer_text = format_subagent_system_message(&record);
    let message = harness_core::Message::system(&steer_text);
    let owner = record
        .parent_session
        .clone()
        .unwrap_or_else(|| (*session_id).clone());
    let stored = match store.append(&owner, &message, false).await {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!("failed to store subagent completion: {}", error);
            false
        }
    };
    if owner != **session_id || !stored {
        // Another session's child: stored in its own transcript, where its next turn
        // replays it. An unstored completion stays pollable via `delegate_task`.
        return;
    }
    if *active_turn {
        steer_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(steer_text);
        return;
    }
    let draft = ui
        .input_buf
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let images = pending_images
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len();
    if active_goal.is_none()
        && can_auto_resume(
            false,
            compacting.load(std::sync::atomic::Ordering::SeqCst),
            queue.len(),
            &draft,
            images,
            ui.modal_active(),
            plan_mode.load(std::sync::atomic::Ordering::SeqCst),
        )
    {
        let lvl = harness_core::approval_policy_of(approval_policy)
            .effective_level(config.tools.approval);
        if let Some(bridge) = web_bridge.as_ref() {
            launch_internal_turn(
                &background_subagent_resume_prompt(),
                ui,
                bridge,
                session_id.as_str(),
                lvl,
                "build",
                in_flight_tools,
                current_cancel,
                current_query,
                turn_start,
                active_turn,
            );
        }
    } else {
        pending_delegate_turn
            .get_or_insert_with(|| (session_id.clone(), std::time::Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The countdown wakes every clock interval; only a fetch that is due sooner
    /// (or already overdue) pulls the wake earlier — never the reverse.
    #[test]
    fn quota_clock_deadline_tracks_the_countdown_not_just_the_fetch() {
        let now = std::time::Instant::now();
        let fresh = now - std::time::Duration::from_secs(1);
        assert_eq!(
            quota_clock_deadline(fresh, now),
            now + QUOTA_CLOCK_INTERVAL,
            "a fresh snapshot still wakes to repaint the countdown"
        );

        let stale = now - QUOTA_REFRESH_INTERVAL - std::time::Duration::from_secs(5);
        assert_eq!(
            quota_clock_deadline(stale, now),
            stale + QUOTA_REFRESH_INTERVAL,
            "an overdue fetch is due now, ahead of the next countdown repaint"
        );

        let almost = now - QUOTA_REFRESH_INTERVAL + std::time::Duration::from_millis(400);
        assert_eq!(
            quota_clock_deadline(almost, now),
            almost + QUOTA_REFRESH_INTERVAL,
            "a fetch due within the interval wins over the interval"
        );
    }

    /// Every animation tick in TUI mode must dirty the snapshot: the elapsed
    /// readouts are derived at snapshot time, so a waiting tool (no `notify_tui`
    /// from anywhere else) would otherwise freeze at its first paint.
    #[test]
    fn an_animation_tick_in_tui_mode_refreshes_the_snapshot() {
        let ui = ChatUi::new(true);
        assert!(
            !animation_refreshes_snapshot(&ui),
            "classic mode paints the live region directly; no snapshot to refresh"
        );

        ui.set_tui_mode(true);
        assert!(animation_refreshes_snapshot(&ui));

        let before = ui.snapshot_version();
        ui.notify_tui();
        assert_eq!(
            ui.snapshot_version(),
            before + 1,
            "the tick's bump is what makes the TUI loop re-read elapsed times"
        );
    }

    /// The clock interval is the smooth path: sub-minute, so a minute-boundary
    /// turnover is picked up within a second, and far below the fetch interval.
    #[test]
    fn quota_clock_interval_is_smooth_and_below_the_fetch_interval() {
        assert_eq!(QUOTA_CLOCK_INTERVAL, std::time::Duration::from_secs(1));
        assert!(QUOTA_CLOCK_INTERVAL < QUOTA_REFRESH_INTERVAL);
        assert!(QUOTA_CLOCK_INTERVAL < std::time::Duration::from_secs(60));
    }
}
