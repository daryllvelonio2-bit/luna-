//! Remote turn execution and live WebSocket event handling via `luna web`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use harness_app::events::AppEvent;
use harness_core::{AgentEvent, SessionStore};
use tokio_util::sync::CancellationToken;

use super::super::super::interactive::state::Env;
use super::super::super::observers::agent_observer;
use super::super::super::render::parse_turns_from_history;
use super::super::super::turn::launch_turn;
use super::super::state::{ActiveModal, PendingModal, SystemNotice, TuiState};
use super::{refresh_tabs, sync_turn_meta_len};
use crate::commands::context_window::context_window;

fn build_observer(env: &Env<'_>) -> Arc<dyn Fn(AgentEvent) + Send + Sync> {
    agent_observer(
        env.ui.clone(),
        env.in_flight_tools.clone(),
        env.interruptions.clone(),
        env.todo_scope.clone(),
        env.compacting.clone(),
        env.display_settings.clone(),
    )
}

fn parse_save_status(status: &str) -> harness_core::SaveStatus {
    match status.to_ascii_lowercase().as_str() {
        "updated" => harness_core::SaveStatus::Updated,
        "deleted" => harness_core::SaveStatus::Deleted,
        _ => harness_core::SaveStatus::Saved,
    }
}

fn app_event_to_agent_event(evt: &AppEvent) -> Option<AgentEvent> {
    match evt {
        AppEvent::ReasoningDelta { delta, .. } => Some(AgentEvent::ReasoningDelta(delta.clone())),
        AppEvent::ContentDelta { delta, .. } => Some(AgentEvent::ContentDelta(delta.clone())),
        AppEvent::ToolExecuting {
            name, arguments, ..
        } => Some(AgentEvent::ToolExecuting {
            name: name.clone(),
            arguments: arguments.clone(),
        }),
        AppEvent::ToolOutput { name, chunk, .. } => Some(AgentEvent::ToolOutput {
            name: name.clone(),
            chunk: chunk.clone(),
        }),
        AppEvent::ToolExecuted {
            name,
            is_error,
            output,
            ..
        } => Some(AgentEvent::ToolExecuted {
            name: name.clone(),
            is_error: *is_error,
            output: output.clone(),
        }),
        AppEvent::ContextTokensUpdated {
            tokens_used, reset, ..
        } => Some(AgentEvent::ContextTokensUpdated {
            tokens_used: *tokens_used,
            reset: *reset,
        }),
        AppEvent::CompactionStarted { forced, .. } => {
            Some(AgentEvent::CompactionStarted { forced: *forced })
        }
        AppEvent::CompactionFinished {
            session_id,
            turns,
            messages,
            summary,
            error,
        } => Some(AgentEvent::CompactionFinished {
            folded: match (turns, messages) {
                (Some(t), Some(m)) => Some(harness_core::CompactionNotice {
                    session_id: session_id.clone(),
                    turns: *t,
                    messages: *m,
                    summary: summary.clone(),
                }),
                _ => None,
            },
            error: error.clone(),
        }),
        AppEvent::MemorySaved {
            name,
            detail,
            status,
            ..
        } => Some(AgentEvent::MemorySaved {
            name: name.clone(),
            detail: detail.clone(),
            status: parse_save_status(status),
        }),
        AppEvent::NoteSaved {
            name,
            detail,
            status,
            ..
        } => Some(AgentEvent::NoteSaved {
            name: name.clone(),
            detail: detail.clone(),
            status: parse_save_status(status),
        }),
        AppEvent::MemoryPassStarted { model, .. } => Some(AgentEvent::MemoryPassStarted {
            model: model.clone(),
        }),
        AppEvent::MemoryPassFinished {
            memories, notes, ..
        } => Some(AgentEvent::MemoryPassFinished {
            memories: *memories,
            notes: *notes,
        }),
        AppEvent::Interrupted {
            text,
            reasoning,
            partial,
            ..
        } => Some(AgentEvent::Interrupted {
            text: text.clone(),
            reasoning: reasoning.clone(),
            partial: partial.clone(),
        }),
        AppEvent::Steered { text, .. } => Some(AgentEvent::Steered { text: text.clone() }),
        _ => None,
    }
}

