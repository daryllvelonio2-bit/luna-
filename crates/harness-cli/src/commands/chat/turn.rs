//! The turn itself: what a submitted line does, and how a turn is started, queued and stopped.
//!
//! The Enter path, the queue drain and the queue pump all call [`launch_turn`], so prompt history,
//! plan-mode decoration, attached images and the spawn cannot drift apart between them.
//!
//! `use super::*;` would be shorter, but a module that says what it leans on is the point of the
//! split.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use colored::Colorize;
use tokio_util::sync::CancellationToken;

use super::render::{
    right_aligned_user_message, OutputBlockKind, TurnProcessItem, TurnRecord, TurnStats,
};
use super::ui::{get_terminal_width, ChatUi};
use harness_app::events::AppEvent;
use harness_core::{HarnessError, InterruptHandle, TurnOutcome, TurnToolCall};

use super::redraw_transcript;
use super::tui::web_bridge::WebBridge;

/// One mid-turn message the agent took: the line it appended and the partial output it cut short.
///
/// A user message always starts a new transcript record on replay, so the live view is split the
/// same way at turn end — otherwise resuming a session would show a different conversation from
/// the one the user just had.
#[derive(Debug, Clone)]
pub(super) struct InterruptNotice {
    pub text: String,
    pub reasoning: String,
    pub partial: String,
    /// How many tool rows existed when the message landed. The turn-end builder uses it to put
    /// each tool under the segment that ran it, matching how a resumed transcript replays.
    pub tool_count: usize,
    pub at: std::time::Instant,
}

/// Measured facts for the final segment of a finished turn.
///
/// Clock range is derived as `now − duration … now` at settle: `turn_start`
/// is a monotonic `Instant` threaded through ~15 launch sites, and the
/// derived range drifts from the true launch instant by less than the
/// settle path's own latency (sub-millisecond on the success path, where
/// duration comes from the daemon's measured `duration_ms`). Exactness
/// worth having lives in the seconds digits, which this preserves.
///
/// Tool count/time come from the items themselves (only items with a
/// measured duration count toward time; thinking rows are not tools).
/// Token fields stay `None` when the outcome reported no usage — unknown,
/// never zero.
pub(super) fn turn_stats(
    duration: std::time::Duration,
    usage: Option<&harness_core::TokenUsage>,
    rounds: Option<u32>,
    model_retries: u32,
    tool_items: &[TurnProcessItem],
    cost_usd: Option<f64>,
) -> TurnStats {
    let tool_count = tool_items
        .iter()
        .filter(|it| !it.is_thinking() && !it.is_assistant_text() && !it.is_user_message())
        .count();
    let tool_time: std::time::Duration = tool_items
        .iter()
        .filter(|it| !it.is_thinking() && !it.is_assistant_text() && !it.is_user_message())
        .filter_map(|it| it.duration_secs)
        .fold(std::time::Duration::ZERO, |acc, secs| {
            acc + std::time::Duration::from_secs_f32(secs.max(0.0))
        });
    let finished_at = chrono::Local::now();
    let started_at =
        finished_at.checked_sub_signed(chrono::Duration::from_std(duration).unwrap_or_default());
    TurnStats {
        started_at,
        finished_at: Some(finished_at),
        duration,
        prompt_tokens: usage.map(|u| u.prompt_tokens),
        completion_tokens: usage.map(|u| u.completion_tokens),
        cached_tokens: usage.map(|u| u.cached_tokens),
        rounds,
        model_retries,
        tool_count,
        tool_time,
        cost_usd,
    }
}

/// Build the records a finished turn contributes to the transcript.
///
/// With no interruptions this is exactly one record, as before. Each interruption closes the
/// segment before it: the partial reply (already marked by the core) stays under the user line it
/// answered, and the line that cut it short becomes the next turn's query.
///
/// `stats` belongs to the final segment only: per-segment tokens/rounds
/// are not tracked (the outcome reports whole-turn totals), and splitting
/// them would be invented precision. Earlier segments render bare.
#[allow(clippy::too_many_arguments)]
pub(super) fn turn_records(
    query: &str,
    interruptions: Vec<InterruptNotice>,
    turn_start: std::time::Instant,
    turn_duration: std::time::Duration,
    final_reasoning: Option<String>,
    final_tools: Vec<TurnToolCall>,
    final_tool_items: Vec<TurnProcessItem>,
    final_reply: String,
    stats: Option<TurnStats>,
) -> Vec<TurnRecord> {
    let mut records = Vec::with_capacity(interruptions.len() + 1);
    let mut segment_query = query.to_string();
    let mut segment_start = turn_start;
    let mut tool_cursor = 0;
    let had_interruptions = !interruptions.is_empty();
    for notice in interruptions {
        let reasoning = notice.reasoning.trim();
        let tool_end = notice.tool_count.min(final_tool_items.len());
        let segment_tools: Vec<TurnProcessItem> = final_tool_items[tool_cursor..tool_end]
            .iter()
            .filter(|it| !it.is_user_message())
            .cloned()
            .collect();
        tool_cursor = tool_end;
        let segment_reasoning = if segment_tools.iter().any(|it| it.is_thinking()) {
            None
        } else {
            (!reasoning.is_empty()).then(|| reasoning.to_string())
        };
        records.push(TurnRecord {
            user_query: std::mem::take(&mut segment_query),
            reasoning: segment_reasoning,
            tools: Vec::new(),
            tool_items: segment_tools,
            duration: notice.at.saturating_duration_since(segment_start),
            reply: notice.partial.trim().to_string(),
            command_output: false,
            stats: None,
        });
        segment_query = notice.text;
        segment_start = notice.at;
    }
    let final_segment_tools: Vec<TurnProcessItem> = final_tool_items[tool_cursor..]
        .iter()
        .filter(|it| !it.is_user_message())
        .cloned()
        .collect();
    let final_segment_reasoning = if final_segment_tools.iter().any(|it| it.is_thinking()) {
        None
    } else {
        final_reasoning
    };
    records.push(TurnRecord {
        user_query: segment_query,
        reasoning: final_segment_reasoning,
        // Once the turn is split, the header reads its tool names from the partitioned items:
        // keeping the whole turn's `tool_calls` here would stamp every call on the last segment.
        tools: if had_interruptions {
            Vec::new()
        } else {
            final_tools
        },
        tool_items: final_segment_tools,
        duration: turn_duration.saturating_sub(segment_start.saturating_duration_since(turn_start)),
        reply: final_reply,
        command_output: false,
        stats,
    });
    records
}

