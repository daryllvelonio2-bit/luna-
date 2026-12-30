//! Remote turn execution and live WebSocket event handling via `luna web`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use harness_app::events::AppEvent;
use harness_core::{AgentEvent, SessionStore};
use tokio_util::sync::CancellationToken;

use super::super::super::interactive::state::Env;
use super::super::super::observers::agent_observer;
use super::super::super::render::{interrupted_message_resume_prompt, TurnProcessItem};
use super::super::state::{ActiveModal, AgentMode, PendingModal, SettleReplayPending, TuiState};
use super::{apply_session_tabs, refresh_tabs, sync_turn_meta_len};
use crate::commands::context_window::context_window;

pub(crate) fn remote_working_mode(mode: AgentMode) -> &'static str {
    match mode {
        AgentMode::Default => "default",
        AgentMode::Work => "work",
        AgentMode::Plan => "plan",
    }
}

type SnapshotToolCall = crate::commands::chat::tui::web_bridge::RemoteToolCallSnapshot;

/// Whether a row was settled locally (never part of the daemon tool snapshot),
/// so a resync must carry it across from the streaming client's own state.
fn is_local_only_step(item: &TurnProcessItem) -> bool {
    item.is_thinking()
        || item.is_assistant_text()
        || item.is_user_message()
        || item.is_subagent_finished()
        || item.is_job_finished()
        || item.is_compaction()
}

fn same_tool_call(item: &TurnProcessItem, tool: &SnapshotToolCall) -> bool {
    item.tool_name == tool.name
        && item
            .arguments
            .as_ref()
            .is_some_and(|args| args == &tool.arguments)
}

/// Group locally-settled non-tool steps (thinking/prose/user/...) into the
/// bucket of the snapshot tool each precedes.
///
/// The daemon snapshot carries tool calls only: at every `ToolExecuting`
/// boundary it clears live reasoning/content because those segments became
/// settled rows on the streaming client. A TUI that already received those
/// live events therefore owns the only copy of earlier Thought/prose rows.
/// Local tool rows are NOT preserved: the snapshot replay rebuilds every
/// tool row authoritatively (so a lag-lost verdict/output can never shift
/// onto the wrong header). Local tool rows are only used to map each
/// non-tool step to the snapshot tool it was settled in front of; identity
/// is name + arguments, matched in order so repeated identical calls keep
/// distinct positions, and a step whose local tool row is missing attaches
/// to the next snapshot tool that matches a later local call.
fn preserved_step_buckets(
    preserved: &[TurnProcessItem],
    snapshot_tools: &[SnapshotToolCall],
) -> Vec<Vec<TurnProcessItem>> {
    // Map each local tool row ordinal to the snapshot tool index it pairs with
    // (the snapshot length when no later snapshot tool matches, i.e. trailing).
    let mut tool_to_snapshot: Vec<usize> = Vec::new();
    let mut next_snapshot_idx = 0usize;
    for item in preserved.iter().filter(|item| !is_local_only_step(item)) {
        let matched = snapshot_tools[next_snapshot_idx..]
            .iter()
            .position(|tool| same_tool_call(item, tool))
            .map(|offset| next_snapshot_idx + offset);
        let idx = matched.unwrap_or(snapshot_tools.len());
        if let Some(found) = matched {
            next_snapshot_idx = found + 1;
        }
        tool_to_snapshot.push(idx);
    }

    let mut buckets: Vec<Vec<TurnProcessItem>> = vec![Vec::new(); snapshot_tools.len() + 1];
    let mut local_tool_ordinal = 0usize;
    for item in preserved {
        if is_local_only_step(item) {
            let bucket = tool_to_snapshot
                .get(local_tool_ordinal)
                .copied()
                .unwrap_or(snapshot_tools.len());
            buckets[bucket].push(item.clone());
        } else {
            local_tool_ordinal += 1;
        }
    }
    buckets
}

/// Interleave preserved non-tool step buckets with the tool rows rebuilt from
/// the snapshot, one row per snapshot tool in snapshot order.
fn interleave_snapshot_tool_rows(
    buckets: Vec<Vec<TurnProcessItem>>,
    tool_rows: Vec<TurnProcessItem>,
) -> Vec<TurnProcessItem> {
    let tool_count = tool_rows.len();
    let mut tool_rows = tool_rows.into_iter();
    let mut rebuilt = Vec::new();
    for (idx, mut bucket) in buckets.into_iter().enumerate() {
        rebuilt.append(&mut bucket);
        if idx < tool_count {
            if let Some(row) = tool_rows.next() {
                rebuilt.push(row);
            }
        }
    }
    rebuilt.extend(tool_rows);
    rebuilt
}