/// Hydrate any turn already running on `luna web` for `env.session_id` so a TUI
/// attaching mid-turn immediately renders in-flight reasoning, text, and tools.
pub(crate) async fn hydrate_remote_active_turn(env: &Env<'_>, st: &mut TuiState) {
    // A locally running turn already has its live rows in this session's
    // `ChatUi`/in-flight vec (the observer kept writing while parked).
    // Hydrating from the web snapshot would clear them and replay an
    // empty snapshot, leaving a bare "thinking" card — so only hydrate
    // when there is no local turn in flight.
    if st.active_turn.is_some() {
        return;
    }
    let Some(ref bridge) = st.web_bridge else {
        return;
    };
    let Some(snap) = bridge.fetch_active_turn(env.session_id.as_str()).await else {
        return;
    };
    if !snap.active {
        return;
    }

    st.remote_turn_active = true;
    st.current_query = snap.query;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let elapsed_ms = now_ms.saturating_sub(snap.started_at_unix_ms);
    st.turn_start = std::time::Instant::now() - std::time::Duration::from_millis(elapsed_ms);

    env.ui.clear_memory_notices();
    env.ui.clear_live_state();
    env.in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    env.ui.set_turn_active(true);

    let obs = build_observer(env);
    for tool in snap.tool_calls {
        obs(AgentEvent::ToolExecuting {
            name: tool.name.clone(),
            arguments: tool.arguments,
        });
        if tool.finished {
            obs(AgentEvent::ToolExecuted {
                name: tool.name,
                is_error: tool.is_error.unwrap_or(false),
                output: tool.output,
            });
        } else if !tool.output.is_empty() {
            obs(AgentEvent::ToolOutput {
                name: tool.name,
                chunk: tool.output,
            });
        }
    }
    if !snap.reasoning.is_empty() {
        env.ui.push_reasoning(&snap.reasoning);
    }
    if !snap.content.is_empty() {
        env.ui.push_content(&snap.content);
    }
}

/// Resync transcript and active-turn state after a WebSocket lag (`resync`) or reconnect.
pub(crate) async fn resync_remote_session(env: &mut Env<'_>, st: &mut TuiState) {
    if let Ok(replayed) = env
        .store
        .replay_transcript(
            env.session_id.as_str(),
            env.config.session.resume_max_messages,
        )
        .await
    {
        st.turns = parse_turns_from_history(&replayed.history);
        st.settled_cache.clear();
        sync_turn_meta_len(env, st);
    }

    let Some(ref bridge) = st.web_bridge else {
        return;
    };
    let Some(snap) = bridge.fetch_active_turn(env.session_id.as_str()).await else {
        return;
    };
    if st.active_turn.is_some() {
        // Local turn in flight: the web snapshot knows nothing about it.
        // Hydrating (or clearing on a server-inactive snapshot) would wipe
        // the live rows the observer is still writing.
        return;
    }
    if snap.active {
        hydrate_remote_active_turn(env, st).await;
    } else if st.remote_turn_active {
        st.remote_turn_active = false;
        env.ui.set_turn_active(false);
        env.ui.clear_live_state();
        env.in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
    refresh_tabs(env, st).await;
}

/// Submit a user turn through `luna web` when connected (and no local-only
/// orchestrator is active), otherwise fall back to local `launch_turn`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn launch_remote_or_local_turn(
    query: &str,
    display: Option<&str>,
    env: &Env<'_>,
    st: &mut TuiState,
) {
    let use_remote = st.web_bridge.is_some() && st.active_orchestrator.is_none();
    if !use_remote {
        launch_turn(
            query,
            display,
            &env.ui,
            &st.turns,
            st.process_expanded,
            &st.pending_images,
            &env.plan_mode,
            &env.agent,
            &env.in_flight_tools,
            &mut st.current_cancel,
            &mut st.current_query,
            &mut st.turn_start,
            &mut st.active_turn,
        );
        return;
    }

    let images = std::mem::take(&mut *st.pending_images.lock().unwrap_or_else(|e| e.into_inner()));
    let inlined_query = crate::commands::prompt_images::inline_image_paths(query);
    let display_query =
        crate::commands::prompt_images::strip_image_saved_paths(display.unwrap_or(query));

    env.ui.clear_memory_notices();
    env.ui.set_turn_active(true);
    st.current_cancel = CancellationToken::new();
    st.current_query = display_query;
    st.turn_start = std::time::Instant::now();
    st.remote_turn_active = true;
    st.jump_to_latest();
    env.in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    env.ui.clear_live_state();

    let bridge = st.web_bridge.clone().expect("checked above");
    let session_id = env.session_id.clone();
    let approval_level = env.approval_level();
    let mode = if env.plan_mode.load(Ordering::SeqCst) {
        "plan"
    } else {
        "build"
    };
    let ui = env.ui.clone();
    tokio::spawn(async move {
        if let Err(err) = bridge
            .set_session_approvals(&session_id, approval_level)
            .await
        {
            ui.set_transient_error(Some(err));
        }
        if let Err(err) = bridge
            .send_message(&session_id, inlined_query, images, mode)
            .await
        {
            ui.set_transient_error(Some(err));
            ui.set_turn_active(false);
        }
    });
}