/// What a submitted line does when the agent may not be free to take it.
///
/// The rule a user can hold onto: a message sent while a turn is running redirects that turn and
/// goes out immediately — it stops the model call in flight, keeps what the model had already
/// produced, and continues the same turn. Waiting for the running turn to finish means the message
/// lands after work the user has already moved past. If a tool is running, the message waits for
/// the batch to finish rather than killing work the user did not ask to cancel. `/steer` remains
/// for guidance that should land *inside* the turn without stopping it, and a line typed while the
/// transcript is being folded waits, because a turn started mid-fold would be built on a history
/// that is about to be rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Submission {
    /// Nothing is in flight: start a turn.
    Turn,
    /// Cut the model call in flight short and hand this line to the same turn.
    Interrupt,
    /// Hold the line until the fold finishes; the queue pump sends it in order.
    Queue,
}

pub(super) fn submission(_line: &str, turn_active: bool, compacting: bool) -> Submission {
    if compacting {
        return Submission::Queue;
    }
    if turn_active {
        return Submission::Interrupt;
    }
    Submission::Turn
}

/// Echo a submitted message the way the current mode shows it, then start the turn that answers it.
///
/// One body for the Enter path, the queue drain and the queue pump, so all three send turns the
/// same way: prompt history, plan-mode decoration, attached images and the spawn itself cannot
/// drift apart between them.
#[allow(clippy::too_many_arguments)]
pub(super) fn launch_turn(
    query: &str,
    display: Option<&str>,
    ui: &ChatUi,
    turns: &[TurnRecord],
    process_expanded: bool,
    pending_images: &Arc<Mutex<Vec<String>>>,
    plan_mode: &std::sync::atomic::AtomicBool,
    bridge: &WebBridge,
    session_id: &str,
    approval_level: harness_core::ApprovalLevel,
    working_mode: &str,
    in_flight_tools: &Arc<Mutex<Vec<TurnProcessItem>>>,
    current_cancel: &mut CancellationToken,
    current_query: &mut String,
    turn_start: &mut std::time::Instant,
    active_turn: &mut bool,
) {
    let images = std::mem::take(&mut *pending_images.lock().unwrap_or_else(|e| e.into_inner()));
    let inlined_query = crate::commands::prompt_images::inline_image_paths(query);
    let mut q = inlined_query;
    if plan_mode.load(std::sync::atomic::Ordering::SeqCst) {
        q = format!(
            "[PLAN MODE ACTIVE: Formulate a detailed, step-by-step plan/blueprint. Do not attempt to modify files or execute mutating commands until the plan is approved.]\n\n{}",
            q
        );
    }
    let mode = if plan_mode.load(std::sync::atomic::Ordering::SeqCst) {
        "plan"
    } else {
        "build"
    };
    ui.clear_memory_notices();
    ui.set_turn_active(true);
    let display_query =
        crate::commands::prompt_images::strip_image_saved_paths(display.unwrap_or(query));
    if !ui.is_tui_mode() {
        if ui.is_attended {
            crate::commands::clear_screen();
            redraw_transcript(turns, process_expanded);
            println!();
            println!(
                "{}",
                right_aligned_user_message(&display_query, get_terminal_width())
            );
            ui.draw_initial_box();
        } else {
            ui.begin_block(OutputBlockKind::User);
            ui.emit_above(&right_aligned_user_message(
                &display_query,
                get_terminal_width(),
            ));
        }
    }
    *current_cancel = CancellationToken::new();
    *current_query = display_query;
    *turn_start = std::time::Instant::now();
    in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    ui.clear_live_state();
    let bridge = bridge.clone();
    let session_id = session_id.to_string();
    let working_mode_owned = working_mode.to_string();
    *active_turn = true;
    tokio::spawn(async move {
        let _ = bridge
            .set_session_approvals(&session_id, approval_level)
            .await;
        let _ = bridge
            .set_session_mode(&session_id, &working_mode_owned)
            .await;
        bridge.mark_session_busy(&session_id);
        if let Err(err) = bridge.send_message(&session_id, q, images, mode).await {
            bridge.emit_local_turn_failed(&session_id, err);
        }
    });
}

