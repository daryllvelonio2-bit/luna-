//! Shared headless driver for `luna exec` / `luna goal`: every turn runs on
//! the `luna web` daemon through [`WebBridge`] (the only user-turn route).
//!
//! Preserves the old local contracts exactly:
//! - plain mode: answer on stdout, tool trace on stderr;
//! - `--json`: NDJSON events (`tool_call`/`tool_result`/`reasoning`/
//!   `context_tokens`/`steered`/`subagent_finished`/`result`) on stdout;
//! - approvals: `--yes` (or config `allow`) answers `run` for every daemon
//!   `ApprovalRequested`; otherwise every request is denied (fail-closed);
//! - usage is recorded by the daemon only (no local double-recording).

use std::sync::Arc;

use harness_app::events::AppEvent;
use harness_core::{ApprovalDecision, Config, HarnessError, SessionStore};
use tokio::sync::{mpsc, Notify};

use super::chat::tui::web_bridge::WebBridge;
use super::exec::emit;
use super::sessions::{find_by_name, open_store, SessionSelection};

/// A connected daemon bridge plus the session resolved through it.
pub(crate) struct HeadlessSession {
    pub bridge: WebBridge,
    pub session_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub events: mpsc::UnboundedReceiver<AppEvent>,
    pending_followup: bool,
}

impl HeadlessSession {
    pub(crate) fn take_pending_subagent_followup(&mut self) -> bool {
        let v = self.pending_followup;
        self.pending_followup = false;
        v
    }
}

