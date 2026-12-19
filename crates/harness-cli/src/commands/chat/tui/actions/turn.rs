//! turn

use super::*;

pub fn has_pending_worker_turns(st: &TuiState) -> bool {
    st.turns.iter().any(|turn| {
        turn.tool_items.iter().any(|item| {
            item.tool_name == "delegate_task"
                && item
                    .arguments
                    .as_ref()
                    .and_then(|a| a.get("task_id"))
                    .and_then(|v| v.as_str())
                    .is_some()
                && !item
                    .arguments
                    .as_ref()
                    .and_then(|a| a.get("finalized"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
        })
    })
}

pub async fn sync_worker_turns(env: &Env<'_>, st: &mut TuiState) -> bool {
    if !has_pending_worker_turns(st) {
        return false;
    }

    let records: std::collections::HashMap<
        String,
        harness_core::tools::delegate::SubagentTaskRecord,
    > = env
        .delegate_tool
        .list_tasks()
        .await
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let live_tasks: std::collections::HashMap<String, String> = env
        .ui
        .active_delegate_tasks()
        .into_iter()
        .map(|(id, _, act)| (id, act))
        .collect();
    let now = chrono::Utc::now();
    let mut changed = false;
    let mut first_changed_turn: Option<usize> = None;

    for (turn_idx, turn) in st.turns.iter_mut().enumerate() {
        for item in &mut turn.tool_items {
            if item.tool_name != "delegate_task" {
                continue;
            }
            let finalized = item
                .arguments
                .as_ref()
                .and_then(|a| a.get("finalized"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if finalized {
                continue;
            }
            let Some(task_id) = item
                .arguments
                .as_ref()
                .and_then(|a| a.get("task_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                continue;
            };
            let Some(rec) = records.get(&task_id) else {
                continue;
            };

            match &rec.status {
                harness_core::tools::delegate::SubagentStatus::Running => {
                    let secs = (now - rec.started_at).num_seconds().max(0) as u64;
                    let act = live_tasks
                        .get(&task_id)
                        .map(String::as_str)
                        .unwrap_or("running");
                    let next_result =
                        format!("running · {act} · {secs}s (click or Ctrl+B to inspect)");
                    if item.result_formatted != next_result {
                        item.result_formatted = next_result;
                        turn.duration = std::time::Duration::from_secs(secs);
                        changed = true;
                        if first_changed_turn.is_none() {
                            first_changed_turn = Some(turn_idx);
                        }
                    }
                }
                harness_core::tools::delegate::SubagentStatus::Completed { reply, finished_at } => {
                    env.ui.finish_delegate_task(&task_id);
                    let secs = (*finished_at - rec.started_at).num_seconds().max(0) as u64;
                    item.result_formatted = format!("completed in {secs}s (click to inspect)");
                    item.is_error = false;
                    turn.duration = std::time::Duration::from_secs(secs);
                    turn.reply = if reply.trim().is_empty() {
                        "(completed with no text output)".to_string()
                    } else {
                        reply.clone()
                    };
                    if let Some(args) = item.arguments.as_mut().and_then(|v| v.as_object_mut()) {
                        args.insert("finalized".to_string(), serde_json::Value::Bool(true));
                    }
                    changed = true;
                    if first_changed_turn.is_none() {
                        first_changed_turn = Some(turn_idx);
                    }
                }
                harness_core::tools::delegate::SubagentStatus::Failed { error, finished_at } => {
                    env.ui.finish_delegate_task(&task_id);
                    let secs = (*finished_at - rec.started_at).num_seconds().max(0) as u64;
                    item.result_formatted = format!("failed in {secs}s (click to inspect)");
                    item.is_error = true;
                    turn.duration = std::time::Duration::from_secs(secs);
                    turn.reply = format!("✖ Worker failed: {error}");
                    if let Some(args) = item.arguments.as_mut().and_then(|v| v.as_object_mut()) {
                        args.insert("finalized".to_string(), serde_json::Value::Bool(true));
                    }
                    changed = true;
                    if first_changed_turn.is_none() {
                        first_changed_turn = Some(turn_idx);
                    }
                }
            }
        }
    }

    if let Some(first_changed) = first_changed_turn {
        // A running subagent rewrites its elapsed-seconds text about once a second;
        // clearing the whole settled cache forced a full transcript rebuild at that
        // rate. Invalidating from the touched turn onward keeps earlier turns cached.
        st.settled_cache.invalidate_from_turn(first_changed);
    }
    changed
}

/// Handle completion of an active turn in the TUI.
pub async fn handle_turn_end(
    env: &mut Env<'_>,
    st: &mut TuiState,
    turn_res: Result<Result<TurnOutcome, HarnessError>, tokio::task::JoinError>,
) {
    st.active_turn = None;
    if st
        .pending_job_turn
        .as_ref()
        .is_some_and(|(pending_session, at)| {
            pending_session == env.session_id.as_str() && st.turn_start > *at
        })
    {
        st.pending_job_turn = None;
    }
    if st
        .pending_delegate_turn
        .as_ref()
        .is_some_and(|(pending_session, at)| {
            pending_session == env.session_id.as_str() && st.turn_start > *at
        })
    {
        st.pending_delegate_turn = None;
    }
    env.ui.set_turn_active(false);
    env.ui.stop_activity();
    let trailing_reasoning = env.ui.take_live_reasoning_with_duration();
    let trailing_prose = env.ui.take_live_content();
    env.ui.clear_live_state();
    st.expanded_live_thinking.clear();
    st.expanded_live_tools.clear();

    let mut current_tools: Vec<TurnProcessItem> = std::mem::take(
        &mut *env
            .in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    );
    let interruptions: Vec<InterruptNotice> =
        std::mem::take(&mut *env.interruptions.lock().unwrap_or_else(|e| e.into_inner()));
    // A recorded interrupt notice means a mid-turn user message was delivered
    // into this turn. If the turn then died by hard cancel before any model
    // call acted on it, the drain below has nothing to requeue (it is already
    // in the transcript) — this flag is how the cancel path knows to resume.
    let had_interruptions = !interruptions.is_empty();

    let turn_dur = st.turn_start.elapsed();
    let mut goal_reply: Option<String> = None;
    // Who continues the conversation after this turn, when a preset handed control across models.
    // The payload travels with it: the plan for the executor, the report for the planner.
    let mut handoff: Option<harness_core::TurnHandoff> = None;
    // Work-mode inputs for advance_work_tui: the reply to evaluate, a turn
    // error to back off on, or a user cancellation (Esc stops the turn and
    // pauses the loop; /work off exits the mode entirely).
    let mut work_reply: Option<String> = None;
    let mut work_error: Option<String> = None;
    let mut work_cancelled = false;

    match turn_res {
        Ok(Ok(outcome)) => {
            handoff = outcome.handoff.clone();
            env.usage
                .record_chat(
                    env.current_provider,
                    env.current_model,
                    Some(env.session_id.as_str()),
                    &outcome,
                )
                .await;

            let out_tokens = outcome.usage.as_ref().map(|u| u.completion_tokens);
            let has_prose_in_outcome = !outcome.reply.trim().is_empty();
            if let Some((r, secs)) = trailing_reasoning
                .as_ref()
                .filter(|(s, _)| !s.trim().is_empty())
            {
                if !current_tools.is_empty() || secs.is_some() {
                    current_tools.push(TurnProcessItem::thinking_with_duration(r.clone(), *secs));
                }
            }
            if !has_prose_in_outcome {
                if let Some(p) = trailing_prose.as_ref().filter(|s| !s.trim().is_empty()) {
                    current_tools.push(TurnProcessItem::assistant_text(p.clone()));
                }
            }
            let turn_reasoning = if current_tools.iter().any(|it| it.is_thinking()) {
                None
            } else {
                trailing_reasoning
                    .map(|(r, _)| r)
                    .or_else(|| outcome.reasoning.clone())
            };
            let added = turn_records(
                &st.current_query,
                interruptions,
                st.turn_start,
                turn_dur,
                turn_reasoning,
                outcome.tool_calls.clone(),
                current_tools,
                outcome.reply.clone(),
            );
            let count = added.len();
            st.turns.extend(added);
            for i in 0..count {
                st.turn_meta.push(TurnMeta {
                    mode: st.mode.label().to_string(),
                    model: env.current_model.clone(),
                    output_tokens: if i + 1 == count { out_tokens } else { None },
                });
            }

            if env.config.memory.mode == harness_core::MemoryMode::Background
                && env.config.memory.background_every_turns > 0
                && st
                    .turns
                    .len()
                    .is_multiple_of(env.config.memory.background_every_turns)
            {
                st.idle_pass.mark_passed(st.turns.len());
            }
            if env.config.display.auto_collapse {
                set_all_process_expanded(st, false);
            }
            st.live_thinking_view = LiveThinkingView::Tail;
            if st.voice_active && !st.voice_speech_queue.is_turn_muted() {
                let full_reply = &outcome.reply;
                let offset = st.voice_stream_offset.min(full_reply.len());
                let safe_offset = (offset..=full_reply.len())
                    .find(|&i| full_reply.is_char_boundary(i))
                    .unwrap_or(full_reply.len());
                let tail = full_reply[safe_offset..].trim();
                let cleaned = crate::commands::voice::clean_text_for_speech(tail);
                if !cleaned.is_empty() {
                    for sentence in crate::commands::voice::split_sentences_for_tts(&cleaned) {
                        st.voice_speech_queue.enqueue(
                            &sentence,
                            env.config,
                            &env.cred_manager,
                            Some(st.voice_tx.clone()),
                        );
                        st.voice_spoken_any = true;
                    }
                } else if (st.voice_stream_offset == 0 || !st.voice_spoken_any)
                    && !full_reply.trim().is_empty()
                {
                    let summary = crate::commands::voice::fallback_voice_summary(full_reply);
                    for sentence in crate::commands::voice::split_sentences_for_tts(&summary) {
                        st.voice_speech_queue.enqueue(
                            &sentence,
                            env.config,
                            &env.cred_manager,
                            Some(st.voice_tx.clone()),
                        );
                        st.voice_spoken_any = true;
                    }
                }
            }
            st.voice_stream_offset = 0;
            st.voice_stream_in_code = false;
            st.voice_spoken_any = false;
            st.voice_ack_sent = false;
            st.voice_speech_queue.set_turn_muted(false);
            if st.active_goal.is_some() {
                goal_reply = Some(outcome.reply.clone());
            }
            if st.mode == AgentMode::Work || st.active_work.is_some() {
                work_reply = Some(outcome.reply);
            }
        }
        Ok(Err(HarnessError::Cancelled)) => {
            work_cancelled = true;
            if let Some(c) = st.voice_reply_cancel.take() {
                c.cancel();
            }
            st.voice_stream_offset = 0;
            st.voice_stream_in_code = false;
            st.voice_spoken_any = false;
            st.voice_ack_sent = false;
            st.voice_speech_queue.set_turn_muted(false);
            if let Some((r, secs)) = trailing_reasoning
                .as_ref()
                .filter(|(s, _)| !s.trim().is_empty())
            {
                current_tools.push(TurnProcessItem::thinking_with_duration(r.clone(), *secs));
            }
            let added = turn_records(
                &st.current_query,
                interruptions,
                st.turn_start,
                turn_dur,
                None,
                Vec::new(),
                current_tools,
                "✖ Cancelled".to_string(),
            );
            let count = added.len();
            st.turns.extend(added);
            for _ in 0..count {
                st.turn_meta.push(TurnMeta {
                    mode: st.mode.label().to_string(),
                    model: env.current_model.clone(),
                    output_tokens: None,
                });
            }
            if st.active_goal.take().is_some() {
                env.ui.set_goal_status(None);
            }
        }
        Ok(Err(e)) => {
            work_error = Some(e.to_string());
            // A failed turn is still a chat the user had: keep its records in the transcript
            // (the core has already persisted the prompt and any partial reply), so a dropped
            // connection does not make the latest exchange vanish from the TUI.
            if let Some((r, secs)) = trailing_reasoning
                .as_ref()
                .filter(|(s, _)| !s.trim().is_empty())
            {
                current_tools.push(TurnProcessItem::thinking_with_duration(r.clone(), *secs));
            }
            if let Some(p) = trailing_prose.as_ref().filter(|s| !s.trim().is_empty()) {
                current_tools.push(TurnProcessItem::assistant_text(p.clone()));
            }
            let added = turn_records(
                &st.current_query,
                interruptions,
                st.turn_start,
                turn_dur,
                None,
                Vec::new(),
                current_tools,
                format!("✖ Error: {e}"),
            );
            let count = added.len();
            st.turns.extend(added);
            for _ in 0..count {
                st.turn_meta.push(TurnMeta {
                    mode: st.mode.label().to_string(),
                    model: env.current_model.clone(),
                    output_tokens: None,
                });
            }
            env.ui.set_transient_error(Some(format!("Error: {e}")));
            if st.active_goal.take().is_some() {
                env.ui.set_goal_status(None);
            }
        }
        Err(e) => {
            work_error = Some(format!("turn task panicked: {e}"));
            env.ui
                .set_transient_error(Some(format!("Turn task panicked: {e}")));
            if st.active_goal.take().is_some() {
                env.ui.set_goal_status(None);
            }
        }
    }

    // Refresh context estimate
    let used = env
        .agent
        .lock()
        .await
        .estimate_session_tokens()
        .await
        .unwrap_or(0);
    let ctx_max = context_window(
        env.config,
        env.discovery.as_ref(),
        env.current_provider,
        env.current_model,
    );
    env.ui.update_status(used, ctx_max);
    st.quota_refreshed_at = std::time::Instant::now();
    tokio::spawn(refresh_antigravity_quota_owned(
        env.ui.clone(),
        env.current_provider.clone(),
        env.current_model.clone(),
        env.cred_manager.clone(),
        Some(env.session_id.clone()),
    ));

    // Any line the user submitted while the turn was finishing may still be held by the interrupt
    // handle. Move it into the session queue so it drains as the next turn instead of being lost.
    let held = env.interrupt_handle.take_leftover();
    if !held.is_empty() {
        st.queue.extend(held);
        env.ui.set_queue_depth(st.queue.len());
    }

    if let Some(reply) = goal_reply {
        // An armed Work run owns the loop for this objective; the goal loop
        // stands down so the two never launch competing turns.
        if st.active_work.is_none() {
            advance_goal_tui(env, st, &reply);
        }
    }

    // Hand control to the other model of the preset and run its half immediately: the person
    // asked one question and is watching one turn, not driving two agents by hand.
    if let Some(target) = handoff {
        if st.handoff_streak >= super::orchestrator::MAX_HANDOFFS_PER_TURN {
            let error = format!(
                "Hand-off limit reached ({} in one turn); the chain was stopped.",
                super::orchestrator::MAX_HANDOFFS_PER_TURN
            );
            st.system_notices.push(SystemNotice::new(error.clone()));
            env.ui.set_transient_error(Some(error));
            st.handoff_streak = 0;
        } else {
            st.handoff_streak += 1;
            st.current_query.clear();
            st.live_content_cache = Default::default();
            st.live_reasoning_cache = Default::default();
            st.active_item_cache.clear();
            let preset = st.active_orchestrator.clone().unwrap_or_default();
            let orch = env
                .config
                .orchestrators
                .get(&preset)
                .cloned()
                .unwrap_or_default();
            let prompt = super::orchestrator::HANDOFF_CONTINUE_PROMPT;
            let block = super::orchestrator::build_handoff_block(&preset, &orch, &target);
            let (label, model) = match &target {
                harness_core::TurnHandoff::Executor { .. } => (
                    "executor",
                    orch.subagents
                        .first()
                        .map(|sub| sub.model.clone())
                        .unwrap_or_else(|| orch.orchestrator.model.clone()),
                ),
                harness_core::TurnHandoff::Planner { .. } => {
                    ("planner", orch.orchestrator.model.clone())
                }
            };
            st.system_notices.push(SystemNotice::new(format!(
                "↪ Hand-off: {label} takes over ({model})"
            )));
            let phase: super::orchestrator::Phase = target.clone().into();
            match super::orchestrator::enter_phase(env, st, phase, 0, block).await {
                Err(error) => {
                    env.ui
                        .set_transient_error(Some(format!("Hand-off failed: {error}")));
                }
                Ok(()) => {
                    launch_internal_turn(
                        prompt,
                        &env.ui,
                        &env.agent,
                        &env.in_flight_tools,
                        &mut st.current_cancel,
                        &mut st.current_query,
                        &mut st.turn_start,
                        &mut st.active_turn,
                    );
                }
            }
            st.prune_stale_notices();
            return;
        }
    } else {
        // A turn that ended on its own closes any hand-off chain it was part of.
        st.handoff_streak = 0;
    }

    // Work loop: evaluate this turn and schedule the next one. Runs after
    // goal and hand-off handling, and only in Work mode / with an armed run.
    // A queued user message still drains first below; the wake timer then
    // relaunches only when the agent is free again.
    advance_work_tui(env, st, work_reply, work_error, work_cancelled).await;

    st.current_query.clear();
    st.live_content_cache = Default::default();
    st.live_reasoning_cache = Default::default();
    st.active_item_cache.clear();

    // On cancel the steer queue is drained into the session queue below like
    // any other end — never cleared. A steer the cancelled turn did not act
    // on (the core no longer consumes steers once the cancel lands) is a
    // user redirect or a completion notice still owed a turn; clearing it
    // here silently dropped exactly the message the user interrupted for.
    if !st.is_turn_active() && !env.compacting.load(Ordering::SeqCst) {
        let has_subagent_steer =
            crate::commands::chat::turn::drain_leftover_steers(&env.steer_handle, &mut st.queue);
        env.ui.set_queue_depth(st.queue.len());
        super::drain_active_queue(env, st);
        // The cancel landed after a mid-turn message was already delivered
        // into the transcript (interrupt notice recorded) but before a model
        // call acted on it, and nothing was left to requeue. Resume with a
        // fresh internal turn so the redirect is answered instead of the
        // session sitting stopped on it. Skipped when the queue drain above
        // already launched a turn (that replay includes the message).
        if work_cancelled
            && had_interruptions
            && st.active_turn.is_none()
            && st.queue.is_empty()
            && !st.remote_turn_active
        {
            launch_internal_turn(
                &crate::commands::chat::render::interrupted_message_resume_prompt(),
                &env.ui,
                &env.agent,
                &env.in_flight_tools,
                &mut st.current_cancel,
                &mut st.current_query,
                &mut st.turn_start,
                &mut st.active_turn,
            );
        }
        if st.active_turn.is_none() && has_subagent_steer {
            let images_len = st
                .pending_images
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len()
                + st.composer.image_count();
            let modal_up = !matches!(st.modal, ActiveModal::None);
            if !st.remote_turn_active
                && st.active_goal.is_none()
                && st.active_work.is_none()
                && crate::commands::chat::turn::can_auto_resume(
                    false,
                    false,
                    st.queue.len(),
                    &st.composer.text,
                    images_len,
                    modal_up,
                    env.plan_mode.load(Ordering::SeqCst),
                )
            {
                launch_internal_turn(
                    &crate::commands::chat::render::background_subagent_resume_prompt(),
                    &env.ui,
                    &env.agent,
                    &env.in_flight_tools,
                    &mut st.current_cancel,
                    &mut st.current_query,
                    &mut st.turn_start,
                    &mut st.active_turn,
                );
            } else {
                st.pending_delegate_turn =
                    Some((env.session_id.clone(), std::time::Instant::now()));
            }
        }
        st.prune_stale_notices();
    }

    refresh_tabs(env, st).await;
    drain_tui_notices(env, st);
    st.prune_stale_notices();
}

/// Handle completion of a turn running in a background session (not currently viewed).
pub async fn handle_background_turn_end(
    env: &Env<'_>,
    st: &mut TuiState,
    bg_session_id: &str,
    turn_res: Result<Result<TurnOutcome, HarnessError>, tokio::task::JoinError>,
) {
    let Some(slot) = st.background_sessions.get_mut(bg_session_id) else {
        return;
    };
    slot.active_turn = None;
    slot.pending_modals.clear();
    slot.has_unread_done = true;
    if slot
        .pending_job_turn
        .as_ref()
        .is_some_and(|(pending_session, at)| {
            pending_session == bg_session_id && slot.turn_start > *at
        })
    {
        slot.pending_job_turn = None;
    }
    if slot
        .pending_delegate_turn
        .as_ref()
        .is_some_and(|(pending_session, at)| {
            pending_session == bg_session_id && slot.turn_start > *at
        })
    {
        slot.pending_delegate_turn = None;
    }
    slot.ui.set_turn_active(false);
    slot.ui.stop_activity();
    let trailing_reasoning = slot.ui.take_live_reasoning_with_duration();
    let trailing_prose = slot.ui.take_live_content();
    slot.ui.clear_live_state();
    slot.expanded_live_thinking.clear();
    slot.expanded_live_tools.clear();
    slot.live_thinking_view = LiveThinkingView::Tail;

    let mut current_tools: Vec<TurnProcessItem> = std::mem::take(
        &mut *slot
            .in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    );
    let interruptions: Vec<InterruptNotice> =
        std::mem::take(&mut *slot.interruptions.lock().unwrap_or_else(|e| e.into_inner()));

    let turn_dur = slot.turn_start.elapsed();
    let mut goal_reply: Option<String> = None;
    // Who continues this parked session after the turn, when a preset handed control across
    // models mid-turn (see the foreground `handle_turn_end`).
    let mut bg_handoff: Option<harness_core::TurnHandoff> = None;
    let mut bg_work_reply: Option<String> = None;
    let mut bg_work_error: Option<String> = None;
    let mut bg_work_cancelled = false;

    match turn_res {
        Ok(Ok(outcome)) => {
            bg_handoff = outcome.handoff.clone();
            env.usage
                .record_chat(&slot.provider, &slot.model, Some(bg_session_id), &outcome)
                .await;
            let out_tokens = outcome.usage.as_ref().map(|u| u.completion_tokens);
            let has_prose_in_outcome = !outcome.reply.trim().is_empty();
            if let Some((r, secs)) = trailing_reasoning
                .as_ref()
                .filter(|(s, _)| !s.trim().is_empty())
            {
                if !current_tools.is_empty() || secs.is_some() {
                    current_tools.push(TurnProcessItem::thinking_with_duration(r.clone(), *secs));
                }
            }
            if !has_prose_in_outcome {
                if let Some(p) = trailing_prose.as_ref().filter(|s| !s.trim().is_empty()) {
                    current_tools.push(TurnProcessItem::assistant_text(p.clone()));
                }
            }
            let turn_reasoning = if current_tools.iter().any(|it| it.is_thinking()) {
                None
            } else {
                trailing_reasoning
                    .map(|(r, _)| r)
                    .or_else(|| outcome.reasoning.clone())
            };
            let added = turn_records(
                &slot.current_query,
                interruptions,
                slot.turn_start,
                turn_dur,
                turn_reasoning,
                outcome.tool_calls.clone(),
                current_tools,
                outcome.reply.clone(),
            );
            let count = added.len();
            slot.turns.extend(added);
            for i in 0..count {
                slot.turn_meta.push(TurnMeta {
                    mode: slot.mode.label().to_string(),
                    model: slot.model.clone(),
                    output_tokens: if i + 1 == count { out_tokens } else { None },
                });
            }
            if env.config.memory.mode == harness_core::MemoryMode::Background
                && env.config.memory.background_every_turns > 0
                && slot
                    .turns
                    .len()
                    .is_multiple_of(env.config.memory.background_every_turns)
            {
                slot.idle_pass.mark_passed(slot.turns.len());
            }
            if env.config.display.auto_collapse {
                slot.process_expanded = false;
                slot.expanded_thinking.clear();
                slot.expanded_tools.clear();
                slot.expanded_live_thinking.clear();
                slot.expanded_live_tools.clear();
            }
            if slot.active_goal.is_some() {
                goal_reply = Some(outcome.reply.clone());
            }
            if slot.active_work.is_some() {
                bg_work_reply = Some(outcome.reply);
            }
        }
        Ok(Err(HarnessError::Cancelled)) => {
            bg_work_cancelled = true;
            if let Some((r, secs)) = trailing_reasoning
                .as_ref()
                .filter(|(s, _)| !s.trim().is_empty())
            {
                current_tools.push(TurnProcessItem::thinking_with_duration(r.clone(), *secs));
            }
            let added = turn_records(
                &slot.current_query,
                interruptions,
                slot.turn_start,
                turn_dur,
                None,
                Vec::new(),
                current_tools,
                "✖ Cancelled".to_string(),
            );
            let count = added.len();
            slot.turns.extend(added);
            for _ in 0..count {
                slot.turn_meta.push(TurnMeta {
                    mode: slot.mode.label().to_string(),
                    model: slot.model.clone(),
                    output_tokens: None,
                });
            }
            if slot.active_goal.take().is_some() {
                slot.ui.set_goal_status(None);
            }
        }
        Ok(Err(e)) => {
            bg_work_error = Some(e.to_string());
            if let Some((r, secs)) = trailing_reasoning
                .as_ref()
                .filter(|(s, _)| !s.trim().is_empty())
            {
                current_tools.push(TurnProcessItem::thinking_with_duration(r.clone(), *secs));
            }
            if let Some(p) = trailing_prose.as_ref().filter(|s| !s.trim().is_empty()) {
                current_tools.push(TurnProcessItem::assistant_text(p.clone()));
            }
            let added = turn_records(
                &slot.current_query,
                interruptions,
                slot.turn_start,
                turn_dur,
                None,
                Vec::new(),
                current_tools,
                format!("✖ Error: {e}"),
            );
            let count = added.len();
            slot.turns.extend(added);
            for _ in 0..count {
                slot.turn_meta.push(TurnMeta {
                    mode: slot.mode.label().to_string(),
                    model: slot.model.clone(),
                    output_tokens: None,
                });
            }
            slot.ui.set_transient_error(Some(format!("Error: {e}")));
            if slot.active_goal.take().is_some() {
                slot.ui.set_goal_status(None);
            }
        }
        Err(e) => {
            bg_work_error = Some(format!("turn task panicked: {e}"));
            slot.ui
                .set_transient_error(Some(format!("Turn task panicked: {e}")));
            if slot.active_goal.take().is_some() {
                slot.ui.set_goal_status(None);
            }
        }
    }

    let used = slot
        .agent
        .lock()
        .await
        .estimate_session_tokens()
        .await
        .unwrap_or(0);
    let ctx_max = context_window(
        env.config,
        env.discovery.as_ref(),
        &slot.provider,
        &slot.model,
    );
    slot.ui.update_status(used, ctx_max);

    // Hand control to the other model of the preset and continue there immediately, exactly like
    // the foreground path: switching the parked session's own agent to the executor/planner
    // model. Dropping the hand-off here would strand the plan with nobody working it.
    if let Some(target) = bg_handoff {
        if slot.handoff_streak >= super::orchestrator::MAX_HANDOFFS_PER_TURN {
            let error = format!(
                "Hand-off limit reached ({} in one turn); the chain was stopped.",
                super::orchestrator::MAX_HANDOFFS_PER_TURN
            );
            slot.system_notices.push(SystemNotice::new(error.clone()));
            slot.ui.set_transient_error(Some(error));
            slot.handoff_streak = 0;
        } else if let Some(preset) = slot.active_orchestrator.clone() {
            if let Some(orch) = env.config.orchestrators.get(&preset).cloned() {
                slot.handoff_streak += 1;
                let prompt = super::orchestrator::HANDOFF_CONTINUE_PROMPT;
                let block = super::orchestrator::build_handoff_block(&preset, &orch, &target);
                let phase: super::orchestrator::Phase = target.clone().into();
                let (label, model) = match &target {
                    harness_core::TurnHandoff::Executor { .. } => (
                        "executor",
                        orch.subagents
                            .first()
                            .map(|sub| sub.model.clone())
                            .unwrap_or_else(|| orch.orchestrator.model.clone()),
                    ),
                    harness_core::TurnHandoff::Planner { .. } => {
                        ("planner", orch.orchestrator.model.clone())
                    }
                };
                let spec = super::orchestrator::phase_spec(&orch, phase, 0);
                match super::orchestrator::switch_agent_phase(
                    &slot.agent,
                    env.config,
                    &env.cred_manager,
                    &env.discovery,
                    bg_session_id,
                    &spec,
                    slot.reasoning_effort,
                    block,
                    phase,
                )
                .await
                {
                    Ok(switched) => {
                        slot.phase = phase;
                        slot.reasoning_effort = switched.effort;
                        slot.provider = switched.provider;
                        slot.model = switched.model.clone();
                        slot.ui.set_status(
                            &switched.model,
                            slot.ui.current_context_used(),
                            switched.ctx_max,
                        );
                        slot.system_notices.push(SystemNotice::new(format!(
                            "↪ Hand-off: {label} takes over ({model})"
                        )));
                        slot.current_query.clear();
                        launch_internal_turn(
                            prompt,
                            &slot.ui,
                            &slot.agent,
                            &slot.in_flight_tools,
                            &mut slot.current_cancel,
                            &mut slot.current_query,
                            &mut slot.turn_start,
                            &mut slot.active_turn,
                        );
                    }
                    Err(error) => {
                        slot.ui
                            .set_transient_error(Some(format!("Hand-off failed: {error}")));
                    }
                }
                slot.prune_stale_notices();
                return;
            } else {
                let error =
                    format!("Hand-off failed: preset '{preset}' is no longer in the config");
                slot.system_notices.push(SystemNotice::new(error.clone()));
                slot.ui.set_transient_error(Some(error));
            }
        } else {
            let error =
                "Hand-off failed: no active orchestrator preset for this session".to_string();
            slot.system_notices.push(SystemNotice::new(error.clone()));
            slot.ui.set_transient_error(Some(error));
        }
    } else {
        // A turn that ended on its own closes any hand-off chain it was part of.
        slot.handoff_streak = 0;
    }

    if let Some(reply) = goal_reply {
        if let Some(ref mut goal) = slot.active_goal {
            match harness_core::GoalRunState::evaluate_reply(&reply) {
                harness_core::GoalVerdict::Complete(_) => {
                    slot.system_notices.push(SystemNotice::new(format!(
                        "✔ Goal achieved in {} iteration(s).",
                        goal.iteration
                    )));
                    slot.active_goal = None;
                    slot.ui.set_goal_status(None);
                }
                harness_core::GoalVerdict::Blocked(reason) => {
                    slot.system_notices.push(SystemNotice::new(format!(
                        "✖ Goal blocked ({}/{}): {reason}",
                        goal.iteration, goal.max_iterations
                    )));
                    slot.active_goal = None;
                    slot.ui.set_goal_status(None);
                }
                harness_core::GoalVerdict::Continue => {
                    if !goal.advance() {
                        slot.system_notices.push(SystemNotice::new(format!(
                            "■ Goal stopped: max iterations ({}) reached",
                            goal.max_iterations
                        )));
                        slot.active_goal = None;
                        slot.ui.set_goal_status(None);
                    } else if let Ok(prompt) = goal.prompt_for_current_iteration() {
                        slot.ui
                            .set_goal_status(Some((goal.iteration, goal.max_iterations)));
                        launch_internal_turn(
                            &prompt,
                            &slot.ui,
                            &slot.agent,
                            &slot.in_flight_tools,
                            &mut slot.current_cancel,
                            &mut slot.current_query,
                            &mut slot.turn_start,
                            &mut slot.active_turn,
                        );
                    }
                }
            }
        }
    }

    // Work evaluation for the parked session: record the verdict now; a
    // Sleeping run wakes when the session is reselected (foreground tick).
    if slot.active_work.is_some() {
        let settings = env.config.work.clone();
        if bg_work_cancelled {
            if let Some(run) = slot.active_work.as_mut() {
                run.phase = harness_core::WorkPhase::Paused;
            }
            slot.work_wake_at = None;
            slot.system_notices.push(SystemNotice::new(
                "⏸ Work turn cancelled — loop paused. /work resume to continue.",
            ));
        } else {
            let verdict = {
                let run = slot.active_work.as_mut().expect("checked above");
                match &bg_work_error {
                    Some(err) => run.on_turn_error(err, &settings),
                    None => run.on_turn_reply(
                        bg_work_reply.as_deref().unwrap_or(""),
                        env.approval_stats.consecutive_denials(),
                        &settings,
                    ),
                }
            };
            match verdict {
                harness_core::WorkVerdict::Complete { summary } => {
                    let objective = slot
                        .active_work
                        .take()
                        .map(|r| r.objective)
                        .unwrap_or_default();
                    slot.work_wake_at = None;
                    slot.mode = AgentMode::Default;
                    slot.system_notices.push(SystemNotice::new(format!(
                        "✔ Work complete: {objective} — {summary}"
                    )));
                }
                harness_core::WorkVerdict::Blocked { reason }
                | harness_core::WorkVerdict::Failed { reason } => {
                    slot.work_wake_at = None;
                    slot.system_notices
                        .push(SystemNotice::new(format!("⛔ Work blocked: {reason}")));
                }
                harness_core::WorkVerdict::Paused { reason } => {
                    slot.work_wake_at = None;
                    slot.system_notices
                        .push(SystemNotice::new(format!("⏸ Work paused: {reason}")));
                }
                harness_core::WorkVerdict::Yielded {
                    cooldown_secs,
                    iteration,
                    reason,
                } => {
                    slot.work_wake_at = Some(
                        std::time::Instant::now() + std::time::Duration::from_secs(cooldown_secs),
                    );
                    slot.system_notices.push(SystemNotice::new(format!(
                        "▶ Work yielded ({reason}) — sleeping {cooldown_secs}s, \
                         iteration {iteration} next (reselect this session to wake it)"
                    )));
                }
            }
        }
    }

    let held = slot.interrupt_handle.take_leftover();
    if !held.is_empty() {
        slot.queue.extend(held);
        slot.ui.set_queue_depth(slot.queue.len());
    }

    // Same rule as the foreground path: a cancelled parked turn keeps its
    // steers. They drain into the slot queue below and run on reselection
    // instead of being cleared under the redirect they carried.
    //
    // A parked session that was parked mid-remote-turn must not drain its
    // queue locally while `luna web` still runs that turn: the bridge is the
    // execution host, and a second local turn would fork the session. The
    // queue drains remotely on reselection via `drain_active_queue`.
    let remote_still_running = slot.remote_turn_active
        && st
            .web_bridge
            .as_ref()
            .is_some_and(|b| b.is_session_busy(&slot.session_id));
    if slot.active_turn.is_none()
        && !remote_still_running
        && !slot.compacting.load(Ordering::SeqCst)
    {
        let has_subagent_steer =
            crate::commands::chat::turn::drain_leftover_steers(&slot.steer_handle, &mut slot.queue);
        drain_queue(
            &mut slot.queue,
            &slot.ui,
            &slot.turns,
            slot.process_expanded,
            &slot.pending_images,
            &env.plan_mode,
            &slot.agent,
            &slot.in_flight_tools,
            &mut slot.current_cancel,
            &mut slot.current_query,
            &mut slot.turn_start,
            &mut slot.active_turn,
        );
        if slot.active_turn.is_none() && has_subagent_steer {
            if slot.active_goal.is_none()
                && slot.active_work.is_none()
                && !env.plan_mode.load(Ordering::SeqCst)
            {
                launch_internal_turn(
                    &crate::commands::chat::render::background_subagent_resume_prompt(),
                    &slot.ui,
                    &slot.agent,
                    &slot.in_flight_tools,
                    &mut slot.current_cancel,
                    &mut slot.current_query,
                    &mut slot.turn_start,
                    &mut slot.active_turn,
                );
            } else {
                slot.pending_delegate_turn =
                    Some((bg_session_id.to_string(), std::time::Instant::now()));
            }
        }
        slot.prune_stale_notices();
    }

    slot.prune_stale_notices();
    refresh_tabs(env, st).await;
}

pub(crate) fn advance_goal_tui(env: &Env<'_>, st: &mut TuiState, reply: &str) {
    let Some(ref mut goal) = st.active_goal else {
        return;
    };
    match harness_core::GoalRunState::evaluate_reply(reply) {
        harness_core::GoalVerdict::Complete(_) => {
            st.system_notices.push(SystemNotice::new(format!(
                "✔ Goal achieved in {} iteration(s).",
                goal.iteration
            )));
            st.active_goal = None;
            env.ui.set_goal_status(None);
        }
        harness_core::GoalVerdict::Blocked(reason) => {
            st.system_notices.push(SystemNotice::new(format!(
                "✖ Goal blocked ({}/{}): {reason}",
                goal.iteration, goal.max_iterations
            )));
            st.active_goal = None;
            env.ui.set_goal_status(None);
        }
        harness_core::GoalVerdict::Continue => {
            if !goal.advance() {
                st.system_notices.push(SystemNotice::new(format!(
                    "■ Goal stopped: max iterations ({}) reached",
                    goal.max_iterations
                )));
                st.active_goal = None;
                env.ui.set_goal_status(None);
            } else if let Ok(prompt) = goal.prompt_for_current_iteration() {
                env.ui
                    .set_goal_status(Some((goal.iteration, goal.max_iterations)));
                launch_internal_turn(
                    &prompt,
                    &env.ui,
                    &env.agent,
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

/// Work-mode turn-end evaluation: apply the turn's verdict to the armed run
/// and schedule (or refuse) the next automatic turn.
///
/// Precedence: cancellation pauses; an explicit run beats implicit arming;
/// complete > blocked > approval-denial cap > failure backoff > sleep.
/// Advances an armed Work run after a turn ends.
///
/// Persistent mode keeps the turn open while work remains, so this runs
/// only when the turn actually ended: completion/blocked tags, a budget/
/// deadline/stall yield, an error, or a cancel. A plain answer with work
/// left never reaches here — the agent loop intercepts it in-turn. Yields
/// record the wake time; the idle tick (`maybe_wake_work`) relaunches a
/// fresh persistent turn then, and only then.
pub(crate) async fn advance_work_tui(
    env: &Env<'_>,
    st: &mut TuiState,
    reply: Option<String>,
    error: Option<String>,
    cancelled: bool,
) {
    if st.mode != AgentMode::Work && st.active_work.is_none() {
        return;
    }

    if cancelled {
        if let Some(run) = st.active_work.as_mut() {
            run.phase = harness_core::WorkPhase::Paused;
            run.last_reason = Some("turn cancelled by user".to_string());
        }
        st.work_wake_at = None;
        // A cancelled persistent turn must not stay armed; `/work resume`
        // re-arms it explicitly.
        env.agent.lock().await.set_persistent(None);
        st.system_notices.push(SystemNotice::new(
            "⏸ Work turn cancelled — loop paused. /work resume to continue, /work off to stop.",
        ));
        return;
    }

    // Implicit arming: the user Tabbed into Work (or /work adopted a goal)
    // and submitted a prompt without an explicit /work <objective>. The
    // submitted prompt (or the active goal objective) becomes the objective.
    if st.active_work.is_none() {
        let objective = st
            .active_goal
            .as_ref()
            .map(|g| g.objective.clone())
            .or_else(|| {
                let q = st.current_query.trim();
                if q.is_empty() || q.starts_with('/') {
                    None
                } else {
                    Some(q.lines().next().unwrap_or(q).trim().to_string())
                }
            });
        match objective.and_then(|o| harness_core::WorkRunState::new(o).ok()) {
            Some(run) => {
                st.system_notices.push(SystemNotice::new(format!(
                    "▶ Work armed from submitted prompt: {}",
                    run.objective
                )));
                // Implicit arming (Tabbed into Work, then prompted): the
                // turn that just ended was ordinary; arm persistent
                // controls now so the *next* turn stays open. The wake time
                // below relaunches it immediately when the reply was plain.
                let controls = super::sessions::persistent_controls_for(
                    &env.config.work.clone(),
                    &run.objective,
                );
                env.agent.lock().await.set_persistent(Some(controls));
                st.active_work = Some(run);
            }
            None => return,
        }
    }

    // An armed Work run owns its objective now; the goal loop stands down.
    if st.active_goal.take().is_some() {
        env.ui.set_goal_status(None);
    }

    let settings = env.config.work.clone();
    let denials = env.approval_stats.consecutive_denials();
    let verdict = {
        let run = st.active_work.as_mut().expect("armed above");
        match &error {
            Some(err) => run.on_turn_error(err, &settings),
            None => run.on_turn_reply(reply.as_deref().unwrap_or(""), denials, &settings),
        }
    };

    match verdict {
        harness_core::WorkVerdict::Complete { summary } => {
            let objective = st
                .active_work
                .take()
                .map(|r| r.objective)
                .unwrap_or_default();
            st.work_wake_at = None;
            // The persistent controls self-disarm on completion; clear them
            // so the next ordinary turn is not gated by a finished run.
            env.agent.lock().await.set_persistent(None);
            st.system_notices.push(SystemNotice::new(format!(
                "✔ Work complete: {objective} — {summary}"
            )));
            apply_agent_mode(env, st, AgentMode::Default);
        }
        harness_core::WorkVerdict::Blocked { reason } => {
            st.work_wake_at = None;
            st.system_notices.push(SystemNotice::new(format!(
                "⛔ Work blocked: {reason} — /work resume to retry, /work off to stop"
            )));
        }
        harness_core::WorkVerdict::Failed { reason } => {
            st.work_wake_at = None;
            st.system_notices
                .push(SystemNotice::new(format!("⛔ Work blocked: {reason}")));
        }
        harness_core::WorkVerdict::Paused { reason } => {
            st.work_wake_at = None;
            st.system_notices
                .push(SystemNotice::new(format!("⏸ Work paused: {reason}")));
        }
        harness_core::WorkVerdict::Yielded {
            cooldown_secs,
            iteration,
            reason,
        } => {
            st.work_wake_at =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(cooldown_secs));
            st.system_notices.push(SystemNotice::new(format!(
                "▶ Work yielded ({reason}) — sleeping {cooldown_secs}s, \
                 iteration {iteration} next (/work off to stop; a message wakes it early)"
            )));
        }
    }
}

/// Relaunch a Sleeping (or freshly resumed) Work run whose wake time has
/// come. Called from the idle tick; a queued user message drains first, so
/// this only fires when the agent is free and nothing is queued.
pub(crate) fn maybe_wake_work(env: &Env<'_>, st: &mut TuiState) -> bool {
    if st.active_turn.is_some() || env.compacting.load(Ordering::SeqCst) || !st.queue.is_empty() {
        return false;
    }
    let Some(wake_at) = st.work_wake_at else {
        return false;
    };
    if wake_at > std::time::Instant::now() {
        return false;
    }
    let Some(run) = st.active_work.as_mut() else {
        st.work_wake_at = None;
        return false;
    };
    if !matches!(
        run.phase,
        harness_core::WorkPhase::Sleeping | harness_core::WorkPhase::Armed
    ) {
        st.work_wake_at = None;
        return false;
    }
    if !agent_is_free(&env.agent) {
        return false;
    }
    run.phase = harness_core::WorkPhase::Running;
    let prompt = run.continuation_prompt();
    // Relaunch means a *fresh* persistent turn: re-arm the controls so the
    // new turn also stays open instead of ending on its first plain answer.
    // `maybe_wake_work` is sync (idle tick); arming spawns like
    // `apply_agent_mode` does — read per model call, so a late arm applies.
    let controls = super::sessions::persistent_controls_for(&env.config.work, &run.objective);
    let agent = env.agent.clone();
    tokio::spawn(async move {
        agent.lock().await.set_persistent(Some(controls));
    });
    st.work_wake_at = None;
    launch_internal_turn(
        &prompt,
        &env.ui,
        &env.agent,
        &env.in_flight_tools,
        &mut st.current_cancel,
        &mut st.current_query,
        &mut st.turn_start,
        &mut st.active_turn,
    );
    true
}

pub(crate) fn is_transient_queue_notice(s: &str) -> bool {
    let plain = strip_ansi(s);
    plain.contains("Queued")
        || plain.contains("waiting)")
        || plain.contains("sent when the turn in flight finishes")
        || plain.contains("Held until the running tool finishes")
        || plain.contains("Redirecting — stopping this reply")
}

pub fn drain_tui_notices(env: &Env<'_>, st: &mut TuiState) {
    let notices = env.ui.take_tui_notices();
    for n in notices {
        if !n.trim().is_empty() {
            if is_transient_queue_notice(&n) && st.queue.is_empty() && !st.is_turn_active() {
                continue;
            }
            st.system_notices.push(SystemNotice::new(n));
        }
    }
    st.prune_stale_notices();
}

pub fn sync_turn_meta_len(env: &Env<'_>, st: &mut TuiState) {
    while st.turn_meta.len() < st.turns.len() {
        st.turn_meta.push(TurnMeta {
            mode: st.mode.label().to_string(),
            model: env.current_model.clone(),
            output_tokens: None,
        });
    }
    if st.turn_meta.len() > st.turns.len() {
        st.turn_meta.truncate(st.turns.len());
    }
}

pub async fn apply_compaction_completed(env: &Env<'_>, st: &mut TuiState) {
    let result = env.ui.take_compaction_result();
    let pre_counts = st
        .turns
        .iter()
        .map(crate::commands::chat::render::turn_diff_counts)
        .fold((0usize, 0usize), |(acc_a, acc_d), (a, d)| {
            (acc_a + a, acc_d + d)
        });

    if let Ok(replayed) = env
        .store
        .replay_transcript(
            env.session_id.as_str(),
            env.config.session.resume_max_messages,
        )
        .await
    {
        let new_turns = parse_turns_from_history(&replayed.history);
        let post_counts = new_turns
            .iter()
            .map(crate::commands::chat::render::turn_diff_counts)
            .fold((0usize, 0usize), |(acc_a, acc_d), (a, d)| {
                (acc_a + a, acc_d + d)
            });
        st.compacted_added += pre_counts.0.saturating_sub(post_counts.0);
        st.compacted_deleted += pre_counts.1.saturating_sub(post_counts.1);
        st.turns = new_turns;
    }
    if let Some((notice, dur)) = result {
        if let Some(summary) = notice.summary.clone() {
            if !st
                .turns
                .iter()
                .any(|t| t.user_query == "Compaction" && t.reply == summary)
            {
                st.turns.push(TurnRecord {
                    user_query: "Compaction".to_string(),
                    reasoning: None,
                    tools: Vec::new(),
                    tool_items: Vec::new(),
                    duration: dur,
                    reply: summary,
                    command_output: false,
                });
            }
        }
        let report = compaction_report(&notice);
        st.system_notices.push(SystemNotice::new(report));
    }
    st.settled_cache.clear();
    sync_turn_meta_len(env, st);
}

/// Interrupt an active turn cleanly on `Esc` or `Ctrl+C`.
pub async fn interrupt_turn(env: &Env<'_>, st: &mut TuiState) {
    if let Some(c) = st.voice_reply_cancel.take() {
        c.cancel();
    }
    st.voice_speech_queue.interrupt();
    st.voice_speech_queue.set_turn_muted(false);
    st.voice_stream_offset = 0;
    st.voice_stream_in_code = false;
    st.voice_spoken_any = false;
    st.voice_ack_sent = false;
    st.active_goal = None;
    env.ui.set_goal_status(None);
    if st.remote_turn_active {
        super::cancel_remote_turn(env, st);
        return;
    }
    let ctx_max = context_window(
        env.config,
        env.discovery.as_ref(),
        env.current_provider,
        env.current_model,
    );
    cancel_running_turn(
        &mut st.active_turn,
        &st.current_cancel,
        &env.ui,
        &mut st.turns,
        &env.in_flight_tools,
        &env.interruptions,
        &env.interrupt_handle,
        &env.steer_handle,
        &mut st.queue,
        st.turn_start,
        &st.current_query,
        st.process_expanded,
        &env.agent,
        ctx_max,
        false,
    )
    .await;
    sync_turn_meta_len(env, st);
}
