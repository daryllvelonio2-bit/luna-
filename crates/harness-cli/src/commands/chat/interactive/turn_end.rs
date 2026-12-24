//! What a finished turn leaves behind: the transcript record, the redraw and the queue pump.

use colored::Colorize;
use harness_core::HarnessError;

use super::super::helpers::redraw_transcript;
use super::super::render::{reply_for_display, LUNA_LABEL};
use super::super::todo;
use super::super::turn::{drain_queue, launch_internal_turn, turn_records};
use super::state::{Env, ReplState};
use crate::commands::context_window::context_window;
use harness_core::{GoalRunState, GoalVerdict};

/// Record the turn, repaint, and pump whatever was queued while it ran.
pub(super) async fn remote_event(
    env: &mut Env<'_>,
    st: &mut ReplState,
    evt: harness_app::events::AppEvent,
) {
    use harness_app::events::AppEvent;
    if evt.session_id() != env.session_id.as_str() {
        return;
    }
    let observer = super::super::observers::agent_observer(
        env.ui.clone(),
        env.in_flight_tools.clone(),
        env.interruptions.clone(),
        env.todo_scope.clone(),
        env.compacting.clone(),
    );
    if let Some(agent_evt) = crate::commands::chat::tui::actions::app_event_to_agent_event_pub(&evt)
    {
        observer(agent_evt);
    }
    let turn_res = match &evt {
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
        } => Ok(super::super::turn::outcome_from_turn_finished(
            reply.clone(),
            *prompt_tokens,
            *completion_tokens,
            *cached_tokens,
            *model_calls,
            *model_retries,
            *duration_ms,
            handoff.clone(),
        )),
        AppEvent::TurnFailed { error, .. } => Err(HarnessError::ConfigurationError(error.clone())),
        AppEvent::Interrupted { .. } => Err(HarnessError::Cancelled),
        _ => return,
    };
    handle(env, st, turn_res).await;
}