/// Apply one `AppEvent` received from `luna web`'s `/api/ws` stream.
pub(crate) async fn handle_remote_app_event(env: &mut Env<'_>, st: &mut TuiState, evt: AppEvent) {
    if evt.session_id() != env.session_id.as_str() {
        return;
    }

    if let Some(agent_evt) = app_event_to_agent_event(&evt) {
        let obs = build_observer(env);
        obs(agent_evt);
    }

    match evt {
        AppEvent::TurnStarted { query, .. } => {
            if !st.remote_turn_active {
                st.remote_turn_active = true;
                st.current_query = query;
                st.turn_start = std::time::Instant::now();
                env.ui.clear_memory_notices();
                env.ui.clear_live_state();
                env.in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                env.ui.set_turn_active(true);
                st.jump_to_latest();
            }
        }
        AppEvent::TurnFinished { .. } | AppEvent::TurnFailed { .. } => {
            let err_msg = match &evt {
                AppEvent::TurnFailed { error, .. } => Some(error.clone()),
                _ => None,
            };
            st.remote_turn_active = false;
            env.ui.set_turn_active(false);
            env.ui.clear_live_state();
            env.in_flight_tools
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();

            if let Ok(replayed) = env
                .store
                .replay_transcript(
                    env.session_id.as_str(),
                    env.config.session.resume_max_messages,
                )
                .await
            {
                st.turns = parse_turns_from_history(&replayed.history);
                st.settled_cache.clear();
                sync_turn_meta_len(env, st);
                st.jump_to_latest();
            }
            refresh_tabs(env, st).await;
            if let Some(msg) = err_msg {
                st.system_notices
                    .push(SystemNotice::new(format!("⚠ {msg}")));
            }
        }
        AppEvent::ModelChanged {
            provider, model, ..
        } => {
            *env.current_provider = provider.clone();
            *env.current_model = model.clone();
            let ctx_max = context_window(
                env.config,
                env.discovery.as_ref(),
                env.current_provider.as_str(),
                env.current_model.as_str(),
            );
            env.ui.set_status(model.as_str(), 0, ctx_max);
            for meta in &mut st.turn_meta {
                meta.model = model.clone();
            }
        }
        AppEvent::ApprovalRequested {
            request_id,
            request,
            ..
        } => {
            if let Some(bridge) = st.web_bridge.clone() {
                let (tx, rx) = tokio::sync::oneshot::channel();
                st.pending_modals.push_back(PendingModal::Approval {
                    req: request,
                    resp_tx: tx,
                });
                st.promote_pending_modal();
                let sid = env.session_id.clone();
                let ui = env.ui.clone();
                tokio::spawn(async move {
                    if let Ok(decision) = rx.await {
                        if let Err(err) = bridge.resolve_approval(&sid, &request_id, decision).await
                        {
                            ui.set_transient_error(Some(err));
                        }
                    }
                });
            }
        }
        AppEvent::ApprovalResolved { .. } => {
            if matches!(st.modal, ActiveModal::Approval { .. }) {
                st.modal = ActiveModal::None;
                st.promote_pending_modal();
            } else if let Some(pos) = st
                .pending_modals
                .iter()
                .position(|m| matches!(m, PendingModal::Approval { .. }))
            {
                st.pending_modals.remove(pos);
            }
        }
        AppEvent::ClarifyRequested {
            request_id,
            request,
            ..
        } => {
            if let Some(bridge) = st.web_bridge.clone() {
                let (tx, rx) = tokio::sync::oneshot::channel();
                st.pending_modals.push_back(PendingModal::Clarify {
                    req: request,
                    resp_tx: tx,
                });
                st.promote_pending_modal();
                let sid = env.session_id.clone();
                let ui = env.ui.clone();
                tokio::spawn(async move {
                    if let Ok(resp) = rx.await {
                        if let Err(err) = bridge.resolve_clarify(&sid, &request_id, resp).await {
                            ui.set_transient_error(Some(err));
                        }
                    }
                });
            }
        }
        AppEvent::ClarifyResolved { .. } => {
            if matches!(st.modal, ActiveModal::Clarify { .. }) {
                st.modal = ActiveModal::None;
                st.promote_pending_modal();
            } else if let Some(pos) = st
                .pending_modals
                .iter()
                .position(|m| matches!(m, PendingModal::Clarify { .. }))
            {
                st.pending_modals.remove(pos);
            }
        }
        AppEvent::SudoRequested {
            request_id,
            command,
            ..
        } => {
            if let Some(bridge) = st.web_bridge.clone() {
                let (tx, rx) = tokio::sync::oneshot::channel();
                st.pending_modals.push_back(PendingModal::Sudo {
                    prompt: format!("sudo password for: {command}"),
                    resp_tx: tx,
                });
                st.promote_pending_modal();
                let sid = env.session_id.clone();
                let ui = env.ui.clone();
                tokio::spawn(async move {
                    if let Ok(pwd) = rx.await {
                        if let Err(err) = bridge.resolve_sudo(&sid, &request_id, pwd).await {
                            ui.set_transient_error(Some(err));
                        }
                    }
                });
            }
        }
        AppEvent::SudoResolved { .. } => {
            if matches!(st.modal, ActiveModal::Sudo { .. }) {
                st.modal = ActiveModal::None;
                st.promote_pending_modal();
            } else if let Some(pos) = st
                .pending_modals
                .iter()
                .position(|m| matches!(m, PendingModal::Sudo { .. }))
            {
                st.pending_modals.remove(pos);
            }
        }
        AppEvent::JobCompleted {
            job_id,
            command,
            status,
            ..
        } => {
            st.system_notices.push(SystemNotice::new(format!(
                "Job {job_id} ({status}): {command}"
            )));
        }
        AppEvent::SubagentStarted { id, goal, .. } => {
            env.ui.start_delegate_task(&id, &goal);
        }
        AppEvent::SubagentProgress { id, activity, .. } => {
            env.ui.update_delegate_task(&id, &activity);
        }
        AppEvent::SubagentFinished { id, .. } => {
            env.ui.finish_delegate_task(&id);
        }
        _ => {}
    }
}

/// Interrupt the running turn on `luna web` when `remote_turn_active` is true.
pub(crate) fn cancel_remote_turn(env: &Env<'_>, st: &TuiState) {
    if !st.remote_turn_active {
        return;
    }
    if let Some(ref bridge) = st.web_bridge {
        let bridge = bridge.clone();
        let sid = env.session_id.clone();
        let ui = env.ui.clone();
        tokio::spawn(async move {
            if let Err(err) = bridge.interrupt_turn(&sid).await {
                ui.set_transient_error(Some(err));
            }
        });
    }
}
