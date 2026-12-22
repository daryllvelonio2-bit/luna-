//! `luna exec`: one prompt, one turn, machine-readable output.
//!
//! Every turn executes on the `luna web` daemon through the mandatory web
//! bridge (see `headless_bridge`). There is no local agent route.
//!
//! **Headless is fail-closed.** `--yes` (or `tools.approval=allow`) sets the
//! daemon session to Yolo; otherwise the session is Deny and any approval
//! request reaching the driver is denied.

use std::io::{Read, Write};
use std::sync::Arc;

use harness_core::{ApprovalMode, HarnessError};

use super::headless_bridge::{connect_headless, run_headless_turn};
use super::sessions::SessionSelection;

/// How `luna exec` was invoked.
pub struct ExecOptions {
    pub prompt: Option<String>,
    pub json: bool,
    pub selection: SessionSelection,
    pub yes: bool,
    pub strict: bool,
}

/// One JSON line, written and flushed immediately so a consumer can read as it happens.
pub(crate) fn emit(line: &serde_json::Value) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

pub(crate) fn read_prompt(prompt: Option<String>) -> Result<String, HarnessError> {
    match prompt.as_deref() {
        Some("-") | None => {
            let mut buffer = String::new();
            std::io::stdin()
                .read_to_string(&mut buffer)
                .map_err(|error| {
                    HarnessError::Io(format!("cannot read the prompt from stdin: {error}"))
                })?;
            Ok(buffer)
        }
        Some(text) => Ok(text.to_string()),
    }
}

const MAX_DELEGATE_DRAIN_ROUNDS: usize = 8;

pub async fn run_exec(
    config: harness_core::Config,
    _cred_manager: Arc<harness_providers::CredentialManager>,
    _discovery: Arc<harness_providers::ModelDiscovery>,
    options: ExecOptions,
) -> Result<(), HarnessError> {
    let prompt = read_prompt(options.prompt.clone())?;
    if prompt.trim().is_empty() {
        // Mirror old contract: stdin "-"/empty prompt errors, None with empty stdin too.
        // (Old code read stdin for both "-" and None.)
        return Err(HarnessError::ConfigurationError(
            "luna exec: empty prompt".to_string(),
        ));
    }
    let yes = options.yes || config.tools.approval == ApprovalMode::Allow;
    if !yes {
        eprintln!(
            "luna exec: mutations are denied unless a tools.permissions rule allows them — pass --yes to approve all"
        );
    }

    let mut session = connect_headless(&config, options.selection).await?;
    let session_id = session.session_id.clone();

    if options.json {
        emit(&serde_json::json!({
            "type": "start",
            "session": session_id,
            "provider": session.provider_id,
            "model": session.model_id,
            "prompt": prompt,
        }));
    }

    let cancel = tokio_util::sync::CancellationToken::new();
    let signal_cancel = cancel.clone();
    let signal_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal_cancel.cancel();
        }
    });

    let first = run_headless_turn(&mut session, &prompt, options.json, yes, &cancel).await;
    let mut outcome = first;

    // Delegate drain: daemon-side children report via subagent events; follow-up
    // turns use the resume prompt, mirroring the old local drain loop.
    let mut drain_rounds = 0usize;
    while outcome.is_ok() {
        // Poll briefly for pending subagent completions already queued on the bridge stream.
        // The daemon stores results in the session; a follow-up turn replays them.
        // We only drain when a completion was observed during the turn (tracked in session).
        if !session.take_pending_subagent_followup() {
            break;
        }
        if drain_rounds >= MAX_DELEGATE_DRAIN_ROUNDS {
            eprintln!(
                "luna exec: subagents still running after {} report-back rounds; \
                 exiting without their results",
                drain_rounds
            );
            break;
        }
        drain_rounds += 1;
        outcome = run_headless_turn(
            &mut session,
            &super::chat::render::background_subagent_resume_prompt(),
            options.json,
            yes,
            &cancel,
        )
        .await;
    }

    signal_task.abort();

    match outcome {
        Ok(turn) => {
            let failed_tools = turn.tool_calls.iter().filter(|c| c.1).count();
            let denied = turn.denied;
            if options.json {
                emit(&serde_json::json!({
                    "type": "result",
                    "ok": true,
                    "answer": turn.reply,
                    "reasoning": serde_json::Value::Null,
                    "session": session_id,
                    "tool_calls": turn.tool_calls.iter().map(|call| serde_json::json!({
                        "name": call.0,
                        "ok": !call.1,
                        "denied": call.1 && super::headless_bridge::is_denial_output(&call.2),
                        "output": call.2,
                    })).collect::<Vec<_>>(),
                    "replayed": serde_json::Value::Null,
                    "usage": serde_json::json!({
                        "prompt_tokens": turn.prompt_tokens,
                        "completion_tokens": turn.completion_tokens,
                        "total_tokens": turn.prompt_tokens + turn.completion_tokens,
                    }),
                    "duration_ms": turn.duration_ms,
                }));
            } else {
                println!("{}", turn.reply);
            }
            if denied > 0 {
                return Err(HarnessError::ApprovalRejected(format!(
                    "luna exec: {denied} tool call(s) were denied — see the tool results above"
                )));
            }
            if options.strict && failed_tools > 0 {
                return Err(HarnessError::StrictFailure(format!(
                    "luna exec --strict: {failed_tools} tool call(s) failed"
                )));
            }
            Ok(())
        }
        Err(error) => {
            if options.json {
                emit(&serde_json::json!({
                    "type": "result",
                    "ok": false,
                    "error": error.to_string(),
                    "session": session_id,
                }));
            }
            Err(error)
        }
    }
}