/// Start a turn the harness asked for itself, with no user line and no prompt history.
///
/// Used when a background job finishes: the completion is already stored as a system message and
/// the prompt starts with [`BACKGROUND_JOB_RESUME_PREFIX`], so replay hides both. `current_query`
/// is deliberately empty — the live view has nothing the user typed to show.
#[allow(clippy::too_many_arguments)]
pub(super) fn launch_internal_turn(
    prompt: &str,
    ui: &ChatUi,
    bridge: &WebBridge,
    session_id: &str,
    approval_level: harness_core::ApprovalLevel,
    working_mode: &str,
    in_flight_tools: &Arc<Mutex<Vec<TurnProcessItem>>>,
    current_cancel: &mut CancellationToken,
    current_query: &mut String,
    turn_start: &mut std::time::Instant,
    active_turn: &mut bool,
) {
    ui.clear_memory_notices();
    ui.set_turn_active(true);
    *current_cancel = CancellationToken::new();
    *current_query = String::new();
    *turn_start = std::time::Instant::now();
    in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    ui.clear_live_state();
    let bridge = bridge.clone();
    let session_id = session_id.to_string();
    let working_mode_owned = working_mode.to_string();
    let prompt = prompt.to_string();
    *active_turn = true;
    tokio::spawn(async move {
        let _ = bridge
            .set_session_approvals(&session_id, approval_level)
            .await;
        let _ = bridge
            .set_session_mode(&session_id, &working_mode_owned)
            .await;
        bridge.mark_session_busy(&session_id);
        if let Err(err) = bridge
            .send_message(&session_id, prompt, Vec::new(), "steer")
            .await
        {
            bridge.emit_local_turn_failed(&session_id, err);
        }
    });
}

/// Start a `/continue` wake: the agent resumes from the stored transcript
/// without any new user text being sent or stored.
///
/// The daemon mode is `"continue"`; the core ignores the message body for it
/// and replays the session as-is. The display line is only what the
/// transcript echoes for the wake (`/continue`), never a stored prompt.
#[allow(clippy::too_many_arguments)]
pub(super) fn launch_continue_turn(
    display: Option<&str>,
    ui: &ChatUi,
    turns: &[TurnRecord],
    process_expanded: bool,
    pending_images: &Arc<Mutex<Vec<String>>>,
    plan_mode: &std::sync::atomic::AtomicBool,
    bridge: &WebBridge,
    session_id: &str,
    approval_level: harness_core::ApprovalLevel,
    working_mode: &str,
    in_flight_tools: &Arc<Mutex<Vec<TurnProcessItem>>>,
    current_cancel: &mut CancellationToken,
    current_query: &mut String,
    turn_start: &mut std::time::Instant,
    active_turn: &mut bool,
) {
    // Pending images belong to the next *typed* prompt, not to a wake that
    // sends nothing new — leave them queued.
    let _ = pending_images;
    let _ = plan_mode;
    ui.clear_memory_notices();
    ui.set_turn_active(true);
    let display_query = display.unwrap_or("/continue").to_string();
    if !ui.is_tui_mode() {
        if ui.is_attended {
            crate::commands::clear_screen();
            redraw_transcript(turns, process_expanded);
            println!();
            println!(
                "{}",
                right_aligned_user_message(&display_query, get_terminal_width())
            );
            ui.draw_initial_box();
        } else {
            ui.begin_block(OutputBlockKind::User);
            ui.emit_above(&right_aligned_user_message(
                &display_query,
                get_terminal_width(),
            ));
        }
    }
    *current_cancel = CancellationToken::new();
    *current_query = display_query;
    *turn_start = std::time::Instant::now();
    in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    ui.clear_live_state();
    let bridge = bridge.clone();
    let session_id = session_id.to_string();
    let working_mode_owned = working_mode.to_string();
    *active_turn = true;
    tokio::spawn(async move {
        let _ = bridge
            .set_session_approvals(&session_id, approval_level)
            .await;
        let _ = bridge
            .set_session_mode(&session_id, &working_mode_owned)
            .await;
        bridge.mark_session_busy(&session_id);
        if let Err(err) = bridge
            .send_message(&session_id, String::new(), Vec::new(), "continue")
            .await
        {
            bridge.emit_local_turn_failed(&session_id, err);
        }
    });
}

/// Whether the composer is quiet enough for the harness to start a turn nobody typed.
///
/// Every input is a reason *not* to steal the turn: a running turn (the completion will be in the
/// next replay), a fold (the transcript is being rewritten), a queued message (the user already
/// has something to send), a draft or attached image (the user is mid-thought), a modal (the
/// screen is owned by a dialog), or plan mode (the agent must not act before a plan is approved).
/// A false answer only defers: the tick asks again when it is idle.
pub(super) fn can_auto_resume(
    turn_active: bool,
    compacting: bool,
    queued: usize,
    draft: &str,
    pending_images: usize,
    modal_active: bool,
    plan_mode: bool,
) -> bool {
    !turn_active
        && !compacting
        && queued == 0
        && draft.trim().is_empty()
        && pending_images == 0
        && !modal_active
        && !plan_mode
}