/// Sync the current local working mode (`default` / `work` / `plan`) to `luna web`
/// when a remote bridge is attached.
pub(crate) fn sync_working_mode_remote(env: &Env<'_>, st: &TuiState) {
    let Some(bridge) = env.web_bridge.clone() else {
        return;
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let sid = env.session_id.clone();
    let mode = remote_working_mode(st.mode);
    let ui = env.ui.clone();
    tokio::spawn(async move {
        if let Err(err) = bridge.set_session_mode(&sid, mode).await {
            ui.set_transient_error(Some(err));
        }
    });
}

/// Build the stats for a just-settled remote turn from the event payload.
///
/// The TUI settle path replays the transcript to rebuild records (which
/// drops duration/tokens), so the footer facts are captured here, before
/// the replay, and attached to the last rebuilt turn afterwards. Clock
/// range derives as `now − duration_ms … now`, the same convention as the
/// classic REPL's `turn_stats`.
fn settled_turn_stats(
    evt: &AppEvent,
    provider: &str,
    model: &str,
    prices: &harness_core::PriceTable,
) -> Option<crate::commands::chat::render::TurnStats> {
    let AppEvent::TurnFinished {
        duration_ms,
        prompt_tokens,
        completion_tokens,
        cached_tokens,
        model_calls,
        model_retries,
        ..
    } = evt
    else {
        return None;
    };
    let duration = std::time::Duration::from_millis(*duration_ms);
    let finished_at = chrono::Local::now();
    let started_at =
        finished_at.checked_sub_signed(chrono::Duration::from_std(duration).unwrap_or_default());
    let usage = harness_core::TokenUsage {
        prompt_tokens: *prompt_tokens,
        completion_tokens: *completion_tokens,
        total_tokens: prompt_tokens.saturating_add(*completion_tokens),
        cached_tokens: *cached_tokens,
    };
    Some(crate::commands::chat::render::TurnStats {
        started_at,
        finished_at: Some(finished_at),
        duration,
        prompt_tokens: Some(*prompt_tokens),
        completion_tokens: Some(*completion_tokens),
        cached_tokens: (*cached_tokens > 0).then_some(*cached_tokens),
        rounds: (*model_calls > 0).then_some(*model_calls),
        model_retries: *model_retries,
        tool_count: 0,
        tool_time: std::time::Duration::ZERO,
        cost_usd: prices.cost(provider, model, &usage),
    })
}

/// Send a mid-turn redirect (`"redirect"`) or steering note (`"steer"`) to the active
/// remote turn on `luna web`, updating the live in-flight list and TUI notice strip.
pub(crate) fn send_remote_mid_turn_message(
    text: String,
    images: Vec<String>,
    send_mode: &'static str,
    _notice: String,
    process_label: &str,
    env: &Env<'_>,
    st: &mut TuiState,
) {
    let Some(bridge) = env.web_bridge.clone() else {
        return;
    };
    env.in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(TurnProcessItem::user_message(process_label));
    st.jump_to_latest();
    let sid = env.session_id.clone();
    let ui = env.ui.clone();
    tokio::spawn(async move {
        if let Err(err) = bridge.send_message(&sid, text, images, send_mode).await {
            ui.set_transient_error(Some(err));
        }
    });
}

fn build_observer(env: &Env<'_>) -> Arc<dyn Fn(AgentEvent) + Send + Sync> {
    agent_observer(
        env.ui.clone(),
        env.in_flight_tools.clone(),
        env.interruptions.clone(),
        env.todo_scope.clone(),
        env.compacting.clone(),
    )
}

fn parse_save_status(status: &str) -> harness_core::SaveStatus {
    match status.to_ascii_lowercase().as_str() {
        "updated" => harness_core::SaveStatus::Updated,
        "deleted" => harness_core::SaveStatus::Deleted,
        _ => harness_core::SaveStatus::Saved,
    }
}

pub(crate) fn app_event_to_agent_event_pub(evt: &AppEvent) -> Option<AgentEvent> {
    app_event_to_agent_event(evt)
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
            elapsed_secs,
            ..
        } => Some(AgentEvent::ToolExecuted {
            name: name.clone(),
            is_error: *is_error,
            output: output.clone(),
            elapsed_secs: *elapsed_secs,
        }),
        AppEvent::ContextTokensUpdated {
            tokens_used, reset, ..
        } => Some(AgentEvent::ContextTokensUpdated {
            tokens_used: *tokens_used,
            reset: *reset,
        }),
        AppEvent::CompactionStarted {
            forced, background, ..
        } => Some(AgentEvent::CompactionStarted {
            forced: *forced,
            background: *background,
        }),
        AppEvent::CompactionFinished {
            session_id,
            turns,
            messages,
            summary,
            error,
            background,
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
            background: *background,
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

/// Apply a fetched `RemoteActiveTurn` snapshot (plus remote delegate tasks)
/// onto the active TUI session state.
async fn apply_remote_active_snapshot(
    env: &Env<'_>,
    st: &mut TuiState,
    snap: crate::commands::chat::tui::web_bridge::RemoteActiveTurn,
) {
    if let Some(ref bridge) = env.web_bridge {
        if let Some(tasks) = bridge.fetch_session_tasks(env.session_id.as_str()).await {
            env.ui.sync_remote_delegate_tasks(&tasks);
        }
    }
    if st.active_turn.is_some() {
        // Local turn in flight: keep local live buffers untouched.
        return;
    }
    if !snap.active {
        st.remote_turn_active = false;
        env.ui.set_turn_active(false);
        env.ui.clear_live_state();
        env.in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        return;
    }

    let clean_query = crate::commands::chat::render::clean_user_query_for_transcript(&snap.query);
    if st
        .turns
        .last()
        .is_some_and(|t| t.reply.is_empty() && t.user_query == clean_query)
    {
        st.turns.pop();
        st.turn_meta.truncate(st.turns.len());
        st.settled_cache.clear();
    }

    st.remote_turn_active = true;
    if let Some(ref bridge) = env.web_bridge {
        bridge.mark_session_busy(env.session_id.as_str());
    }
    st.current_query = clean_query;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let elapsed_ms = now_ms.saturating_sub(snap.started_at_unix_ms);
    st.turn_start = std::time::Instant::now() - std::time::Duration::from_millis(elapsed_ms);

    env.ui.clear_memory_notices();
    // Running calls occupy positions 0..n in the live list (finished ones are
    // replayed as completed rows, not activities), so index over only those.
    let mut preserved_starts: Vec<std::time::Instant> = Vec::new();
    for (running_pos, _) in snap
        .tool_calls
        .iter()
        .filter(|tool| !tool.finished)
        .enumerate()
    {
        preserved_starts.push(
            env.ui
                .activity_started_at(running_pos)
                .unwrap_or_else(std::time::Instant::now),
        );
    }
    env.ui.clear_live_state();
    // A mid-turn resync must not discard steps this client has already
    // settled locally (thinking/prose/user rows built from live events): the
    // daemon snapshot carries tool calls only, with live reasoning cleared at
    // each tool boundary. Keep those non-tool rows in their positions, but
    // rebuild every tool row from the snapshot replay below instead of
    // reusing local tool rows — reusing them alongside the replay duplicated
    // calls, and a row whose verdict was lost in the lag stayed "pending" to
    // the next ToolExecuted, stamping later outputs/durations onto earlier
    // headers while their own rows vanished.
    let preserved_steps = {
        let mut tools = env
            .in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *tools)
    };
    let step_buckets = preserved_step_buckets(&preserved_steps, &snap.tool_calls);
    env.ui.set_turn_active(true);

    let obs = build_observer(env);
    let mut running_idx = 0usize;
    for tool in &snap.tool_calls {
        obs(AgentEvent::ToolExecuting {
            name: tool.name.clone(),
            arguments: tool.arguments.clone(),
        });
        if !tool.finished {
            let started = preserved_starts
                .get(running_idx)
                .copied()
                .unwrap_or_else(std::time::Instant::now);
            env.ui
                .backdate_activity(&tool.name, &tool.arguments, started);
            running_idx += 1;
        }
    }
    for tool in snap.tool_calls {
        if tool.finished {
            obs(AgentEvent::ToolExecuted {
                name: tool.name,
                is_error: tool.is_error.unwrap_or(false),
                output: tool.output,
                elapsed_secs: tool.elapsed_secs.unwrap_or(0.0),
            });
        } else if !tool.output.is_empty() {
            obs(AgentEvent::ToolOutput {
                name: tool.name,
                chunk: tool.output,
            });
        }
    }
    {
        let mut tools = env
            .in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let rebuilt_rows = std::mem::take(&mut *tools);
        *tools = interleave_snapshot_tool_rows(step_buckets, rebuilt_rows);
    }
    if !snap.reasoning.is_empty() {
        env.ui.push_reasoning(&snap.reasoning);
    }
    if !snap.content.is_empty() {
        env.ui.push_content(&snap.content);
    }
}

/// Hydrate any turn already running on `luna web` for `env.session_id` so a TUI
/// attaching mid-turn immediately renders in-flight reasoning, text, and tools.
pub(crate) async fn hydrate_remote_active_turn(env: &Env<'_>, st: &mut TuiState) {
    if st.active_turn.is_some() {
        return;
    }
    let Some(ref bridge) = env.web_bridge else {
        return;
    };
    let Some(snap) = bridge.fetch_active_turn(env.session_id.as_str()).await else {
        if let Some(tasks) = bridge.fetch_session_tasks(env.session_id.as_str()).await {
            env.ui.sync_remote_delegate_tasks(&tasks);
        }
        refresh_background_job_count(env).await;
        return;
    };
    apply_remote_active_snapshot(env, st, snap).await;
    refresh_background_job_count(env).await;
}

/// Resync transcript, active-turn state, and tab busy flags after switching back
/// to a parked session or after a WebSocket lag (`resync`) / reconnect.
pub(crate) async fn resync_remote_session(env: &mut Env<'_>, st: &mut TuiState) {
    // A resync may land after WS lag with any shape change, so this path
    // keeps the full clear (unlike the settle fast path's tail-only
    // invalidation in `handle_remote_app_event`).
    if let Ok(new_turns) = super::replay_and_parse(
        env.store.as_ref(),
        env.session_id.as_str(),
        env.config.session.resume_max_messages,
    )
    .await
    {
        let mut rebuilt = new_turns;
        super::carry_compaction_cards(&st.turns, &mut rebuilt);
        st.turns = rebuilt;
        st.settled_cache.clear();
        sync_turn_meta_len(env, st);
    }

    let Some(bridge) = env.web_bridge.clone() else {
        return;
    };
    bridge.refresh_busy_sessions().await;
    if let Some(snap) = bridge.fetch_active_turn(env.session_id.as_str()).await {
        apply_remote_active_snapshot(env, st, snap).await;
    } else if let Some(tasks) = bridge.fetch_session_tasks(env.session_id.as_str()).await {
        env.ui.sync_remote_delegate_tasks(&tasks);
    }
    refresh_background_job_count(env).await;
    refresh_tabs(env, st).await;
}

/// Whether a completed tool call may have spawned, detached, or stopped a
/// background shell job (so the footer should re-sync immediately).
pub(crate) fn output_may_change_background_jobs(tool_name: &str, output: &str) -> bool {
    if tool_name == "process" {
        return true;
    }
    matches!(tool_name, "terminal" | "shell" | "bash")
        && (output.contains("\"job_id\"") || output.contains("\"backgrounded\""))
}

/// Apply a fetched daemon job summary list into `env.ui`'s active shell jobs.
/// Only non-daemon shell jobs count — PTY terminal panes have their own chrome.
pub(crate) async fn sync_active_background_jobs_from_summaries(
    env: &Env<'_>,
    jobs: Vec<harness_core::tasks::JobSummary>,
) {
    let mut active = Vec::new();
    for j in jobs
        .into_iter()
        .filter(|j| !j.is_daemon && is_job_active_status(&j.status))
    {
        let mut tail_lines = Vec::new();
        if active.len() < 3 {
            if let Some(ref bridge) = env.web_bridge {
                if let Ok(polled) = bridge.poll_job(env.session_id.as_str(), &j.id, 7).await {
                    let tail_str = polled
                        .get("output_tail")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    tail_lines = tail_str
                        .lines()
                        .map(|l| l.trim_end().to_string())
                        .filter(|l| !l.trim().is_empty())
                        .collect();
                    if tail_lines.len() > 7 {
                        tail_lines.drain(..tail_lines.len() - 7);
                    }
                }
            }
        }
        active.push(crate::commands::chat::ui::ActiveBackgroundJob {
            id: j.id,
            elapsed_secs: j.elapsed_secs,
            tail_lines,
        });
    }
    env.ui.set_active_background_jobs(active);
}

/// Refresh the footer's running-background-jobs count: daemon jobs when
/// attached (web-only execution host), the local queue otherwise. Only
/// non-daemon shell jobs count — PTY terminal panes have their own chrome.
///
/// When attached to `luna web`, a transient `None` from `fetch_job_summaries`
/// preserves the last known count instead of clobbering it with the empty
/// local queue.
pub(crate) async fn refresh_background_job_count(env: &Env<'_>) {
    match &env.web_bridge {
        Some(bridge) => {
            if let Some(jobs) = bridge.fetch_job_summaries(env.session_id.as_str()).await {
                sync_active_background_jobs_from_summaries(env, jobs).await;
            }
        }
        None => {
            env.ui
                .set_background_job_count(env.bg_queue.list_active_shell_count());
        }
    }
}

/// Non-blocking twin of [`refresh_background_job_count`] for the TUI event
/// loop: spawns the daemon HTTP round-trips (`/jobs` + up to 3× `poll_job`)
/// off-loop behind an in-flight guard so keystrokes, cancels, and redraws
/// never stall waiting on background-job polling.
pub(crate) fn spawn_refresh_background_job_count(env: &Env<'_>) {
    static IN_FLIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(bridge) = env.web_bridge.clone() else {
        env.ui
            .set_background_job_count(env.bg_queue.list_active_shell_count());
        return;
    };
    if IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let sid = env.session_id.clone();
    let ui = env.ui.clone();
    tokio::spawn(async move {
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _guard = ResetGuard;
        if let Some(jobs) = bridge.fetch_job_summaries(&sid).await {
            let mut active = Vec::new();
            for j in jobs
                .into_iter()
                .filter(|j| !j.is_daemon && is_job_active_status(&j.status))
            {
                let mut tail_lines = Vec::new();
                if active.len() < 3 {
                    if let Ok(polled) = bridge.poll_job(&sid, &j.id, 7).await {
                        let tail_str = polled
                            .get("output_tail")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        tail_lines = tail_str
                            .lines()
                            .map(|l| l.trim_end().to_string())
                            .filter(|l| !l.trim().is_empty())
                            .collect();
                        if tail_lines.len() > 7 {
                            tail_lines.drain(..tail_lines.len() - 7);
                        }
                    }
                }
                active.push(crate::commands::chat::ui::ActiveBackgroundJob {
                    id: j.id,
                    elapsed_secs: j.elapsed_secs,
                    tail_lines,
                });
            }
            ui.set_active_background_jobs(active);
        }
    });
}

/// Whether `evt` is a high-frequency streaming delta that can be coalesced to
/// ~30 fps instead of forcing an immediate full redraw on every chunk.
pub(crate) fn is_streaming_delta_event(evt: &AppEvent) -> bool {
    matches!(
        evt,
        AppEvent::ContentDelta { .. }
            | AppEvent::ReasoningDelta { .. }
            | AppEvent::ToolOutput { .. }
            | AppEvent::ContextTokensUpdated { .. }
    )
}

fn is_job_active_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "running" | "pending" | "queued" | "in_progress"
    )
}