pub(super) async fn handle(
    env: &mut Env<'_>,
    st: &mut ReplState,
    turn_res: Result<harness_core::TurnOutcome, harness_core::HarnessError>,
) {
    st.active_turn = false;
    // If the turn that just ended started after a deferred completion, it replayed
    // that completion's stored message; the deferred auto-turn is no longer needed.
    if st
        .pending_job_turn
        .as_ref()
        .is_some_and(|(pending_session, at)| {
            pending_session == env.session_id.as_str() && st.turn_start > *at
        })
    {
        st.pending_job_turn = None;
    }
    // The delegate twin: a turn that started after a subagent finished replayed its stored
    // result, so the deferred wake is no longer needed.
    if st
        .pending_delegate_turn
        .as_ref()
        .is_some_and(|(pending_session, at)| {
            pending_session == env.session_id.as_str() && st.turn_start > *at
        })
    {
        st.pending_delegate_turn = None;
    }
    // Nothing is in flight any more, whatever the turn did: the hint goes back to
    // the idle line before the transcript below is redrawn.
    env.ui.set_turn_active(false);
    // One snapshot for every outcome: a turn that stopped early still produced the
    // tool rows and mid-turn messages above, and each branch records them the same way.
    let current_tools = std::mem::take(
        &mut *env
            .in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    );
    let interruptions =
        std::mem::take(&mut *env.interruptions.lock().unwrap_or_else(|e| e.into_inner()));
    // A recorded interrupt notice means a mid-turn user message was delivered
    // into this turn; if a hard cancel then killed the turn before a model
    // call acted on it, the queue drains below have nothing to requeue (the
    // message is already in the transcript) — this flag drives the resume.
    let had_interruptions = !interruptions.is_empty();
    let turn_dur = st.turn_start.elapsed();
    let mut handoff: Option<harness_core::TurnHandoff> = None;
    let was_cancelled = matches!(turn_res, Err(HarnessError::Cancelled));
    // No steer clear on cancel (the TUI path learned this the hard way):
    // steers the dead turn never acted on drain into the queue below.
    let goal_reply = match turn_res {
        Ok(outcome) => {
            handoff = outcome.handoff.clone();
            let reply = outcome.reply.clone();
            handle_success(env, st, outcome, interruptions, current_tools, turn_dur).await;
            Some(reply)
        }
        Err(HarnessError::Cancelled) => {
            handle_cancelled(env, st, interruptions, current_tools).await;
            None
        }
        Err(e) => {
            handle_failure(
                env,
                st,
                interruptions,
                current_tools,
                turn_dur,
                "Error",
                e.to_string(),
            )
            .await;
            None
        }
    };

    // Whatever the turn did — finish, fail, get cancelled — a line the user typed
    // while it ran may still be held by the interrupt channel. It was never part of
    // the turn's answer, so it goes back in the queue the pump below drains.
    let held = env.interrupt_handle.take_leftover();
    if !held.is_empty() {
        st.queue.extend(held);
        env.ui.set_queue_depth(st.queue.len());
    }

    // Hand control to the other model of the preset and continue there immediately, exactly
    // like the TUI: dropping the hand-off here would strand the plan on the planner's model.
    if let Some(target) = handoff {
        if st.handoff_streak
            >= crate::commands::chat::tui::actions::orchestrator::MAX_HANDOFFS_PER_TURN
        {
            env.ui.emit_above(&format!(
                "{} Hand-off limit reached ({} in one turn); the chain was stopped.",
                "✖".red().bold(),
                crate::commands::chat::tui::actions::orchestrator::MAX_HANDOFFS_PER_TURN
            ));
            st.handoff_streak = 0;
        } else {
            match enter_handoff_phase(env, st, &target).await {
                Ok(()) => {
                    st.handoff_streak += 1;
                    let (bridge, lvl, mode) = remote_launch_args(env);
                    if let Some(bridge) = &bridge {
                        launch_internal_turn(
                        crate::commands::chat::tui::actions::orchestrator::HANDOFF_CONTINUE_PROMPT,
                        &env.ui,
                        bridge,
                        env.session_id.as_str(),
                        lvl,
                        mode,
                        &env.in_flight_tools,
                        &mut st.current_cancel,
                        &mut st.current_query,
                        &mut st.turn_start,
                        &mut st.active_turn,
                    );
                    }
                    return;
                }
                Err(error) => {
                    env.ui
                        .emit_above(&format!("{} Hand-off failed: {error}", "✖".red().bold()));
                    st.handoff_streak = 0;
                }
            }
        }
    } else {
        st.handoff_streak = 0;
    }

    if let Some(reply) = goal_reply {
        advance_goal_if_active(env, st, &reply);
    }

    let has_subagent_steer = !st.active_turn
        && super::super::turn::drain_leftover_steers(&env.steer_handle, &mut st.queue);
    let (drain_bridge, drain_lvl, drain_mode) = remote_launch_args(env);
    if let Some(bridge) = &drain_bridge {
        drain_queue(
            &mut st.queue,
            &env.ui,
            &st.turns,
            st.process_expanded,
            &st.pending_images,
            &env.plan_mode,
            bridge,
            env.session_id.as_str(),
            drain_lvl,
            drain_mode,
            &env.in_flight_tools,
            &mut st.current_cancel,
            &mut st.current_query,
            &mut st.turn_start,
            &mut st.active_turn,
        );
    }
    // Cancelled after a mid-turn message was delivered into the transcript
    // but before any model call acted on it, with nothing left to requeue:
    // resume fresh so the redirect is answered instead of stranded.
    if was_cancelled && had_interruptions && !st.active_turn && st.queue.is_empty() {
        let (bridge, lvl, mode) = remote_launch_args(env);
        if let Some(bridge) = &bridge {
            launch_internal_turn(
                &super::super::render::interrupted_message_resume_prompt(),
                &env.ui,
                bridge,
                env.session_id.as_str(),
                lvl,
                mode,
                &env.in_flight_tools,
                &mut st.current_cancel,
                &mut st.current_query,
                &mut st.turn_start,
                &mut st.active_turn,
            );
        }
    }
    if !st.active_turn && has_subagent_steer {
        let draft = env
            .ui
            .input_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let images = st
            .pending_images
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        if st.active_goal.is_none()
            && super::super::turn::can_auto_resume(
                false,
                env.compacting.load(std::sync::atomic::Ordering::SeqCst),
                st.queue.len(),
                &draft,
                images,
                env.ui.modal_active(),
                env.plan_mode.load(std::sync::atomic::Ordering::SeqCst),
            )
        {
            let (bridge, lvl, mode) = remote_launch_args(env);
            if let Some(bridge) = &bridge {
                launch_internal_turn(
                    &super::super::render::background_subagent_resume_prompt(),
                    &env.ui,
                    bridge,
                    env.session_id.as_str(),
                    lvl,
                    mode,
                    &env.in_flight_tools,
                    &mut st.current_cancel,
                    &mut st.current_query,
                    &mut st.turn_start,
                    &mut st.active_turn,
                );
            }
        } else {
            st.pending_delegate_turn
                .get_or_insert_with(|| (env.session_id.clone(), std::time::Instant::now()));
        }
    }
}