/// Hand lines the cancelled turn never got to take back to the queue the pump drains.
///
/// A message typed while a turn runs is held by the interrupt channel, and a hard cancel stops the
/// turn before its loop can drain that channel. The line was never part of the cancelled turn's
/// answer, so it belongs to the user: keeping it queued means stopping the agent continues with
/// what they had already asked for instead of swallowing it.
pub(super) fn requeue_held(held: Vec<String>, queue: &mut VecDeque<String>) -> usize {
    queue.extend(held);
    queue.len()
}

/// Stop the turn in flight and record it as cancelled: the body Ctrl+C, Escape and an interrupting
/// message all share, so the three cannot drift apart. Reports whether there was a turn to stop.
///
/// This is synchronous and non-blocking by design: it never awaits the daemon. The daemon's
/// `/interrupt` handler waits on the session runtime lock, which the running turn holds, so
/// awaiting its response stalls the whole event loop for as long as the turn takes to notice
/// the cancel — the visible Esc freeze. The remote interrupt is therefore spawned, the local
/// cancellation token is fired first (immediately visible to anything polling it), pending
/// user lines are requeued synchronously, and the cancelled transcript record + spinner stop
/// happen before returning. The context-token status refresh is likewise deferred to a
/// spawned task; the terminal `TurnFinished`/`TurnFailed` the daemon emits for the cancelled
/// turn is consumed later by the loop's remote-event arm and reconciles the record.
///
/// `redraw` is false when the caller is about to draw the transcript itself (an interrupting
/// message starts a new turn in the same handler): repainting here and again there would only
/// flicker the screen between two states the user never gets to read.
#[allow(clippy::too_many_arguments)]
pub(super) fn cancel_running_turn(
    active_turn: &mut bool,
    current_cancel: &CancellationToken,
    ui: &ChatUi,
    turns: &mut Vec<TurnRecord>,
    in_flight_tools: &Arc<Mutex<Vec<TurnProcessItem>>>,
    interruptions: &Arc<Mutex<Vec<InterruptNotice>>>,
    interrupt_handle: &InterruptHandle,
    steer_handle: &Arc<Mutex<VecDeque<String>>>,
    queue: &mut VecDeque<String>,
    turn_start: std::time::Instant,
    current_query: &str,
    process_expanded: bool,
    bridge: Option<&WebBridge>,
    session_id: &str,
    context_max: u32,
    redraw: bool,
) -> bool {
    if !*active_turn {
        return false;
    }
    *active_turn = false;
    // Fire the local cancel before anything else: it is the only signal that
    // does not round-trip, so the spinner and any local waiter stop now.
    current_cancel.cancel();
    // The remote interrupt must not block the loop: its handler waits on the
    // runtime lock the running turn holds until the cancel lands, so awaiting
    // it here would freeze input for the whole unwind. Spawn and forget —
    // failure surfaces only as the daemon turn failing to stop, which the
    // loop's later terminal event also reports.
    if let Some(bridge) = bridge {
        let bridge = bridge.clone();
        let sid = session_id.to_string();
        tokio::spawn(async move {
            let _ = bridge.interrupt_turn(&sid).await;
        });
    }
    // The loop owns the event receiver now: the daemon emits Interrupted /
    // TurnFinished for the cancelled turn, and that terminal event is
    // consumed (and completes/cancels the transcript record) by the loop's
    // remote-event arm. Here we only record the cancelled rows.
    // The line the user typed mid-turn is still held; the cancel stopped the turn before it could
    // be taken. Put it back in the queue so the pump sends it as the next turn instead of losing
    // it when the next `begin_turn` clears the channel.
    let held = interrupt_handle.take_leftover();
    if !held.is_empty() {
        ui.set_queue_depth(requeue_held(held, queue));
    }
    // Steers the cancelled turn never consumed (the core stops consuming
    // once the cancel lands) belong to the queue just like held lines: a
    // user redirect must survive the Esc that was pressed to make room for
    // it. Subagent notices are signal-only here — their completion path
    // owns the wake, as in `drain_leftover_steers` at normal turn end.
    let queue_before = queue.len();
    let _ = drain_leftover_steers(steer_handle, queue);
    if queue.len() != queue_before {
        ui.set_queue_depth(queue.len());
    }
    ui.set_turn_active(false);
    ui.stop_activity();
    ui.clear_live_state();
    let current_tools =
        std::mem::take(&mut *in_flight_tools.lock().unwrap_or_else(|e| e.into_inner()));
    let interruptions =
        std::mem::take(&mut *interruptions.lock().unwrap_or_else(|e| e.into_inner()));
    // A recorded notice means a mid-turn message was delivered into this
    // turn; if the cancel landed before a model call acted on it, nothing
    // above requeued it (it is already in the transcript). Remembered here
    // so the resume prompt below can close that gap exactly once.
    let had_interruptions = !interruptions.is_empty();
    let turn_dur = turn_start.elapsed();

    turns.extend(turn_records(
        current_query,
        interruptions,
        turn_start,
        turn_dur,
        None,
        Vec::new(),
        current_tools.clone(),
        "✖ Cancelled".to_string(),
        Some(turn_stats(turn_dur, None, None, 0, &current_tools, None)),
    ));

    // Delivered-but-unacted message + empty queue: queue one internal resume
    // turn (the idle pump launches it next tick) so the redirect the user
    // interrupted for actually gets answered. When the queue already holds
    // a requeued line, that turn's replay includes the delivered message —
    // no synthetic prompt needed.
    if had_interruptions && queue.is_empty() {
        queue.push_back(super::render::interrupted_message_resume_prompt());
        ui.set_queue_depth(queue.len());
    }

    if !ui.is_tui_mode() {
        if ui.is_attended {
            if redraw {
                crate::commands::clear_screen();
                redraw_transcript(turns, process_expanded);
                ui.draw_initial_box();
            }
        } else {
            println!("{}", "✖ Cancelled".red());
        }
    }

    if redraw {
        // Refresh the context meter off the cancel path: fetching session
        // state is a network round-trip, and Esc must return to the loop
        // immediately. Paint with the last known count now; the spawned
        // fetch corrects it.
        ui.update_status(ui.current_context_used(), context_max);
        if let Some(bridge) = bridge {
            let bridge = bridge.clone();
            let sid = session_id.to_string();
            let ui = ui.clone();
            tokio::spawn(async move {
                let context_used = bridge
                    .fetch_session_state(&sid)
                    .await
                    .ok()
                    .and_then(|v| v.get("context_tokens").and_then(|t| t.as_u64()))
                    .unwrap_or(0) as u32;
                ui.update_status(context_used, context_max);
            });
        }
    }
    true
}