/// Submit a user turn through `luna web`, the single execution host.
///
/// Web-only: there is no local fallback. A missing bridge (daemon died) is a
/// visible error, never a silent local agent.
#[allow(clippy::too_many_arguments)]
pub(crate) fn launch_remote_or_local_turn(
    query: &str,
    display: Option<&str>,
    env: &Env<'_>,
    st: &mut TuiState,
) {
    launch_remote_or_local_turn_with_mode(query, display, None, env, st);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn launch_remote_or_local_turn_with_mode(
    query: &str,
    display: Option<&str>,
    send_mode: Option<&str>,
    env: &Env<'_>,
    st: &mut TuiState,
) {
    let Some(bridge) = env.web_bridge.clone() else {
        env.ui.set_transient_error(Some(
            "luna web daemon is not connected - restart Luna (chat requires the daemon)".into(),
        ));
        return;
    };

    let images = std::mem::take(&mut *st.pending_images.lock().unwrap_or_else(|e| e.into_inner()));
    let inlined_query = crate::commands::prompt_images::inline_image_paths(query);
    let display_query =
        crate::commands::prompt_images::strip_image_saved_paths(display.unwrap_or(query));

    let mut pre_steers = Vec::new();
    if let Ok(mut sq) = env.steer_handle.lock() {
        let mut kept = std::collections::VecDeque::new();
        while let Some(entry) = sq.pop_front() {
            if entry.starts_with(crate::commands::chat::render::BACKGROUND_SUBAGENT_RESUME_PREFIX) {
                kept.push_back(entry);
            } else {
                pre_steers.push(entry);
            }
        }
        *sq = kept;
    }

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

    let session_id = env.session_id.clone();
    bridge.mark_session_busy(&session_id);
    let approval_level = env.approval_level();
    let working_mode = remote_working_mode(st.mode);
    let effective_mode = send_mode.unwrap_or(if env.plan_mode.load(Ordering::SeqCst) {
        "plan"
    } else {
        "build"
    });
    let effective_mode = effective_mode.to_string();
    let ui = env.ui.clone();
    tokio::spawn(async move {
        if let Err(err) = bridge
            .set_session_approvals(&session_id, approval_level)
            .await
        {
            ui.set_transient_error(Some(err));
        }
        if let Err(err) = bridge.set_session_mode(&session_id, working_mode).await {
            ui.set_transient_error(Some(err));
        }
        match bridge
            .send_message(&session_id, inlined_query, images, &effective_mode)
            .await
        {
            Ok(()) => {
                if !pre_steers.is_empty() {
                    if let Err(err) = bridge
                        .send_message(&session_id, pre_steers.join("\n\n"), Vec::new(), "steer")
                        .await
                    {
                        ui.set_transient_error(Some(err));
                    }
                }
            }
            Err(err) => {
                bridge.emit_local_turn_failed(&session_id, err);
            }
        }
    });
}

/// Submit a `/continue` wake through `luna web`: the daemon replays the
/// stored transcript and the model picks up from its last turn. Nothing new
/// is sent as a user prompt — the message body stays empty and the mode
/// tells the daemon to continue instead of starting a fresh prompt turn.
#[allow(clippy::too_many_arguments)]
pub(crate) fn launch_continue_turn(display: Option<&str>, env: &Env<'_>, st: &mut TuiState) {
    let Some(bridge) = env.web_bridge.clone() else {
        env.ui.set_transient_error(Some(
            "luna web daemon is not connected - restart Luna (chat requires the daemon)".into(),
        ));
        return;
    };

    env.ui.clear_memory_notices();
    env.ui.set_turn_active(true);
    st.current_cancel = CancellationToken::new();
    st.current_query = display.unwrap_or("/continue").to_string();
    st.turn_start = std::time::Instant::now();
    st.remote_turn_active = true;
    st.jump_to_latest();
    env.in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    env.ui.clear_live_state();

    let session_id = env.session_id.clone();
    bridge.mark_session_busy(&session_id);
    let approval_level = env.approval_level();
    let working_mode = remote_working_mode(st.mode);
    let ui = env.ui.clone();
    tokio::spawn(async move {
        if let Err(err) = bridge
            .set_session_approvals(&session_id, approval_level)
            .await
        {
            ui.set_transient_error(Some(err));
        }
        if let Err(err) = bridge.set_session_mode(&session_id, working_mode).await {
            ui.set_transient_error(Some(err));
        }
        if let Err(err) = bridge
            .send_message(&session_id, String::new(), Vec::new(), "continue")
            .await
        {
            bridge.emit_local_turn_failed(&session_id, err);
        }
    });
}

/// Whether the foreground queue has a waiting message and nothing (local turn,
/// remote turn, or compaction) is blocking its launch.
pub(crate) fn can_drain_active_queue(st: &TuiState, compacting: bool) -> bool {
    // A held `auto` setup gate parks every queued message: sending one would run a turn whose
    // mutating calls nothing judges. The gate is cleared once the decider is configured.
    if st.decision_gate.is_some() {
        return false;
    }
    !st.is_turn_active() && !compacting && !st.queue.is_empty()
}

/// Drain one queued message from `st.queue` when neither a local turn nor a
/// remote turn nor compaction is in flight.
pub(crate) fn drain_active_queue(env: &Env<'_>, st: &mut TuiState) -> bool {
    if !can_drain_active_queue(st, env.compacting.load(Ordering::SeqCst)) {
        return false;
    }
    let Some(next_query) = st.queue.pop_front() else {
        return false;
    };
    env.ui.set_queue_depth(st.queue.len());
    launch_remote_or_local_turn_with_mode(&next_query, None, Some("queue"), env, st);
    true
}

/// How often the idle watchdog re-checks daemon ground truth (job/delegate
/// completion) when no completion event has arrived. Poll results are
/// authoritative: a completion lost to a dead socket or a lagged broadcast
/// is still detected here within one interval.
pub(crate) const WATCHDOG_SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a `JobSummary` status string means the job stopped.
fn job_status_stopped(status: &str) -> bool {
    !status.eq_ignore_ascii_case("running")
}

/// Whether a subagent record reached a terminal state.
fn subagent_terminal(record: &harness_core::tools::delegate::SubagentTaskRecord) -> bool {
    matches!(
        record.status,
        harness_core::tools::delegate::SubagentStatus::Completed { .. }
            | harness_core::tools::delegate::SubagentStatus::Failed { .. }
    )
}

/// Poll the daemon for this session's jobs/subagents and pend a reacting
/// turn for anything that transitioned running→done since the last sweep
/// (or since the matching completion event, which seeds the same sets).
/// Seeding on first sweep avoids waking on history that finished long ago.
pub(crate) async fn watchdog_sweep(env: &Env<'_>, st: &mut TuiState) {
    let Some(bridge) = env.web_bridge.as_ref() else {
        return;
    };
    let first = st.last_watchdog_sweep.is_none();
    st.last_watchdog_sweep = Some(std::time::Instant::now());
    let sid = env.session_id.as_str();

    if let Some(jobs) = bridge.fetch_job_summaries(sid).await {
        for job in &jobs {
            if job_status_stopped(&job.status) {
                if !first && st.watchdog_known_jobs.remove(&job.id) {
                    st.pending_job_turn
                        .get_or_insert_with(|| (sid.to_string(), std::time::Instant::now()));
                }
            } else {
                st.watchdog_known_jobs.insert(job.id.clone());
            }
        }
        // Reuse the fetched summaries so the footer count stays accurate even
        // when the periodic refresh timer raced a busy turn.
        sync_active_background_jobs_from_summaries(env, jobs).await;
    }
    if let Some(records) = bridge.fetch_session_tasks(sid).await {
        for rec in &records {
            if subagent_terminal(rec) {
                if !first && st.watchdog_known_subs.remove(&rec.id) {
                    st.pending_delegate_turn
                        .get_or_insert_with(|| (sid.to_string(), std::time::Instant::now()));
                }
            } else {
                st.watchdog_known_subs.insert(rec.id.clone());
            }
        }
    }
}

/// Drain a pended completion turn (job or delegate) when the composer is
/// quiet — the TUI twin of the classic REPL tick's auto-resume block.
/// Returns true when a turn was launched.
pub(crate) fn drain_pending_completion_turn(env: &Env<'_>, st: &mut TuiState) -> bool {
    // A turn that started after the completion already replayed its stored
    // system message; starting another would double-answer it.
    let job_ready = st.pending_job_turn.as_ref().is_some_and(|(sid, at)| {
        sid == env.session_id.as_str() && !(st.is_turn_active() && st.turn_start > *at)
    });
    let sub_ready = st.pending_delegate_turn.as_ref().is_some_and(|(sid, at)| {
        sid == env.session_id.as_str() && !(st.is_turn_active() && st.turn_start > *at)
    });
    if job_ready {
        st.pending_job_turn = None;
    }
    if sub_ready {
        st.pending_delegate_turn = None;
    }
    if !job_ready && !sub_ready {
        return false;
    }
    let draft = st.composer.text.clone();
    let images = st
        .pending_images
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len();
    if !crate::commands::chat::turn::can_auto_resume(
        st.is_turn_active(),
        env.compacting.load(Ordering::SeqCst),
        st.queue.len(),
        &draft,
        images,
        !matches!(st.modal, ActiveModal::None),
        env.plan_mode.load(Ordering::SeqCst),
    ) {
        // Still busy: keep the pend for the next idle hook.
        if job_ready {
            st.pending_job_turn = Some((env.session_id.clone(), std::time::Instant::now()));
        }
        if sub_ready {
            st.pending_delegate_turn = Some((env.session_id.clone(), std::time::Instant::now()));
        }
        return false;
    }
    let prompt = if job_ready {
        crate::commands::chat::render::background_job_resume_prompt()
    } else {
        crate::commands::chat::render::background_subagent_resume_prompt()
    };
    launch_remote_or_local_turn_with_mode(&prompt, None, Some("continue"), env, st);
    true
}

/// Refresh the session-tab strip after a remote turn settles, deferred off-loop.
///
/// The tab listing aggregates every session, so it must not delay the frame
/// that shows the settled transcript; at the settle site this runs only
/// after `jump_to_latest` has queued the transcript swap. A spawned task
/// lists sessions from a cloned store handle and sends the records over
/// `st.tabs_refresh_tx`; the event loop applies them via
/// `apply_session_tabs`. The store's `list()` runs on the SQLite connection
/// pool (async, no blocking lock held across the await), so spawning it
/// cannot stall the settle.
/// Fold in an off-loop settle replay when it has landed. Polled at the top of
/// every event-loop iteration (cheap `try_recv` while pending); returns true
/// when a replay was applied so the caller can force a redraw. Until this
/// runs, `remote_turn_active` stays up as the settle gate — queued messages
/// must not launch into a session whose transcript hasn't settled yet — but
/// key input and drawing never wait on the replay itself.
pub(crate) async fn apply_settle_replay(env: &mut Env<'_>, st: &mut TuiState) -> bool {
    let Some(mut pending) = st.settle_replay.take() else {
        return false;
    };
    let new_turns = match pending.rx.try_recv() {
        Ok(Ok(turns)) => turns,
        Ok(Err(_)) | Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
            // Replay failed or the task died: drop the gate so the composer
            // unblocks; the on-screen turns stay as they were (a later resync
            // rebuilds them from the store). A relaunched turn that started
            // during the replay keeps the gate up instead.
            if let Some(query) = pending.relaunched_query.take() {
                st.current_query = query;
                st.turn_start = std::time::Instant::now();
                env.ui.set_turn_active(true);
                return true;
            }
            st.remote_turn_active = false;
            drain_active_queue(env, st);
            return true;
        }
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
            st.settle_replay = Some(pending);
            return false;
        }
    };

    let previous_turns_len = pending.previous_turns_len;
    let mut rebuilt = new_turns;
    super::carry_compaction_cards(&st.turns, &mut rebuilt);
    st.turns = rebuilt;
    // Perf: a settle normally appends (or rewrites) only the last turn. Keep
    // earlier turns' rendered lines instead of forcing a full
    // settled-transcript rebuild on the next frame: same length invalidates
    // from the last turn, growth is append-only, shrink clears.
    if st.turns.len() == previous_turns_len && !st.turns.is_empty() {
        let last = st.turns.len() - 1;
        st.settled_cache.invalidate_from_turn(last);
    } else if st.turns.len() < previous_turns_len {
        st.settled_cache.clear();
    }
    sync_turn_meta_len(env, st);
    // Attach the settled turn's facts (dropped by the replay) to the rebuilt
    // last turn so its footer can show tokens, rounds and tok/s.
    if let Some(stats) = pending.pending_stats.take() {
        if let (Some(turn), Some(meta)) = (st.turns.last_mut(), st.turn_meta.last_mut()) {
            let tool_count = turn
                .tool_items
                .iter()
                .filter(|it| !it.is_thinking() && !it.is_assistant_text() && !it.is_user_message())
                .count();
            let tool_time: std::time::Duration = turn
                .tool_items
                .iter()
                .filter(|it| !it.is_thinking() && !it.is_assistant_text() && !it.is_user_message())
                .filter_map(|it| it.duration_secs)
                .fold(std::time::Duration::ZERO, |acc, secs| {
                    acc + std::time::Duration::from_secs_f32(secs.max(0.0))
                });
            let mut stats = stats;
            stats.tool_count = tool_count;
            stats.tool_time = tool_time;
            turn.duration = stats.duration;
            meta.output_tokens = stats.completion_tokens;
            meta.stats = Some(stats);
        }
    }
    st.jump_to_latest();
    // A relaunched turn started during this replay (daemon drained the
    // preserved steer/queue prompt right after the settle). Re-adopt it:
    // keep the settle gate up and restore the UI turn bit, and drop any
    // local queue copy of that same prompt — the daemon already owns it,
    // and re-launching it from `drain_active_queue` below would send it
    // twice. Without this the session settles to idle while the daemon
    // progresses, matching the reported "ended, but working on reopen".
    let relaunched_query = pending.relaunched_query.take();
    if let Some(query) = relaunched_query {
        st.remote_turn_active = true;
        st.current_query = query.clone();
        st.turn_start = std::time::Instant::now();
        env.ui.set_transient_error(None);
        env.ui.set_turn_active(true);
        if let Some(pos) = st.queue.iter().position(|q| q.trim() == query.trim()) {
            st.queue.remove(pos);
            env.ui.set_queue_depth(st.queue.len());
        }
        return true;
    }
    st.remote_turn_active = false;

    // When the settle arrived via a local Esc (`cancel_pending` was true
    // before the gate dropped), a steer/redirect the daemon already stored
    // in the transcript was delivered into a turn that then died before any
    // model call acted on it. Dropping the local queued copy alone leaves
    // that message unanswered while the session looks stopped. Resume it:
    // the replay above already carries the delivered row, so a single
    // continue-style prompt (the local TUI's
    // `interrupted_message_resume_prompt`) makes the next turn take the
    // message up without re-sending its text. A duplicate is also dropped
    // when the daemon's own cancel drain relaunched — `settled` in that
    // case is a fresh turn, not this settle — but the queue here is the
    // foreground copy the daemon does not own, so resuming it is the only
    // launch that covers it.
    let settle_after_cancel = pending.settle_after_cancel;
    if settle_after_cancel && !st.queue.is_empty() {
        let delivered: Vec<String> = st
            .turns
            .iter()
            .rev()
            .take(4)
            .flat_map(|turn| {
                let mut texts = vec![turn.user_query.clone()];
                texts.extend(
                    turn.tool_items
                        .iter()
                        .filter(|item| item.is_user_message())
                        .map(|item| item.output.clone()),
                );
                texts
            })
            .collect();
        let needle_hit = |queued: &str| {
            let needle = queued.trim();
            !needle.is_empty() && delivered.iter().any(|stored| stored.contains(needle))
        };
        if st.queue.front().is_some_and(|q| needle_hit(q)) {
            // Stored-but-unanswered: keep the copy out of the queue (it is
            // already in the transcript) and resume once, ahead of anything
            // genuinely new that is still waiting.
            let mut kept: std::collections::VecDeque<String> = st
                .queue
                .drain(..)
                .filter(|queued| !needle_hit(queued))
                .collect();
            if kept
                .front()
                .is_some_and(|q| *q == interrupted_message_resume_prompt())
            {
                kept.pop_front();
            }
            kept.push_front(interrupted_message_resume_prompt());
            st.queue.append(&mut kept);
            env.ui.set_queue_depth(st.queue.len());
        }
    }

    // Orchestrator hand-off: switch phase on the daemon and continue the same
    // session there (web-only equivalent of the old local `enter_phase`).
    if let Some(handoff) = pending.handoff.take() {
        if let Some(name) = st.active_orchestrator.clone() {
            if let Some(orch) = env.config.orchestrators.get(&name).cloned() {
                let phase: super::orchestrator::Phase = handoff.clone().into();
                let block = super::orchestrator::build_handoff_block(&name, &orch, &handoff);
                let spec = super::orchestrator::phase_spec(&orch, phase, 0);
                match super::orchestrator::switch_agent_phase(
                    env,
                    st,
                    &spec,
                    st.reasoning_effort,
                    block,
                    phase,
                )
                .await
                {
                    Ok(switched) => {
                        st.phase = phase;
                        st.reasoning_effort = switched.effort;
                        *env.current_provider = switched.provider;
                        *env.current_model = switched.model.clone();
                        launch_remote_or_local_turn_with_mode(
                            super::orchestrator::HANDOFF_CONTINUE_PROMPT,
                            None,
                            Some("steer"),
                            env,
                            st,
                        );
                    }
                    Err(error) => {
                        env.ui.set_transient_error(Some(format!(
                            "Orchestrator hand-off failed: {error}"
                        )));
                    }
                }
            }
        }
    }
    drain_active_queue(env, st);
    true
}