/// Switch the session agent to the phase a hand-off targets and mirror the new model into the
/// session bookkeeping, the same switch `enter_phase` performs for the TUI.
async fn enter_handoff_phase(
    env: &mut Env<'_>,
    st: &mut ReplState,
    target: &harness_core::TurnHandoff,
) -> Result<(), HarnessError> {
    use crate::commands::chat::tui::actions::orchestrator::{
        build_handoff_block, phase_spec, switch_agent_phase_env, Phase,
    };
    let Some(name) = st.active_orchestrator.clone() else {
        return Err(HarnessError::ConfigurationError(
            "no active orchestrator preset for this session".to_string(),
        ));
    };
    let Some(orch) = env.config.orchestrators.get(&name).cloned() else {
        return Err(HarnessError::ConfigurationError(format!(
            "preset '{name}' is no longer in the config"
        )));
    };
    let phase: Phase = target.clone().into();
    let spec = phase_spec(&orch, phase, 0);
    let block = build_handoff_block(&name, &orch, target);
    let effort = None;
    let switched = switch_agent_phase_env(env, &spec, effort, block, phase).await?;
    st.phase = phase;
    *env.current_provider = switched.provider;
    *env.current_model = switched.model.clone();
    env.ui.set_status(
        &switched.model,
        env.ui.current_context_used(),
        switched.ctx_max,
    );
    env.ui.emit_above(&format!(
        "{} Hand-off: {} takes over ({})",
        "↪".cyan().bold(),
        phase.label(),
        switched.model
    ));
    Ok(())
}

async fn handle_success(
    env: &Env<'_>,
    st: &mut ReplState,
    outcome: harness_core::TurnOutcome,
    interruptions: Vec<super::super::turn::InterruptNotice>,
    current_tools: Vec<super::super::render::TurnProcessItem>,
    turn_dur: std::time::Duration,
) {
    env.ui.stop_activity();
    env.ui.clear_live_state();
    // Accounting happens before rendering: a UI panic must not lose the row.
    env.usage
        .record_chat(
            env.current_provider,
            env.current_model,
            Some(env.session_id.as_str()),
            &outcome,
        )
        .await;

    st.turns.extend(turn_records(
        &st.current_query,
        interruptions,
        st.turn_start,
        turn_dur,
        outcome.reasoning.clone(),
        outcome.tool_calls.clone(),
        current_tools.clone(),
        outcome.reply.clone(),
        Some(super::super::turn::turn_stats(
            turn_dur,
            outcome.usage.as_ref(),
            (outcome.model_calls > 0).then_some(outcome.model_calls),
            outcome.model_retries,
            &current_tools,
            outcome.usage.as_ref().and_then(|usage| {
                env.config
                    .usage
                    .price_table()
                    .cost(env.current_provider, env.current_model, usage)
            }),
        )),
    ));

    if env.config.memory.mode == harness_core::MemoryMode::Background
        && env.config.memory.background_every_turns > 0
        && st
            .turns
            .len()
            .is_multiple_of(env.config.memory.background_every_turns)
    {
        st.idle_pass.mark_passed(st.turns.len());
    }

    if should_auto_collapse(
        env.config.display.auto_collapse,
        outcome.handoff.is_some(),
        env.ui.has_active_background_jobs(),
    ) {
        st.process_expanded = false;
    }

    if env.ui.is_attended {
        repaint_attended(env, st);
    } else if !outcome.reply.is_empty() {
        println!(
            "{}\n{}",
            LUNA_LABEL.bold().green(),
            reply_for_display(&outcome.reply)
        );
    }

    update_status_bar(env).await;
}