/// Send the next queued message, if there is one and nothing is in the way.
///
/// Called when a turn ends and from the animation tick: the tick is what unblocks a queue built up
/// during a fold the user asked for, because that fold produces no turn-end event to drain it.
#[allow(clippy::too_many_arguments)]
pub(super) fn drain_queue(
    queue: &mut VecDeque<String>,
    ui: &ChatUi,
    turns: &[TurnRecord],
    process_expanded: bool,
    pending_images: &Arc<Mutex<Vec<String>>>,
    plan_mode: &std::sync::atomic::AtomicBool,
    bridge: &WebBridge,
    session_id: &str,
    approval_level: harness_core::ApprovalLevel,
    working_mode: &str,
    in_flight_tools: &Arc<Mutex<Vec<TurnProcessItem>>>,
    current_cancel: &mut CancellationToken,
    current_query: &mut String,
    turn_start: &mut std::time::Instant,
    active_turn: &mut bool,
) {
    if *active_turn {
        return;
    }
    let Some(next_query) = queue.pop_front() else {
        return;
    };
    ui.set_queue_depth(queue.len());
    launch_turn(
        &next_query,
        None,
        ui,
        turns,
        process_expanded,
        pending_images,
        plan_mode,
        bridge,
        session_id,
        approval_level,
        working_mode,
        in_flight_tools,
        current_cancel,
        current_query,
        turn_start,
        active_turn,
    );
}

/// A command the composer itself acts on, as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ComposerCommand {
    /// `/queue <text>`: hold the text until the turn in flight is over.
    Queue(String),
    /// `/steer <text>`: insert the text right after the next model call.
    Steer(String),
    /// `/interrupt [message]`: with a message, soft-cancel the call in flight
    /// and deliver the text as the next round (the agent drains it); bare,
    /// hard-stop the turn.
    Interrupt(String),
    /// `/goal stop|cancel|off`: stop an active autonomous goal loop (and cancel its running turn).
    GoalStop,
    /// `/goal` or `/goal status`: inspect active autonomous goal loop status without waiting on turns.
    GoalStatus,
    /// `/queue` with no message: say how to use it.
    QueueUsage,
    /// `/steer` with no guidance: say how to use it.
    SteerUsage,
}

/// Parse a submitted line as one of the commands the composer acts on.
///
/// The name has to be the whole first word, so `/queued` and `/interrupts` stay ordinary prompts
/// instead of near-misses of these. Anything that is not one of them is `None` and travels the
/// normal path.
pub(super) fn composer_command(line: &str) -> Option<ComposerCommand> {
    let (name, arg) = match line.split_once(|c: char| c.is_whitespace()) {
        Some((name, arg)) => (name, arg.trim()),
        None => (line, ""),
    };
    match name {
        "/queue" => Some(if arg.is_empty() {
            ComposerCommand::QueueUsage
        } else {
            ComposerCommand::Queue(arg.to_string())
        }),
        "/steer" => Some(if arg.is_empty() {
            ComposerCommand::SteerUsage
        } else {
            ComposerCommand::Steer(arg.to_string())
        }),
        "/interrupt" => Some(ComposerCommand::Interrupt(arg.to_string())),
        "/goal"
            if arg.eq_ignore_ascii_case("stop")
                || arg.eq_ignore_ascii_case("cancel")
                || arg.eq_ignore_ascii_case("off") =>
        {
            Some(ComposerCommand::GoalStop)
        }
        "/goal" if arg.is_empty() || arg.eq_ignore_ascii_case("status") => {
            Some(ComposerCommand::GoalStatus)
        }
        _ => None,
    }
}