fn refresh_tabs_after_settle(env: &Env<'_>, st: &TuiState) {
    // Preserve the 500ms throttle `refresh_tabs` applies sender-side: its
    // counter is a function-local static in `sessions.rs` (not shared), so
    // coalesce here with a dedicated static before spawning. Duplicated
    // state is acceptable: this only gates the settle-path spawn, while
    // `refresh_tabs` keeps its own gate for the other call sites.
    static LAST_SETTLE_TAB_REFRESH: std::sync::OnceLock<
        std::sync::Mutex<Option<std::time::Instant>>,
    > = std::sync::OnceLock::new();
    {
        let mut last = LAST_SETTLE_TAB_REFRESH
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if last.is_some_and(|prev| now.duration_since(prev) < std::time::Duration::from_millis(500))
        {
            return;
        }
        *last = Some(now);
    }
    let store = env.store.clone();
    let tx = st.tabs_refresh_tx.clone();
    tokio::spawn(async move {
        if let Ok(sessions) = store.list().await {
            let _ = tx.send(sessions);
        }
    });
}

/// Apply a deferred tab-refresh payload landed via `tabs_refresh_rx`.
///
/// Shown-name changes land by re-deriving from the records in
/// `apply_session_tabs`; when the currently displayed session's own record
/// differs from the payload entry, the fresh record wins (its title/name
/// is the authority), exactly as the awaited `refresh_tabs` path did.
pub(crate) async fn apply_deferred_tabs_refresh(
    env: &Env<'_>,
    st: &mut TuiState,
    sessions: Vec<harness_core::SessionRecord>,
) {
    apply_session_tabs(env, st, sessions).await;
}