async fn handle_cancelled(
    env: &Env<'_>,
    st: &mut ReplState,
    interruptions: Vec<super::super::turn::InterruptNotice>,
    current_tools: Vec<super::super::render::TurnProcessItem>,
) {
    env.ui.stop_activity();
    env.ui.clear_live_state();
    let turn_dur = st.turn_start.elapsed();

    st.turns.extend(turn_records(
        &st.current_query,
        interruptions,
        st.turn_start,
        turn_dur,
        None,
        Vec::new(),
        current_tools.clone(),
        "✖ Cancelled".to_string(),
        Some(super::super::turn::turn_stats(
            turn_dur,
            None,
            None,
            0,
            &current_tools,
            None,
        )),
    ));

    if env.ui.is_attended {
        repaint_attended(env, st);
    } else {
        println!("{}", "✖ Cancelled".red());
    }

    if st.active_goal.take().is_some() {
        env.ui.set_goal_status(None);
        env.ui
            .emit_above(&format!("{} Goal loop stopped.", "•".dimmed()));
    }

    update_status_bar(env).await;
}

async fn handle_failure(
    env: &Env<'_>,
    st: &mut ReplState,
    interruptions: Vec<super::super::turn::InterruptNotice>,
    current_tools: Vec<super::super::render::TurnProcessItem>,
    turn_dur: std::time::Duration,
    label: &str,
    detail: String,
) {
    env.ui.stop_activity();
    env.ui.clear_live_state();
    let goal_was_active = st.active_goal.take().is_some();
    if goal_was_active {
        env.ui.set_goal_status(None);
    }
    let had_records = !current_tools.is_empty() || !interruptions.is_empty();

    if had_records {
        st.turns.extend(turn_records(
            &st.current_query,
            interruptions,
            st.turn_start,
            turn_dur,
            None,
            Vec::new(),
            current_tools.clone(),
            format!("✖ {label}: {detail}"),
            Some(super::super::turn::turn_stats(
                turn_dur,
                None,
                None,
                0,
                &current_tools,
                None,
            )),
        ));
        *env.ui.input_buf.lock().unwrap_or_else(|e| e.into_inner()) = "continue".to_string();

        if env.ui.is_attended {
            repaint_attended(env, st);
        } else {
            println!("{} {label}: {}", "✖".red().bold(), detail);
        }
    } else {
        if !st.current_query.is_empty() {
            *env.ui.input_buf.lock().unwrap_or_else(|e| e.into_inner()) = st.current_query.clone();
        }

        let err_msg = format!("{} {label}: {}", "✖".red().bold(), detail);
        env.ui.set_transient_error(Some(err_msg.clone()));

        if env.ui.is_attended {
            crate::commands::clear_screen();
            redraw_transcript(&st.turns, st.process_expanded);
            println!();
            println!("{}", err_msg);
            env.ui.draw_initial_box();
        } else {
            println!("{}", err_msg);
        }
    }

    if goal_was_active {
        env.ui.emit_above(&format!(
            "{} Goal loop stopped due to turn error.",
            "✖".red().bold()
        ));
    }

    update_status_bar(env).await;
}