/// `/queue`, `/steer` and `/interrupt`: the commands that reach into the chat loop's own machinery.
///
/// They are handled here rather than in `execute_slash_command` because what they act on belongs to
/// this loop and nowhere else — the queue the turn-end pumps, the steer handle the agent drains
/// between model calls, and the cancellation token of the turn in flight. Returns true when the
/// line was one of them, so the caller can stop before the command menu sees it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_composer_command(
    line: &str,
    queue: &mut VecDeque<String>,
    steer_handle: &Arc<Mutex<VecDeque<String>>>,
    ui: &ChatUi,
    active_turn: &mut bool,
    active_goal: &mut Option<harness_core::GoalRunState>,
    current_cancel: &CancellationToken,
    interrupt_handle: &InterruptHandle,
    turns: &mut Vec<TurnRecord>,
    in_flight_tools: &Arc<Mutex<Vec<TurnProcessItem>>>,
    interruptions: &Arc<Mutex<Vec<InterruptNotice>>>,
    turn_start: std::time::Instant,
    current_query: &str,
    process_expanded: bool,
    bridge: Option<&WebBridge>,
    session_id: &str,
    context_max: u32,
) -> bool {
    let Some(command) = composer_command(line) else {
        return false;
    };

    match command {
        ComposerCommand::Queue(text) => {
            let thinking = *active_turn;
            queue.push_back(text);
            ui.set_queue_depth(queue.len());
            if !ui.is_tui_mode() {
                ui.emit_above(&format!(
                    "{} Queued ({} waiting) — {}",
                    "⏸".yellow().bold(),
                    queue.len(),
                    if thinking {
                        "sent when the turn in flight finishes".to_string()
                    } else {
                        "Luna is idle, so it goes out on the next turn".to_string()
                    }
                ));
            }
        }
        ComposerCommand::Steer(text) => {
            if let Some(bridge) = bridge {
                let sid = session_id.to_string();
                let t = text.clone();
                let b = (*bridge).clone();
                tokio::spawn(async move {
                    let _ = b.send_message(&sid, t, Vec::new(), "steer").await;
                });
            }
            steer_handle
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(text.clone());
            if *active_turn {
                let line = format!("{} Steered into active turn: {}", "⏩".cyan().bold(), text);
                in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(TurnProcessItem::user_message(format!("Steer: {text}")));
                ui.emit_above(&line);
            } else {
                ui.emit_above(&format!(
                    "{} Steer queued — delivered right after the next turn's first model call: {}",
                    "⏩".cyan().bold(),
                    text.dimmed()
                ));
            }
        }
        ComposerCommand::Interrupt(text) if !text.is_empty() => {
            // Soft interrupt WITH message: cancel the call in flight and let
            // the agent drain the text as the next round. Web route goes
            // through the daemon's redirect mode (its default branch deposits
            // into the agent interrupt queue); local route interrupts directly.
            // Bare /interrupt (empty text) keeps the hard-stop path below.
            if let Some(bridge) = bridge {
                let sid = session_id.to_string();
                let t = text.clone();
                let b = (*bridge).clone();
                tokio::spawn(async move {
                    let _ = b.send_message(&sid, t, Vec::new(), "redirect").await;
                });
                if *active_turn {
                    in_flight_tools
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(TurnProcessItem::user_message(format!("Interrupt: {text}")));
                }
                ui.emit_above(&format!(
                    "{} Interrupted with message: {}",
                    "⏩".cyan().bold(),
                    text
                ));
            } else {
                match interrupt_handle.interrupt(&text) {
                    harness_core::InterruptOutcome::Streaming => {
                        if *active_turn {
                            in_flight_tools
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push(TurnProcessItem::user_message(format!("Interrupt: {text}")));
                        }
                        ui.emit_above(&format!(
                            "{} Interrupted with message: {}",
                            "⏩".cyan().bold(),
                            text
                        ));
                    }
                    harness_core::InterruptOutcome::Queued => {
                        ui.emit_above(&format!(
                            "{} Interrupt held until the running tool finishes: {}",
                            "⏸".yellow().bold(),
                            text
                        ));
                    }
                    harness_core::InterruptOutcome::Idle => {
                        ui.emit_above(&format!(
                            "{} Nothing to interrupt — Luna is not thinking",
                            "•".dimmed()
                        ));
                    }
                }
            }
        }
        ComposerCommand::Interrupt(_) => {
            if active_goal.take().is_some() {
                ui.set_goal_status(None);
            }
            let cancelled = cancel_running_turn(
                active_turn,
                current_cancel,
                ui,
                turns,
                in_flight_tools,
                interruptions,
                interrupt_handle,
                steer_handle,
                queue,
                turn_start,
                current_query,
                process_expanded,
                bridge,
                session_id,
                context_max,
                true,
            );
            if !cancelled {
                ui.emit_above(&format!(
                    "{} Nothing to interrupt — Luna is not thinking",
                    "•".dimmed()
                ));
            }
        }
        ComposerCommand::GoalStop => {
            if let Some(goal) = active_goal.take() {
                ui.set_goal_status(None);
                let _ = cancel_running_turn(
                    active_turn,
                    current_cancel,
                    ui,
                    turns,
                    in_flight_tools,
                    interruptions,
                    interrupt_handle,
                    steer_handle,
                    queue,
                    turn_start,
                    current_query,
                    process_expanded,
                    bridge,
                    session_id,
                    context_max,
                    true,
                );
                ui.emit_above(&format!(
                    "{} Goal loop stopped after iteration {}/{}: {}",
                    "✔".green().bold(),
                    goal.iteration,
                    goal.max_iterations,
                    goal.objective.dimmed()
                ));
            } else {
                ui.emit_above(&format!("{} No active goal loop.", "•".dimmed()));
            }
        }
        ComposerCommand::GoalStatus => {
            super::commands::emit_goal_status(ui, active_goal.as_ref());
        }
        ComposerCommand::QueueUsage => {
            ui.emit_above(&format!(
                "{} Usage: /queue <message> — held until the turn in flight finishes",
                "•".dimmed()
            ));
        }
        ComposerCommand::SteerUsage => {
            ui.emit_above(&format!(
                "{} Usage: /steer <guidance> — inserted right after the next model call",
                "•".dimmed()
            ));
        }
    }
    true
}

