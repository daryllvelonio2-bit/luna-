//! `luna goal`: run an autonomous multi-turn loop headlessly until the goal finishes or stops.
//!
//! Every iteration is a daemon turn through the mandatory web bridge
//! (see `headless_bridge`); the loop/verdict logic stays here so the
//! NDJSON contract (`goal_start`/`iteration_start`/`iteration_end`/
//! `goal_result`) is preserved exactly. Usage is recorded by the daemon.

use std::sync::Arc;

use harness_core::{GoalOutcome, GoalRunState, GoalVerdict, HarnessError};

use super::exec::{emit, read_prompt};
use super::headless_bridge::{connect_headless, run_headless_turn};
use super::sessions::SessionSelection;

pub struct GoalOptions {
    pub objective: Option<String>,
    pub max_iterations: Option<usize>,
    pub json: bool,
    pub selection: SessionSelection,
    pub yes: bool,
    pub strict: bool,
}

struct GoalRunStats {
    outcome: GoalOutcome,
    last_reply: String,
    failed_tools: usize,
    denied_tools: usize,
}

pub async fn run_goal(
    config: harness_core::Config,
    _cred_manager: Arc<harness_providers::CredentialManager>,
    _discovery: Arc<harness_providers::ModelDiscovery>,
    options: GoalOptions,
) -> Result<(), HarnessError> {
    let objective = read_prompt(options.objective.clone())?;
    let max_iterations = options.max_iterations.unwrap_or(config.goal.max_iterations);
    let mut state = GoalRunState::new(objective, max_iterations)?;

    let yes = options.yes || config.tools.approval == harness_core::ApprovalMode::Allow;
    let mut session = connect_headless(&config, options.selection).await?;
    let session_id = session.session_id.clone();

    let cancel = tokio_util::sync::CancellationToken::new();
    let signal_cancel = cancel.clone();
    let signal_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal_cancel.cancel();
        }
    });

    if options.json {
        emit(&serde_json::json!({
            "type": "goal_start",
            "session": session_id,
            "provider": session.provider_id,
            "model": session.model_id,
            "objective": state.objective,
            "max_iterations": state.max_iterations,
        }));
    } else {
        eprintln!(
            "goal: {} (max {} iterations)",
            state.objective, state.max_iterations
        );
    }

    let mut last_reply = String::new();
    let mut failed_tools = 0usize;
    let mut denied_tools = 0usize;

    let loop_outcome: Result<GoalOutcome, HarnessError> = loop {
        if cancel.is_cancelled() {
            break Ok(GoalOutcome::Stopped {
                iterations: state.iteration.saturating_sub(1),
            });
        }
        let prompt = match state.prompt_for_current_iteration() {
            Ok(p) => p,
            Err(e) => break Err(e),
        };
        if options.json {
            emit(&serde_json::json!({
                "type": "iteration_start",
                "iteration": state.iteration,
                "max_iterations": state.max_iterations,
                "session": session_id,
            }));
        } else {
            eprintln!(
                "\u{21bb} iteration {}/{}",
                state.iteration, state.max_iterations
            );
        }

        match run_headless_turn(&mut session, &prompt, options.json, yes, &cancel).await {
            Ok(turn) => {
                failed_tools += turn.tool_calls.iter().filter(|c| c.1).count();
                denied_tools += turn.denied;
                last_reply = turn.reply.clone();
                let verdict = GoalRunState::evaluate_reply(&turn.reply);
                if options.json {
                    let verdict_label = match &verdict {
                        GoalVerdict::Continue => "continue",
                        GoalVerdict::Complete(_) => "complete",
                        GoalVerdict::Blocked(_) => "blocked",
                    };
                    emit(&serde_json::json!({
                        "type": "iteration_end",
                        "iteration": state.iteration,
                        "verdict": verdict_label,
                        "reply": turn.reply,
                        "duration_ms": turn.duration_ms,
                    }));
                }
                match verdict {
                    GoalVerdict::Complete(summary) => {
                        if !summary.is_empty() {
                            last_reply = summary.clone();
                        }
                        break Ok(GoalOutcome::Completed {
                            iterations: state.iteration,
                            summary,
                        });
                    }
                    GoalVerdict::Blocked(reason) => {
                        break Ok(GoalOutcome::Blocked {
                            iterations: state.iteration,
                            reason,
                        });
                    }
                    GoalVerdict::Continue => {
                        if !state.advance() {
                            break Ok(GoalOutcome::MaxIterationsReached {
                                iterations: state.iteration,
                            });
                        }
                    }
                }
            }
            Err(HarnessError::Cancelled) => {
                break Ok(GoalOutcome::Stopped {
                    iterations: state.iteration,
                });
            }
            Err(e) => break Err(e),
        }
    };

    signal_task.abort();

    match loop_outcome {
        Ok(outcome) => {
            let stats = GoalRunStats {
                outcome,
                last_reply,
                failed_tools,
                denied_tools,
            };
            report_goal_outcome(&stats, options.json, options.strict, &session_id)
        }
        Err(error) => {
            if options.json {
                emit(&serde_json::json!({
                    "type": "goal_result",
                    "ok": false,
                    "status": "error",
                    "error": error.to_string(),
                    "session": session_id,
                }));
            }
            Err(error)
        }
    }
}

fn report_goal_outcome(
    stats: &GoalRunStats,
    json: bool,
    strict: bool,
    session_id: &str,
) -> Result<(), HarnessError> {
    let (ok, status, iterations, detail) = match &stats.outcome {
        GoalOutcome::Completed {
            iterations,
            summary,
        } => (true, "completed", *iterations, Some(summary.clone())),
        GoalOutcome::Blocked { iterations, reason } => {
            (false, "blocked", *iterations, Some(reason.clone()))
        }
        GoalOutcome::MaxIterationsReached { iterations } => {
            (false, "max_iterations", *iterations, None)
        }
        GoalOutcome::Stopped { iterations } => (false, "stopped", *iterations, None),
    };

    if json {
        emit(&serde_json::json!({
            "type": "goal_result",
            "ok": ok,
            "status": status,
            "iterations": iterations,
            "answer": stats.last_reply,
            "detail": detail,
            "session": session_id,
            "failed_tools": stats.failed_tools,
            "denied_tools": stats.denied_tools,
        }));
    } else {
        if !stats.last_reply.trim().is_empty() {
            println!("{}", stats.last_reply);
        }
        match &stats.outcome {
            GoalOutcome::Completed { iterations, .. } => {
                eprintln!("\u{2714} goal completed in {iterations} iteration(s)");
            }
            GoalOutcome::Blocked { iterations, reason } => {
                eprintln!("\u{2716} goal blocked at iteration {iterations}: {reason}");
            }
            GoalOutcome::MaxIterationsReached { iterations } => {
                eprintln!("\u{23f8} goal stopped after reaching max iterations ({iterations})");
            }
            GoalOutcome::Stopped { iterations } => {
                eprintln!("\u{2716} goal stopped at iteration {iterations}");
            }
        }
    }

    if stats.denied_tools > 0 {
        return Err(HarnessError::ApprovalRejected(format!(
            "luna goal: {} tool call(s) were denied",
            stats.denied_tools
        )));
    }
    if strict && stats.failed_tools > 0 {
        return Err(HarnessError::StrictFailure(format!(
            "luna goal --strict: {} tool call(s) failed",
            stats.failed_tools
        )));
    }
    if strict && !ok {
        return Err(HarnessError::StrictFailure(format!(
            "luna goal --strict: goal ended with status '{status}'"
        )));
    }
    Ok(())
}