/// Resolve/create/fork/resume a session through the daemon and connect the
/// bridge. Session-id/name resolution reads the shared store (the daemon
/// opens the same DB); creation and forking go through daemon APIs so the
/// daemon owns session lifecycle. `--provider`/`--model` (already folded
/// into `config` by `main`) are applied to the session via the daemon.
pub(crate) async fn connect_headless(
    config: &Config,
    selection: SessionSelection,
) -> Result<HeadlessSession, HarnessError> {
    let (event_tx, events) = mpsc::unbounded_channel::<AppEvent>();
    let notifier = Arc::new(Notify::new());
    // Provisional id for the bridge's active-session slot; corrected below.
    let bridge = WebBridge::connect_or_start(config, "", event_tx, notifier)
        .await
        .ok_or_else(|| {
            HarnessError::ConfigurationError(
                "luna web daemon could not be started or reached; exec/goal require it \
                 (run `luna web` and check ~/.luna/web.log, or remove the stale \
                 daemon with `luna web --stop`)"
                    .to_string(),
            )
        })?;

    let store = Arc::new(open_store(config)?);
    let session_id = match selection {
        SessionSelection::Resume(value) => {
            if store.get(&value).await.is_ok() {
                value
            } else if let Some(id) = find_by_name(&store, &value).await? {
                id
            } else {
                // Daemon creates the row (mirrors local ensure_session).
                bridge.create_session().await.map_err(|e| {
                    HarnessError::ConfigurationError(format!(
                        "luna exec: cannot create session '{value}': {e}"
                    ))
                })?
            }
        }
        SessionSelection::Fork(source) => {
            let id = if store.get(&source).await.is_ok() {
                source.clone()
            } else if let Some(resolved) = find_by_name(&store, &source).await? {
                resolved
            } else {
                return Err(HarnessError::SessionError(format!(
                    "source session '{source}' not found"
                )));
            };
            let forked = bridge.fork_session(&id).await.map_err(|e| {
                HarnessError::ConfigurationError(format!("luna exec: fork failed: {e}"))
            })?;
            forked
                .get("session_id")
                .or_else(|| forked.get("id"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| {
                    HarnessError::ConfigurationError(
                        "luna exec: fork response missing id".to_string(),
                    )
                })?
        }
        SessionSelection::Continue => match store.most_recent().await? {
            Some(id) => id,
            None => bridge.create_session().await.map_err(|e| {
                HarnessError::ConfigurationError(format!("luna exec: cannot create session: {e}"))
            })?,
        },
        SessionSelection::New => bridge.create_session().await.map_err(|e| {
            HarnessError::ConfigurationError(format!("luna exec: cannot create session: {e}"))
        })?,
    };

    // Model: the session row's stored choice wins unless main folded an
    // explicit --provider/--model into config (same rule as local exec).
    let record = store.get(&session_id).await?;
    let (provider_id, model_id) = match record.model.clone() {
        Some((provider, model)) if !provider.is_empty() => (provider, model),
        _ => (config.model.provider.clone(), config.model.default.clone()),
    };
    if provider_id.is_empty() {
        return Err(HarnessError::ConfigurationError(
            "No LLM provider configured. Run 'luna auth' or pass '--provider <name>'.".to_string(),
        ));
    }
    bridge
        .set_session_model(&session_id, &provider_id, &model_id)
        .await
        .map_err(|e| HarnessError::ConfigurationError(format!("luna exec: set model: {e}")))?;
    bridge.set_session(&session_id);

    Ok(HeadlessSession {
        bridge,
        session_id,
        provider_id,
        model_id,
        events,
        pending_followup: false,
    })
}

/// One completed headless turn, assembled from daemon events.
pub(crate) struct HeadlessTurn {
    pub reply: String,
    pub duration_ms: u64,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// `(name, is_error, output)` per finished tool call, in call order.
    pub tool_calls: Vec<(String, bool, String)>,
    /// Denied count derived from transcript outcomes (daemon `is_error`
    /// covers denials; the transcript content distinguishes them).
    pub denied: usize,
}

pub(crate) fn is_denial_output(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("denied by") || lower.contains("approval denied") || lower.contains("refused")
}

/// Run one turn on the daemon and collect its events until `TurnFinished`/
/// `TurnFailed`. Emits NDJSON/stderr traces exactly like the local observer.
/// `yes` answers every approval with `run`; otherwise every approval is
/// denied (fail-closed headless gate). Ctrl-C interrupts the daemon turn.
pub(crate) async fn run_headless_turn(
    session: &mut HeadlessSession,
    prompt: &str,
    json: bool,
    yes: bool,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<HeadlessTurn, HarnessError> {
    let sid = session.session_id.clone();
    // Approval policy on the daemon session: --yes/config-allow opens the
    // gate (Yolo); otherwise Deny keeps mutations fail-closed without
    // prompting (matches local headless_approver semantics).
    let level = if yes {
        harness_core::ApprovalLevel::Yolo
    } else {
        harness_core::ApprovalLevel::Deny
    };
    let _ = session.bridge.set_session_approvals(&sid, level).await;

    let inlined = crate::commands::prompt_images::inline_image_paths(prompt);
    session
        .bridge
        .send_message(&sid, inlined, Vec::new(), "build")
        .await
        .map_err(|e| HarnessError::ConfigurationError(format!("luna exec: send failed: {e}")))?;

    let mut tool_calls: Vec<(String, bool, String)> = Vec::new();
    let mut interrupted = false;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = session.bridge.interrupt_turn(&sid).await;
                interrupted = true;
                // Drain until the daemon reports the turn ended.
            }
            maybe = session.events.recv() => {
                let Some(event) = maybe else {
                    return Err(HarnessError::ConfigurationError(
                        "luna web daemon event stream closed".to_string(),
                    ));
                };
                match event {
                    AppEvent::TurnFinished { session_id, reply, duration_ms, prompt_tokens, completion_tokens, .. } if session_id == sid => {
                        // Fill denied flags from the transcript (is_error alone cannot tell a denial from a failure).
                        let outcomes = session.bridge.fetch_last_turn_tool_outcomes(&sid).await;
                        let denied = outcomes.iter().filter(|(_, err, out)| *err && is_denial_output(out)).count();
                        if tool_calls.is_empty() && !outcomes.is_empty() {
                            tool_calls = outcomes;
                        }
                        return Ok(HeadlessTurn {
                            reply,
                            duration_ms,
                            prompt_tokens,
                            completion_tokens,
                            tool_calls,
                            denied,
                        });
                    }
                    AppEvent::TurnFailed { session_id, error } if session_id == sid => {
                        if interrupted || error.to_ascii_lowercase().contains("cancel") {
                            return Err(HarnessError::Cancelled);
                        }
                        return Err(HarnessError::ConfigurationError(format!(
                            "luna exec: turn failed: {error}"
                        )));
                    }
                    AppEvent::ReasoningDelta { session_id, delta } if session_id == sid && json => {
                        emit(&serde_json::json!({"type": "reasoning", "text": delta}));
                    }
                    AppEvent::ToolExecuting { session_id, name, arguments } if session_id == sid => {
                        if json {
                            emit(&serde_json::json!({"type": "tool_call", "name": name, "arguments": arguments}));
                        } else {
                            eprintln!("→ {name}");
                        }
                    }
                    AppEvent::ToolExecuted { session_id, name, is_error, output, .. } if session_id == sid => {
                        tool_calls.push((name.clone(), is_error, output.clone()));
                        if json {
                            emit(&serde_json::json!({
                                "type": "tool_result",
                                "name": name,
                                "ok": !is_error,
                                "output": output,
                                "elapsed_secs": 0.0,
                            }));
                        } else {
                            let mark = if is_error { "✖" } else { "✔" };
                            let first_line = output.lines().next().unwrap_or("").trim();
                            let short: String = first_line.chars().take(120).collect();
                            eprintln!("{mark} {name} {short}");
                        }
                    }
                    AppEvent::ContextTokensUpdated { session_id, tokens_used, .. } if session_id == sid && json => {
                        emit(&serde_json::json!({"type": "context_tokens", "tokens_used": tokens_used}));
                    }
                    AppEvent::SubagentFinished { session_id, id, success, summary } if session_id == sid => {
                        session.pending_followup = true;
                        if json {
                            emit(&serde_json::json!({
                                "type": "subagent_finished",
                                "id": id,
                                "goal": summary,
                                "status": if success { "completed" } else { "failed" },
                                "session": sid,
                            }));
                        } else {
                            eprintln!("✔ subagent {} {}: {}", id, if success { "completed" } else { "failed" }, summary);
                        }
                    }
                    AppEvent::ApprovalRequested { session_id, request_id, .. } if session_id == sid => {
                        // Headless gate: --yes answered Yolo above (daemon should not
                        // request), so any request reaching here is denied fail-closed.
                        let _ = session.bridge.resolve_approval(&sid, &request_id, ApprovalDecision::Deny).await;
                    }
                    _ => {}
                }
            }
        }
    }
}