/// Partition any steering entries left un-drained when a turn finished: user `/steer`
/// entries are pushed onto `queue` (so `drain_queue` runs them), while subagent completion
/// notices (already persisted in the session store) signal the caller to wake or defer.
pub(super) fn drain_leftover_steers(
    steer_handle: &Arc<Mutex<VecDeque<String>>>,
    queue: &mut VecDeque<String>,
) -> bool {
    let leftover: Vec<String> = steer_handle
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    if leftover.is_empty() {
        return false;
    }
    let mut has_subagent = false;
    let mut user_steers = Vec::new();
    for entry in leftover {
        if entry.starts_with(super::render::BACKGROUND_SUBAGENT_RESUME_PREFIX) {
            has_subagent = true;
        } else {
            user_steers.push(entry);
        }
    }
    if !user_steers.is_empty() {
        queue.push_back(user_steers.join("\n\n"));
    }
    has_subagent
}

// ---------------------------------------------------------------------------
// Web-only remote turns (classic REPL + piped)
// ---------------------------------------------------------------------------

/// Build a `TurnOutcome` from a `TurnFinished` event. Tool rows are rebuilt
/// by the observer from live events; usage comes straight from the daemon.
#[allow(clippy::too_many_arguments)]
pub(super) fn outcome_from_turn_finished(
    reply: String,
    prompt_tokens: u32,
    completion_tokens: u32,
    cached_tokens: u32,
    model_calls: u32,
    model_retries: u32,
    duration_ms: u64,
    handoff: Option<harness_core::TurnHandoff>,
) -> TurnOutcome {
    TurnOutcome {
        reply,
        reasoning: None,
        tool_calls: Vec::new(),
        replayed: None,
        usage: Some(harness_core::TokenUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
            cached_tokens,
        }),
        duration_ms,
        model_calls,
        model_retries,
        handoff,
    }
}