fn advance_goal_if_active(env: &mut Env<'_>, st: &mut ReplState, reply: &str) {
    let Some(mut goal) = st.active_goal.take() else {
        return;
    };

    match GoalRunState::evaluate_reply(reply) {
        GoalVerdict::Complete(_) => {
            env.ui.set_goal_status(None);
            env.ui.emit_above(&format!(
                "{} Goal achieved in {} iteration(s).",
                "✔".green().bold(),
                goal.iteration
            ));
        }
        GoalVerdict::Blocked(reason) => {
            env.ui.set_goal_status(None);
            env.ui.emit_above(&format!(
                "{} Goal blocked (iteration {}/{}): {}",
                "✖".red().bold(),
                goal.iteration,
                goal.max_iterations,
                reason
            ));
        }
        GoalVerdict::Continue => {
            if !st.queue.is_empty() {
                env.ui.set_goal_status(None);
                env.ui.emit_above(&format!(
                    "{} Goal loop paused for queued input after iteration {}/{}.",
                    "⏸".yellow().bold(),
                    goal.iteration,
                    goal.max_iterations
                ));
                return;
            }
            if env.plan_mode.load(std::sync::atomic::Ordering::SeqCst) {
                env.ui.set_goal_status(None);
                env.ui.emit_above(&format!(
                    "{} Goal loop stopped because plan mode is active.",
                    "⏸".yellow().bold()
                ));
                return;
            }
            if !goal.advance() {
                env.ui.set_goal_status(None);
                env.ui.emit_above(&format!(
                    "{} Goal stopped after reaching max iterations ({}/{}).",
                    "⏸".yellow().bold(),
                    goal.iteration,
                    goal.max_iterations
                ));
                return;
            }
            let next_prompt = match goal.prompt_for_current_iteration() {
                Ok(prompt) => prompt,
                Err(error) => {
                    env.ui.set_goal_status(None);
                    env.ui.emit_above(&format!(
                        "{} Failed to build next goal prompt: {}",
                        "✖".red().bold(),
                        error
                    ));
                    return;
                }
            };
            env.ui
                .set_goal_status(Some((goal.iteration, goal.max_iterations)));
            env.ui.emit_above(&format!(
                "{} Goal iteration {}/{} — continuing...",
                "↻".cyan().bold(),
                goal.iteration,
                goal.max_iterations
            ));
            st.active_goal = Some(goal);
            let (bridge, lvl, mode) = remote_launch_args(env);
            if let Some(bridge) = &bridge {
                launch_internal_turn(
                    &next_prompt,
                    &env.ui,
                    bridge,
                    env.session_id.as_str(),
                    lvl,
                    mode,
                    &env.in_flight_tools,
                    &mut st.current_cancel,
                    &mut st.current_query,
                    &mut st.turn_start,
                    &mut st.active_turn,
                );
            }
        }
    }
}

type RemoteLaunchArgs = (
    Option<crate::commands::chat::tui::web_bridge::WebBridge>,
    harness_core::ApprovalLevel,
    &'static str,
);

fn remote_launch_args(env: &Env<'_>) -> RemoteLaunchArgs {
    let lvl = env.approval_level();
    let mode = if env.plan_mode.load(std::sync::atomic::Ordering::SeqCst) {
        "plan"
    } else {
        "build"
    };
    (env.web_bridge.clone(), lvl, mode)
}

/// Auto-collapse only on a fully finished turn with no hand-off and no active
/// background work. A cancelled/failed turn never reaches this branch, and the
/// non-terminal outcomes it does cover must leave the process expansion sticky.
fn should_auto_collapse(
    auto_collapse: bool,
    has_handoff: bool,
    has_active_background_jobs: bool,
) -> bool {
    auto_collapse && !has_handoff && !has_active_background_jobs
}

fn repaint_attended(env: &Env<'_>, st: &ReplState) {
    todo::refresh_panel(&env.ui, &env.todo_scope);
    crate::commands::clear_screen();
    redraw_transcript(&st.turns, st.process_expanded);
    env.ui.draw_initial_box();
}

async fn update_status_bar(env: &Env<'_>) {
    let context_used = match &env.web_bridge {
        Some(b) => b
            .fetch_session_state(env.session_id.as_str())
            .await
            .ok()
            .and_then(|v| v.get("context_tokens").and_then(|t| t.as_u64()))
            .unwrap_or(0) as u32,
        None => 0,
    };
    let context_max = context_window(
        env.config,
        &env.discovery,
        env.current_provider,
        env.current_model,
    );
    env.ui.update_status(context_used, context_max);
}

#[cfg(test)]
mod tests {
    use super::should_auto_collapse;

    #[test]
    fn auto_collapse_only_for_terminal_completed_turns() {
        assert!(should_auto_collapse(true, false, false));
        assert!(!should_auto_collapse(false, false, false));
        assert!(
            !should_auto_collapse(true, true, false),
            "a hand-off starts another turn and must keep the process open"
        );
        assert!(
            !should_auto_collapse(true, false, true),
            "active background jobs must keep the process open"
        );
    }
}