/// Queue a prompt for its owning session, parked or orphaned. Returns the
/// receiver half; the caller spawns the daemon resolver for it.
fn queue_pending_modal_for_session(st: &mut TuiState, session_id: &str, pending: PendingModal) {
    if let Some(slot) = st.background_sessions.get_mut(session_id) {
        slot.pending_modals.push_back(pending);
    } else {
        st.orphan_pending_modals
            .entry(session_id.to_string())
            .or_default()
            .push_back(pending);
    }
}

/// Remove exactly one prompt by daemon request id from the active modal or
/// queue. A resolved event for a different request leaves this session's
/// waiting prompt untouched.
fn remove_pending_modal_by_id(st: &mut TuiState, request_id: &str) {
    let active_matches = match &st.modal {
        ActiveModal::Approval { request_id: id, .. }
        | ActiveModal::Clarify { request_id: id, .. }
        | ActiveModal::Sudo { request_id: id, .. } => id == request_id,
        _ => false,
    };
    if active_matches {
        st.modal = ActiveModal::None;
        st.promote_pending_modal();
        return;
    }
    if let Some(pos) = st
        .pending_modals
        .iter()
        .position(|m| m.request_id() == request_id)
    {
        st.pending_modals.remove(pos);
    }
}

/// Route an event for a session that is not displayed. Interactive prompts
/// survive with their owning session (parked slot or orphan queue adopted
/// on switch); resolved events remove only that exact request. Other
/// lifecycle events need no mutation here: bridge busy badges track them
/// and transcript/active-turn state hydrates on return.
fn handle_background_remote_event(env: &Env<'_>, st: &mut TuiState, evt: AppEvent) {
    let session_id = evt.session_id().to_string();
    let Some(bridge) = env.web_bridge.clone() else {
        return;
    };
    match evt {
        AppEvent::ApprovalRequested {
            request_id,
            request,
            ..
        } => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            queue_pending_modal_for_session(
                st,
                &session_id,
                PendingModal::Approval {
                    request_id: request_id.clone(),
                    req: request,
                    resp_tx: tx,
                },
            );
            let sid = session_id.clone();
            let ui = env.ui.clone();
            tokio::spawn(async move {
                if let Ok(decision) = rx.await {
                    if let Err(err) = bridge.resolve_approval(&sid, &request_id, decision).await {
                        ui.set_transient_error(Some(err));
                    }
                }
            });
        }
        AppEvent::ClarifyRequested {
            request_id,
            request,
            ..
        } => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            queue_pending_modal_for_session(
                st,
                &session_id,
                PendingModal::Clarify {
                    request_id: request_id.clone(),
                    req: request,
                    resp_tx: tx,
                },
            );
            let sid = session_id.clone();
            let ui = env.ui.clone();
            tokio::spawn(async move {
                if let Ok(resp) = rx.await {
                    if let Err(err) = bridge.resolve_clarify(&sid, &request_id, resp).await {
                        ui.set_transient_error(Some(err));
                    }
                }
            });
        }
        AppEvent::SudoRequested {
            request_id,
            command,
            ..
        } => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            queue_pending_modal_for_session(
                st,
                &session_id,
                PendingModal::Sudo {
                    request_id: request_id.clone(),
                    prompt: format!("sudo password for: {command}"),
                    resp_tx: tx,
                },
            );
            let sid = session_id.clone();
            let ui = env.ui.clone();
            tokio::spawn(async move {
                if let Ok(pwd) = rx.await {
                    if let Err(err) = bridge.resolve_sudo(&sid, &request_id, pwd).await {
                        ui.set_transient_error(Some(err));
                    }
                }
            });
        }
        AppEvent::ApprovalResolved { request_id, .. }
        | AppEvent::ClarifyResolved { request_id, .. }
        | AppEvent::SudoResolved { request_id, .. } => {
            remove_background_pending_modal_by_id(st, &session_id, &request_id);
        }
        _ => {}
    }
}

fn remove_background_pending_modal_by_id(st: &mut TuiState, session_id: &str, request_id: &str) {
    if let Some(slot) = st.background_sessions.get_mut(session_id) {
        slot.remove_pending_by_request_id(request_id);
        return;
    }
    if let Some(queue) = st.orphan_pending_modals.get_mut(session_id) {
        if let Some(pos) = queue.iter().position(|m| m.request_id() == request_id) {
            queue.remove(pos);
        }
        if queue.is_empty() {
            st.orphan_pending_modals.remove(session_id);
        }
    }
}