/// Await one remote turn: send via bridge, then drain `AppEvent`s until
/// `TurnFinished`/`TurnFailed` for this session. Live events are fed to the
/// observer if given. Returns the finished outcome or a harness error.
pub(super) async fn run_remote_turn_owned(
    bridge: &WebBridge,
    session_id: &str,
    message: String,
    images: Vec<String>,
    mode: &str,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    observer: Option<Arc<dyn Fn(harness_core::AgentEvent) + Send + Sync>>,
) -> Result<TurnOutcome, HarnessError> {
    bridge.mark_session_busy(session_id);
    bridge
        .send_message(session_id, message, images, mode)
        .await
        .map_err(HarnessError::ConfigurationError)?;
    loop {
        let Some(evt) = rx.recv().await else {
            return Err(HarnessError::ConfigurationError(
                "luna web event stream closed".to_string(),
            ));
        };
        if evt.session_id() != session_id {
            continue;
        }
        if let Some(obs) = &observer {
            if let Some(agent_evt) =
                crate::commands::chat::tui::actions::app_event_to_agent_event_pub(&evt)
            {
                obs(agent_evt);
            }
        }
        match evt {
            AppEvent::TurnFinished {
                reply,
                duration_ms,
                prompt_tokens,
                completion_tokens,
                cached_tokens,
                model_calls,
                model_retries,
                handoff,
                ..
            } => {
                return Ok(outcome_from_turn_finished(
                    reply,
                    prompt_tokens,
                    completion_tokens,
                    cached_tokens,
                    model_calls,
                    model_retries,
                    duration_ms,
                    handoff,
                ));
            }
            AppEvent::TurnFailed { error, .. } => {
                return Err(HarnessError::ConfigurationError(error));
            }
            AppEvent::Interrupted { .. } => {
                return Err(HarnessError::Cancelled);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod cancel_running_turn_tests {
    #![allow(clippy::type_complexity)]

    use super::*;

    fn harness() -> (
        ChatUi,
        Arc<Mutex<Vec<TurnProcessItem>>>,
        Arc<Mutex<Vec<InterruptNotice>>>,
        Arc<InterruptHandle>,
        Arc<Mutex<VecDeque<String>>>,
    ) {
        (
            ChatUi::new(false),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(InterruptHandle::new()),
            Arc::new(Mutex::new(VecDeque::new())),
        )
    }

    /// The Esc freeze regression: cancel returns synchronously with the
    /// local token already fired, the cancelled record already recorded,
    /// and the held mid-turn line preserved in the queue — no await, no
    /// join, no daemon round-trip on the path. `bridge: None` keeps the
    /// test off the network entirely; the ordering assertions are what
    /// pin the non-blocking contract.
    #[test]
    fn cancel_returns_synchronously_with_pending_preserved() {
        let (ui, in_flight, interruptions, interrupt_handle, steer_handle) = harness();
        ui.set_turn_active(true);
        let mut active_turn = true;
        let cancel = CancellationToken::new();
        let mut turns: Vec<TurnRecord> = Vec::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        let start = std::time::Instant::now();

        // A steer the dead turn never consumed. (The held-redirect path —
        // `InterruptHandle::take_leftover` — is covered by
        // `requeue_held`'s tests in `chat::tests`; it needs an active
        // turn on the handle, which this synchronous test does not run.)
        steer_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back("a steer that never landed".to_string());

        let cancelled = cancel_running_turn(
            &mut active_turn,
            &cancel,
            &ui,
            &mut turns,
            &in_flight,
            &interruptions,
            &interrupt_handle,
            &steer_handle,
            &mut queue,
            start,
            "the original question",
            false,
            None,
            "test-session",
            200_000,
            false,
        );

        assert!(cancelled, "an active turn reports itself cancelled");
        assert!(!active_turn, "active flag drops before return");
        assert!(cancel.is_cancelled(), "local token fired before return");
        assert!(!ui.turn_active(), "spinner hint stops before return");
        assert_eq!(turns.len(), 1, "cancelled record lands synchronously");
        assert_eq!(turns[0].user_query, "the original question");
        assert_eq!(turns[0].reply, "✖ Cancelled");
        assert!(
            queue.iter().any(|q| q == "a steer that never landed"),
            "unconsumed steer survives the cancel: {queue:?}"
        );
    }

    #[test]
    fn a_second_cancel_is_a_noop_and_preserves_the_queue() {
        let (ui, in_flight, interruptions, interrupt_handle, steer_handle) = harness();
        let mut active_turn = true;
        let cancel = CancellationToken::new();
        let mut turns: Vec<TurnRecord> = Vec::new();
        let mut queue: VecDeque<String> = VecDeque::from(["queued follow-up".to_string()]);
        let start = std::time::Instant::now();

        assert!(cancel_running_turn(
            &mut active_turn,
            &cancel,
            &ui,
            &mut turns,
            &in_flight,
            &interruptions,
            &interrupt_handle,
            &steer_handle,
            &mut queue,
            start,
            "q",
            false,
            None,
            "test-session",
            200_000,
            false,
        ));
        let queue_after_first: Vec<String> = queue.iter().cloned().collect();
        let turns_after_first = turns.len();

        assert!(
            !cancel_running_turn(
                &mut active_turn,
                &cancel,
                &ui,
                &mut turns,
                &in_flight,
                &interruptions,
                &interrupt_handle,
                &steer_handle,
                &mut queue,
                start,
                "q",
                false,
                None,
                "test-session",
                200_000,
                false,
            ),
            "second Esc reports nothing to cancel"
        );
        assert_eq!(turns.len(), turns_after_first, "no duplicate record");
        assert_eq!(
            queue.iter().cloned().collect::<Vec<_>>(),
            queue_after_first,
            "queue untouched by the second press"
        );
        assert_eq!(
            queue.front().map(String::as_str),
            Some("queued follow-up"),
            "pending user message preserved across both presses"
        );
    }

    #[test]
    fn cancel_without_an_active_turn_does_nothing() {
        let (ui, in_flight, interruptions, interrupt_handle, steer_handle) = harness();
        let mut active_turn = false;
        let cancel = CancellationToken::new();
        let mut turns: Vec<TurnRecord> = Vec::new();
        let mut queue: VecDeque<String> = VecDeque::new();

        assert!(!cancel_running_turn(
            &mut active_turn,
            &cancel,
            &ui,
            &mut turns,
            &in_flight,
            &interruptions,
            &interrupt_handle,
            &steer_handle,
            &mut queue,
            std::time::Instant::now(),
            "q",
            false,
            None,
            "test-session",
            200_000,
            false,
        ));
        assert!(!cancel.is_cancelled(), "idle cancel fires no token");
        assert!(turns.is_empty(), "idle cancel records nothing");
    }
}