/// Apply one `AppEvent` received from `luna web`'s `/api/ws` stream.
pub(crate) async fn handle_remote_app_event(env: &mut Env<'_>, st: &mut TuiState, evt: AppEvent) {
    if evt.session_id() != env.session_id.as_str() {
        handle_background_remote_event(env, st, evt);
        return;
    }

    // A cancel already fired locally (`interrupt_turn` dropped the UI's
    // turn-active bit and stopped live activity): this settling turn's
    // remaining observer replay must not resurrect streamed text, tool
    // rows or a spinner the user just saw stop. The transcript replay
    // below still runs — it is the correctness backstop — and the queue
    // still drains. Ordinary turns (UI bit up) replay as before.
    let settle_after_cancel = super::cancel_pending(env, st);

    if !settle_after_cancel {
        if let Some(agent_evt) = app_event_to_agent_event(&evt) {
            let obs = build_observer(env);
            obs(agent_evt);
        }
    }

    let refresh_bg_after_tool = matches!(
        &evt,
        AppEvent::ToolExecuted { name, output, .. }
            if output_may_change_background_jobs(name, output)
    );

    match evt {
        AppEvent::TurnStarted { query, .. } => {
            if !st.remote_turn_active {
                st.remote_turn_active = true;
                st.current_query = query;
                st.turn_start = std::time::Instant::now();
                env.ui.set_transient_error(None);
                env.ui.clear_memory_notices();
                env.ui.clear_live_state();
                env.in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                env.ui.set_turn_active(true);
                st.jump_to_latest();
            } else if let Some(pending) = st.settle_replay.as_mut() {
                // Relaunch during settle replay: the daemon already drained
                // the preserved steer/queue prompt into a fresh turn. Render it
                // right away instead of hiding it behind the background SQLite
                // replay, while still stashing `relaunched_query` so
                // `apply_settle_replay` keeps the gate up when replay lands.
                pending.relaunched_query = Some(query.clone());
                st.current_query = query;
                st.turn_start = std::time::Instant::now();
                env.ui.set_transient_error(None);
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
            // A settle racing a local Esc is a cancellation, not a failure
            // to surface: the `TurnFailed` the daemon emits for the
            // cancelled turn carries the interrupt error, and painting it
            // as a fresh transient error over the instant stop would read
            // as a freeze-then-error. Ordinary failures still surface.
            if !settle_after_cancel {
                if let AppEvent::TurnFailed { error, .. } = &evt {
                    env.ui.set_transient_error(Some(
                        error.to_string().trim_start_matches("✖ ").to_string(),
                    ));
                }
            }
            let handoff = match &evt {
                AppEvent::TurnFinished { handoff, .. } => handoff.clone(),
                _ => None,
            };
            env.ui.set_turn_active(false);
            env.ui.clear_live_state();
            env.in_flight_tools
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();

            let pending_stats = settled_turn_stats(
                &evt,
                env.current_provider.as_str(),
                env.current_model.as_str(),
                &env.config.usage.price_table(),
            );
            let previous_turns_len = st.turns.len();
            // Replay OFF-LOOP: awaiting several hundred message parses inline
            // here froze key input for seconds on long sessions, right at the
            // moment Esc's user reaches for the composer. The replay runs on a
            // spawned task (multi-thread runtime); `apply_settle_replay` folds
            // it in when it lands. `remote_turn_active` stays up until then —
            // it is the settle gate, and `cancel_pending` reads exactly that
            // combination (remote up, UI bit down) while the replay is out.
            let store = env.store.clone();
            let sid = env.session_id.clone();
            let limit = env.config.session.resume_max_messages;
            let tui_notify = env.ui.tui_notifier();
            let (tx, rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let res = match store.replay_display(&sid, limit, None).await {
                    Ok(replayed) => {
                        let history = replayed.history;
                        tokio::task::spawn_blocking(move || {
                            crate::commands::chat::render::parse_turns_from_history(&history)
                        })
                        .await
                        .map_err(|e| format!("transcript parse task failed: {e}"))
                    }
                    Err(e) => Err(e.to_string()),
                };
                let _ = tx.send(res);
                // Wake the event loop immediately so `apply_settle_replay`
                // folds the settled/cancelled turn in without waiting for the
                // next animation tick.
                tui_notify.notify_one();
            });
            st.settle_replay = Some(SettleReplayPending {
                rx,
                pending_stats,
                previous_turns_len,
                handoff,
                settle_after_cancel,
                relaunched_query: None,
            });
            // Tabs refresh is deferred off-loop (see
            // `refresh_tabs_after_settle`): the settled transcript must not
            // wait on the all-sessions listing.
            refresh_tabs_after_settle(env, st);
            spawn_refresh_background_job_count(env);
            // The queue drains in `apply_settle_replay`, once the replayed
            // transcript is folded in and the settle gate drops.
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
            if let Some(bridge) = env.web_bridge.clone() {
                let (tx, rx) = tokio::sync::oneshot::channel();
                st.pending_modals.push_back(PendingModal::Approval {
                    request_id: request_id.clone(),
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
        AppEvent::ApprovalResolved { request_id, .. } => {
            remove_pending_modal_by_id(st, &request_id);
        }
        AppEvent::ClarifyRequested {
            request_id,
            request,
            ..
        } => {
            if let Some(bridge) = env.web_bridge.clone() {
                let (tx, rx) = tokio::sync::oneshot::channel();
                st.pending_modals.push_back(PendingModal::Clarify {
                    request_id: request_id.clone(),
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
        AppEvent::ClarifyResolved { request_id, .. } => {
            remove_pending_modal_by_id(st, &request_id);
        }
        AppEvent::SudoRequested {
            request_id,
            command,
            ..
        } => {
            if let Some(bridge) = env.web_bridge.clone() {
                let (tx, rx) = tokio::sync::oneshot::channel();
                st.pending_modals.push_back(PendingModal::Sudo {
                    request_id: request_id.clone(),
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
        AppEvent::SudoResolved { request_id, .. } => {
            remove_pending_modal_by_id(st, &request_id);
        }
        AppEvent::JobCompleted {
            job_id,
            command,
            status,
            elapsed_secs,
            ..
        } => {
            // Plain arrow notice, same design as subagent finishes: the
            // stored system message + resume turn already carry the data;
            // this is only the visible transcript line. Output tail is not
            // on the event — the turn's own replay/log holds the rest.
            {
                let mut tools = env
                    .in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !tools
                    .iter()
                    .any(|t| t.is_job_finished() && t.call_formatted.contains(&job_id))
                {
                    tools.push(
                        crate::commands::chat::render::TurnProcessItem::job_finished(
                            &job_id, &status, &command, "",
                        ),
                    );
                }
            }
            // Seed the watchdog set so the periodic sweep does not re-pend
            // a completion the event already handled, and drop the job from
            // the footer count right away.
            st.watchdog_known_jobs.remove(&job_id);
            env.ui.remove_active_background_job(&job_id);
            // Wake the session even if the turn that spawned the job has
            // already ended: store the completion the way the classic REPL
            // does (`tick::job`) and pend a reacting turn, drained by the
            // idle hook in the event loop. Without this the notice is the
            // only trace and an ended turn never resumes — the completion
            // strands until the user types something.
            let completion = harness_core::tasks::JobCompletion {
                id: job_id.clone(),
                command: command.clone(),
                status: status.clone(),
                elapsed_secs,
                log_path: String::new(),
                output_tail: String::new(),
                session_id: Some(env.session_id.clone()),
            };
            let message = harness_core::Message::system(
                crate::commands::chat::render::format_job_system_message(&completion),
            );
            let _ = env
                .store
                .append(env.session_id.as_str(), &message, false)
                .await;
            st.pending_job_turn
                .get_or_insert_with(|| (env.session_id.clone(), std::time::Instant::now()));
        }
        AppEvent::SubagentStarted { id, goal, .. } => {
            env.ui.start_delegate_task(&id, &goal);
        }
        AppEvent::SubagentProgress { id, activity, .. } => {
            env.ui.update_delegate_task(&id, &activity);
        }
        AppEvent::SubagentFinished {
            id,
            success,
            summary,
            ..
        } => {
            env.ui
                .finish_delegate_task_with_result(&id, success, &summary);
            {
                let mut tools = env
                    .in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !tools.iter().any(|t| {
                    t.is_subagent_finished()
                        && t.call_formatted
                            == if success {
                                "↳ Subagent finished"
                            } else {
                                "↳ Subagent failed"
                            }
                        && t.output == summary
                }) {
                    tools.push(
                        crate::commands::chat::render::TurnProcessItem::subagent_finished(
                            success, summary,
                        ),
                    );
                }
            }
            st.watchdog_known_subs.remove(&id);
            // Same wake as JobCompleted: store the child's result and pend
            // a reacting turn so an idle/dead session resumes instead of
            // stranding the finished card. The daemon already persisted
            // the completion notice; appending the system message here is
            // idempotent-enough for replay (deduped by the resume sentinel
            // on the next turn) and matches the classic REPL contract.
            let _ = success;
            st.pending_delegate_turn
                .get_or_insert_with(|| (env.session_id.clone(), std::time::Instant::now()));
        }
        _ => {}
    }

    if refresh_bg_after_tool {
        spawn_refresh_background_job_count(env);
    }
}

/// Interrupt the running turn on `luna web` when `remote_turn_active` is true.
pub(crate) fn cancel_remote_turn(env: &Env<'_>, st: &TuiState) {
    if !st.remote_turn_active {
        return;
    }
    if let Some(ref bridge) = env.web_bridge {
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

#[cfg(test)]
mod settled_cached_tokens_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn turn_finished(cached_tokens: u32) -> AppEvent {
        AppEvent::TurnFinished {
            session_id: "test-session".into(),
            reply: "ok".into(),
            duration_ms: 1_000,
            prompt_tokens: 10_000,
            completion_tokens: 500,
            cached_tokens,
            model_calls: 2,
            model_retries: 0,
            handoff: None,
            replayed: None,
        }
    }

    /// Downstream conversion in the remote settle path: the wire `u32`
    /// `cached_tokens` becomes `TurnStats.cached_tokens: Option<u32>` —
    /// `0` means "not reported" (`None`, fed by old daemons' default),
    /// any positive count passes through verbatim.
    #[test]
    fn cached_zero_becomes_none_positive_passes_through() {
        let prices = harness_core::PriceTable::default();

        let unreported = settled_turn_stats(&turn_finished(0), "openai", "gpt-4o", &prices)
            .expect("TurnFinished yields stats");
        assert_eq!(unreported.cached_tokens, None);

        let reported = settled_turn_stats(&turn_finished(4_600), "openai", "gpt-4o", &prices)
            .expect("TurnFinished yields stats");
        assert_eq!(reported.cached_tokens, Some(4_600));

        let one = settled_turn_stats(&turn_finished(1), "openai", "gpt-4o", &prices)
            .expect("TurnFinished yields stats");
        assert_eq!(one.cached_tokens, Some(1));
    }

    /// The converted count drives the footer-level outcomes: a positive
    /// cached read yields a cached share, `None` (from wire `0`) never
    /// renders one — the same zero/full-superset guards
    /// `TurnStats::cached_share` already enforces.
    #[test]
    fn converted_cached_tokens_reach_footer_share() {
        let prices = harness_core::PriceTable::default();

        let reported = settled_turn_stats(&turn_finished(4_600), "openai", "gpt-4o", &prices)
            .expect("TurnFinished yields stats");
        // 4600 / 10000 = 46%, hidden only above prompt_tokens.
        assert_eq!(reported.cached_share(), Some(0.46));
        let footer = crate::commands::chat::render::format_turn_footer(&reported, 200)
            .expect("footer present");
        assert!(footer.contains("46% cached"), "cached share: {footer}");

        let unreported = settled_turn_stats(&turn_finished(0), "openai", "gpt-4o", &prices)
            .expect("TurnFinished yields stats");
        assert_eq!(unreported.cached_share(), None);
        let footer = crate::commands::chat::render::format_turn_footer(&unreported, 200)
            .expect("footer present");
        assert!(!footer.contains("cached"), "no fake share: {footer}");
    }

    /// Pricing is a `TokenUsage`-level downstream of the same wire value:
    /// with a known cache-read rate, a positive `cached_tokens` is charged
    /// at that cheaper rate (subset of prompt), while `0` leaves the full
    /// prompt at the input rate. An unpriced model stays `None`.
    #[test]
    fn cached_tokens_drive_priced_cost_in_settle_conversion() {
        let mut prices_map = BTreeMap::new();
        let mut price = harness_core::ModelPrice::new(10.0, 20.0);
        price.cached_input_per_million = Some(2.0);
        prices_map.insert("openai/test-model".to_string(), price);
        let priced = harness_core::PriceTable::new(prices_map);

        // 10k prompt (4.6k cached @ $2/M, 5.4k fresh @ $10/M) + 500 out @ $20/M.
        let reported = settled_turn_stats(&turn_finished(4_600), "openai", "test-model", &priced)
            .expect("TurnFinished yields stats");
        let expected = (5_400.0 * 10.0 + 4_600.0 * 2.0 + 500.0 * 20.0) / 1_000_000.0;
        let cost = reported.cost_usd.expect("priced model yields a cost");
        assert!(
            (cost - expected).abs() < 1e-9,
            "cached pricing: {cost} != {expected}"
        );

        let unreported = settled_turn_stats(&turn_finished(0), "openai", "test-model", &priced)
            .expect("TurnFinished yields stats");
        let all_fresh = (10_000.0 * 10.0 + 500.0 * 20.0) / 1_000_000.0;
        let cost = unreported.cost_usd.expect("priced model yields a cost");
        assert!(
            (cost - all_fresh).abs() < 1e-9,
            "unreported charges full prompt: {cost} != {all_fresh}"
        );

        let unpriced =
            settled_turn_stats(&turn_finished(4_600), "openai", "no-such-model", &priced)
                .expect("TurnFinished yields stats");
        assert_eq!(unpriced.cost_usd, None);
    }

    /// Non-`TurnFinished` events settle to nothing — the conversion has no
    /// stats to attach, so no cached value leaks into the footer.
    #[test]
    fn non_turn_finished_events_yield_no_stats() {
        let prices = harness_core::PriceTable::default();
        let evt = AppEvent::TurnFailed {
            session_id: "test-session".into(),
            error: "boom".into(),
        };
        assert!(settled_turn_stats(&evt, "openai", "gpt-4o", &prices).is_none());
    }
}

/// Snapshot-rebuild merge: a mid-turn resync must keep steps this client
/// settled from live events (the daemon snapshot carries tool calls only)
/// while rebuilding every tool row from the snapshot itself.
#[cfg(test)]
mod snapshot_merge_tests {
    use super::super::super::web_bridge::RemoteToolCallSnapshot;
    use super::*;

    fn local_tool(name: &str, args: serde_json::Value, verdict: &str) -> TurnProcessItem {
        TurnProcessItem {
            tool_name: name.to_string(),
            call_formatted: format!("{name}(captured)"),
            result_formatted: verdict.to_string(),
            diff_lines: Vec::new(),
            output: String::new(),
            output_dropped: 0,
            arguments: Some(args),
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }
    }

    fn snap_tool(
        name: &str,
        args: serde_json::Value,
        finished: bool,
        is_error: Option<bool>,
    ) -> RemoteToolCallSnapshot {
        RemoteToolCallSnapshot {
            name: name.to_string(),
            arguments: args,
            output: String::new(),
            is_error,
            finished,
            elapsed_secs: None,
        }
    }

    /// Simulates one tool row rebuilt by the observer replay from the snapshot:
    /// the header carries its own verdict suffix and the output is its own.
    fn snapshot_row(name: &str, output: &str) -> TurnProcessItem {
        let mut row = local_tool(name, serde_json::Value::Null, "");
        row.call_formatted = format!("{name} (success)");
        row.result_formatted = format!("✔ {output}");
        row.output = output.to_string();
        row
    }

    /// A still-running snapshot tool rebuilds as a pending row (no verdict,
    /// no output) so the running card renders from the live snapshot tail.
    fn pending_snapshot_row(name: &str) -> TurnProcessItem {
        local_tool(name, serde_json::Value::Null, "")
    }

    fn kinds(items: &[TurnProcessItem]) -> Vec<String> {
        items
            .iter()
            .map(|it| {
                if it.is_thinking() {
                    format!("thought:{}", it.output)
                } else if it.is_assistant_text() {
                    format!("prose:{}", it.output)
                } else {
                    format!("tool:{}", it.tool_name)
                }
            })
            .collect()
    }

    /// Regression: `apply_remote_active_snapshot` used to clear the whole
    /// in-flight list and replay tool calls only, so every earlier Thought
    /// vanished on a mid-turn resync. Preserved steps must survive in order,
    /// interleaved with the snapshot-rebuilt tool rows.
    #[test]
    fn resync_interleaves_preserved_thoughts_with_snapshot_tool_rows() {
        let preserved = vec![
            TurnProcessItem::thinking_with_duration("first thought", Some(1.5)),
            local_tool("terminal", serde_json::json!({"command": "ls"}), "✔ ok"),
            TurnProcessItem::thinking_with_duration("second thought", Some(2.5)),
            local_tool("terminal", serde_json::json!({"command": "pwd"}), "✔ ok"),
            TurnProcessItem::thinking_with_duration("third thought", Some(3.5)),
        ];
        let snapshot = vec![
            snap_tool(
                "terminal",
                serde_json::json!({"command": "ls"}),
                true,
                Some(false),
            ),
            snap_tool(
                "terminal",
                serde_json::json!({"command": "pwd"}),
                true,
                Some(false),
            ),
        ];

        let buckets = preserved_step_buckets(&preserved, &snapshot);
        let rebuilt = interleave_snapshot_tool_rows(
            buckets,
            vec![
                snapshot_row("terminal", "ls-out"),
                snapshot_row("terminal", "pwd-out"),
            ],
        );

        assert_eq!(
            kinds(&rebuilt),
            vec![
                "thought:first thought",
                "tool:terminal",
                "thought:second thought",
                "tool:terminal",
                "thought:third thought",
            ]
        );
        assert_eq!(rebuilt[0].duration_secs, Some(1.5));
        assert_eq!(rebuilt[1].output, "ls-out");
        assert_eq!(rebuilt[3].output, "pwd-out");
    }

    /// Regression for the stacked-thoughts resync bug: local tool rows whose
    /// `ToolExecuted` was lost in the WS lag (no verdict suffix, empty
    /// result) and a still-pending last call must NOT be emitted — the
    /// snapshot-rebuilt rows are. Reusing those local rows left them "pending"
    /// to the next `ToolExecuted`, which stamped later outputs/durations onto
    /// earlier headers while their own rows vanished from the list.
    #[test]
    fn resync_rebuilds_tool_rows_from_snapshot_instead_of_lag_lost_local_rows() {
        let preserved = vec![
            TurnProcessItem::thinking_with_duration("a", Some(1.6)),
            local_tool("terminal", serde_json::json!({"command": "getent"}), ""),
            TurnProcessItem::thinking_with_duration("b", Some(3.6)),
            local_tool("terminal", serde_json::json!({"command": "ping"}), ""),
            TurnProcessItem::thinking_with_duration("c", Some(2.9)),
            local_tool("terminal", serde_json::json!({"command": "root"}), ""),
        ];
        let snapshot = vec![
            snap_tool(
                "terminal",
                serde_json::json!({"command": "getent"}),
                true,
                Some(false),
            ),
            snap_tool(
                "terminal",
                serde_json::json!({"command": "ping"}),
                true,
                Some(false),
            ),
            snap_tool(
                "terminal",
                serde_json::json!({"command": "root"}),
                false,
                None,
            ),
        ];

        let buckets = preserved_step_buckets(&preserved, &snapshot);
        let rebuilt = interleave_snapshot_tool_rows(
            buckets,
            vec![
                snapshot_row("terminal", "getent-out"),
                snapshot_row("terminal", "ping-out"),
                pending_snapshot_row("terminal"),
            ],
        );

        assert_eq!(
            kinds(&rebuilt),
            vec![
                "thought:a",
                "tool:terminal",
                "thought:b",
                "tool:terminal",
                "thought:c",
                "tool:terminal",
            ]
        );
        assert_eq!(rebuilt[1].output, "getent-out");
        assert!(rebuilt[1].call_formatted.contains("(success)"));
        assert_eq!(rebuilt[3].output, "ping-out");
        assert!(rebuilt[3].call_formatted.contains("(success)"));
        assert!(rebuilt[5].result_formatted.is_empty());
        assert!(rebuilt[5].output.is_empty());
    }

    /// A lag-lost `ToolExecuting` leaves no local row for the middle snapshot
    /// tool; the thoughts that followed it still attach to the next matched
    /// local call's snapshot tool instead of stacking at the end.
    #[test]
    fn resync_attaches_thoughts_after_missing_local_tool_to_next_snapshot_tool() {
        let preserved = vec![
            TurnProcessItem::thinking_with_duration("one", Some(1.0)),
            local_tool("terminal", serde_json::json!({"command": "ls"}), "✔ ok"),
            TurnProcessItem::thinking_with_duration("two", Some(2.0)),
            TurnProcessItem::thinking_with_duration("three", Some(3.0)),
            local_tool("terminal", serde_json::json!({"command": "pwd"}), "✔ ok"),
        ];
        let snapshot = vec![
            snap_tool(
                "terminal",
                serde_json::json!({"command": "ls"}),
                true,
                Some(false),
            ),
            snap_tool(
                "terminal",
                serde_json::json!({"command": "unseen-middle"}),
                false,
                None,
            ),
            snap_tool(
                "terminal",
                serde_json::json!({"command": "pwd"}),
                true,
                Some(false),
            ),
        ];

        let buckets = preserved_step_buckets(&preserved, &snapshot);
        assert_eq!(kinds(&buckets[0]), vec!["thought:one"]);
        // The middle snapshot tool has no local row, so the thoughts that
        // followed it belong before the next matched local call (`pwd`), after
        // the unseen middle tool ran.
        assert!(buckets[1].is_empty());
        assert_eq!(kinds(&buckets[2]), vec!["thought:two", "thought:three"]);
        assert!(buckets[3].is_empty());

        let rebuilt = interleave_snapshot_tool_rows(
            buckets,
            vec![
                snapshot_row("terminal", "ls-out"),
                pending_snapshot_row("terminal"),
                snapshot_row("terminal", "pwd-out"),
            ],
        );
        assert_eq!(
            kinds(&rebuilt),
            vec![
                "thought:one",
                "tool:terminal",
                "tool:terminal",
                "thought:two",
                "thought:three",
                "tool:terminal",
            ]
        );
        assert_eq!(rebuilt[1].output, "ls-out");
        assert_eq!(rebuilt[5].output, "pwd-out");
    }

    /// Thoughts settled after the last local tool stay after every snapshot
    /// tool row (trailing bucket).
    #[test]
    fn resync_keeps_trailing_thoughts_after_all_snapshot_tools() {
        let preserved = vec![
            TurnProcessItem::thinking_with_duration("lead", Some(1.0)),
            local_tool("terminal", serde_json::json!({"command": "ls"}), "✔ ok"),
            TurnProcessItem::thinking_with_duration("tail", Some(2.0)),
        ];
        let snapshot = vec![snap_tool(
            "terminal",
            serde_json::json!({"command": "ls"}),
            true,
            Some(false),
        )];

        let buckets = preserved_step_buckets(&preserved, &snapshot);
        let rebuilt =
            interleave_snapshot_tool_rows(buckets, vec![snapshot_row("terminal", "ls-out")]);
        assert_eq!(
            kinds(&rebuilt),
            vec!["thought:lead", "tool:terminal", "thought:tail"]
        );
        assert_eq!(rebuilt[1].output, "ls-out");
    }

    /// Repeated identical calls map to distinct snapshot tools in order.
    #[test]
    fn resync_matches_duplicate_calls_in_order() {
        let preserved = vec![
            TurnProcessItem::thinking_with_duration("one", Some(1.0)),
            local_tool("terminal", serde_json::json!({"command": "ls"}), "✔ ok"),
            TurnProcessItem::thinking_with_duration("two", Some(2.0)),
            local_tool("terminal", serde_json::json!({"command": "ls"}), "✔ ok"),
        ];
        let snapshot = vec![
            snap_tool(
                "terminal",
                serde_json::json!({"command": "ls"}),
                true,
                Some(false),
            ),
            snap_tool(
                "terminal",
                serde_json::json!({"command": "ls"}),
                true,
                Some(false),
            ),
            snap_tool(
                "terminal",
                serde_json::json!({"command": "unseen"}),
                false,
                None,
            ),
        ];

        let buckets = preserved_step_buckets(&preserved, &snapshot);
        let rebuilt = interleave_snapshot_tool_rows(
            buckets,
            vec![
                snapshot_row("terminal", "ls-out-1"),
                snapshot_row("terminal", "ls-out-2"),
                pending_snapshot_row("terminal"),
            ],
        );

        assert_eq!(
            kinds(&rebuilt),
            vec![
                "thought:one",
                "tool:terminal",
                "thought:two",
                "tool:terminal",
                "tool:terminal",
            ]
        );
        assert_eq!(rebuilt[1].output, "ls-out-1");
        assert_eq!(rebuilt[3].output, "ls-out-2");
    }

    /// Empty local state (fresh attach) keeps every snapshot tool row intact.
    #[test]
    fn resync_with_no_local_state_keeps_all_snapshot_tools() {
        let snapshot = vec![
            snap_tool(
                "terminal",
                serde_json::json!({"command": "ls"}),
                true,
                Some(false),
            ),
            snap_tool(
                "terminal",
                serde_json::json!({"command": "pwd"}),
                true,
                Some(false),
            ),
        ];
        let buckets = preserved_step_buckets(&[], &snapshot);
        assert!(buckets.iter().all(|bucket| bucket.is_empty()));
        let rebuilt = interleave_snapshot_tool_rows(
            buckets,
            vec![
                snapshot_row("terminal", "ls-out"),
                snapshot_row("terminal", "pwd-out"),
            ],
        );
        assert_eq!(kinds(&rebuilt), vec!["tool:terminal", "tool:terminal"]);
        assert_eq!(rebuilt[0].output, "ls-out");
        assert_eq!(rebuilt[1].output, "pwd-out");
    }

    #[test]
    fn output_may_change_background_jobs_matches_spawn_detach_and_process() {
        assert!(output_may_change_background_jobs(
            "terminal",
            r#"{"job_id":"job_1","status":"running","is_daemon":false}"#
        ));
        assert!(output_may_change_background_jobs(
            "shell",
            r#"{"job_id":"job_2","backgrounded":true,"status":"running"}"#
        ));
        assert!(output_may_change_background_jobs("process", "killed job_1"));
        assert!(!output_may_change_background_jobs(
            "terminal",
            "hello world"
        ));
        assert!(!output_may_change_background_jobs(
            "read_file",
            r#"{"job_id":"job_1"}"#
        ));
    }

    #[test]
    fn streaming_delta_classification_coalesces_tokens_and_flushes_lifecycle() {
        assert!(is_streaming_delta_event(&AppEvent::ContentDelta {
            session_id: "s1".into(),
            delta: "hi".into(),
        }));
        assert!(is_streaming_delta_event(&AppEvent::ReasoningDelta {
            session_id: "s1".into(),
            delta: "hmm".into(),
        }));
        assert!(is_streaming_delta_event(&AppEvent::ToolOutput {
            session_id: "s1".into(),
            name: "terminal".into(),
            chunk: "ok".into(),
        }));
        assert!(!is_streaming_delta_event(&AppEvent::TurnStarted {
            session_id: "s1".into(),
            query: "go".into(),
        }));
        assert!(!is_streaming_delta_event(&AppEvent::TurnFailed {
            session_id: "s1".into(),
            error: "cancelled".into(),
        }));
        assert!(!is_streaming_delta_event(&AppEvent::ToolExecuted {
            session_id: "s1".into(),
            name: "terminal".into(),
            is_error: false,
            output: "ok".into(),
            elapsed_secs: 0.1,
        }));
    }
}
