//! Child-run assembly/logging helpers for `delegate_task` (split from delegate.rs
//! for the 2,000-line file rule). Pure leaders over the parent module's types.

use super::*;
use serde_json::json;
/// Write the child's opening lines to its job log.
pub(super) fn log_subagent_start(
    logger: &SubagentLogger,
    child_session_id: &str,
    task: &SubagentTaskSpec,
) {
    let now_str = Utc::now().format("%Y-%m-%d %H:%M:%S UTC");
    logger.append_line(&format!(
        "=== Subagent Started: {child_session_id} [{now_str}] ==="
    ));
    logger.append_line(&format!("Goal: {}", task.goal));
    if let Some(ctx) = &task.context {
        logger.append_line(&format!("Context: {ctx}"));
    }
    logger.append_line("──────────────────────────────────────────────────");
}

/// The observer that mirrors a child's activity into its log and the parent's task record.
pub(super) fn subagent_observer(
    observer_tracker: SubagentActivityTracker,
    log_obs: SubagentLogger,
) -> crate::agent::AgentObserver {
    Arc::new(move |event| match event {
        AgentEvent::ReasoningDelta(delta) => {
            log_obs.append(&delta);
            observer_tracker.touch();
        }
        AgentEvent::ToolExecuting { name, arguments } => {
            let args_str = serde_json::to_string(&arguments).unwrap_or_default();
            log_obs.append_line(&format!("\n▶ Tool Call: {name} {args_str}"));
            observer_tracker.record(SubagentActivity::ToolStarted {
                command: subagent_tool_command(&name, &arguments),
                name,
            });
        }
        AgentEvent::ToolOutput { name, chunk } => {
            // The parent's delegate row is one line: forward the chunk and let it pick the newest
            // line. The child's full log keeps every byte.
            observer_tracker.record(SubagentActivity::ToolOutput { name, chunk });
        }
        AgentEvent::ToolExecuted {
            name,
            output,
            is_error,
            elapsed_secs: _,
        } => {
            let status = if is_error { "FAILED" } else { "SUCCESS" };
            log_obs.append_line(&format!("✔ Tool Result [{name}] ({status}):\n{output}\n"));
            observer_tracker.record(SubagentActivity::ToolFinished {
                name,
                is_error,
                output,
            });
        }
        AgentEvent::Steered { text } => {
            if let Some(ref c) = observer_tracker.controls {
                let mut snap = c.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                snap.activity_label = Some(format!(
                    "steered: {}",
                    text.chars().take(80).collect::<String>()
                ));
                snap.last_activity_at = Some(Utc::now());
                snap.pending_messages = c.steer_queue.lock().map(|q| q.len()).unwrap_or(0);
            }
            observer_tracker.touch();
        }
        AgentEvent::Interrupted { text, .. } => {
            if let Some(ref c) = observer_tracker.controls {
                let mut snap = c.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                snap.activity_label = Some(format!(
                    "interrupted: {}",
                    text.chars().take(80).collect::<String>()
                ));
                snap.last_activity_at = Some(Utc::now());
                snap.pending_messages = c.steer_queue.lock().map(|q| q.len()).unwrap_or(0);
            }
            observer_tracker.touch();
        }
        _ => {
            observer_tracker.touch();
        }
    })
}

/// Assemble the child agent from its provider, engines, tool registry, and the session's policy.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_child_agent(
    provider: Arc<DynProvider>,
    memory: Arc<DynMemory>,
    notes: Arc<DynNotes>,
    child_registry: Arc<DefaultToolRegistry>,
    child_cfg: crate::agent::AgentConfig,
    permissions: Vec<crate::permission::PermissionRule>,
    approver: Arc<dyn Approver>,
    observer: crate::agent::AgentObserver,
) -> Agent<DynProvider, DynMemory, DynNotes, DefaultToolRegistry> {
    Agent::new(provider, memory, notes, child_registry, child_cfg)
        .with_permissions(
            crate::permission::PermissionEngine::validate(permissions).unwrap_or_default(),
        )
        .with_approval(approver, ApprovalSettings::default())
        .with_observer(observer)
}

/// The prompt a child is sent: its explicit prompt, else its goal with any context attached.
pub(super) fn subagent_prompt(task: &SubagentTaskSpec) -> String {
    match &task.prompt {
        Some(prompt) => prompt.clone(),
        None => match &task.context {
            Some(ctx) => format!("GOAL: {}\n\nCONTEXT:\n{}", task.goal, ctx),
            None => format!("GOAL: {}", task.goal),
        },
    }
}

/// Write one finished child run to `usage.db` as a `delegate` row.
///
/// Best-effort, like every other accounting path: a child that ran is not failed by a ledger that
/// would not open, and a provider that reported no usage writes nothing rather than a zero. An
/// empty `provider_id` or `model` means the slot has no identity to bill to (the session-provider
/// fallback), so the run is not recorded under a name nobody could count later.
pub(super) async fn record_subagent_usage(
    config: &Config,
    provider_id: &str,
    model: &str,
    child_session_id: &str,
    outcome: &TurnOutcome,
) {
    if provider_id.is_empty() || model.is_empty() {
        return;
    }
    // One shared ledger per usage-db path for the process: opening per child paid a
    // connection + schema batch + migration probes on every subagent finish, against the
    // same WAL file the parent session already has open.
    static LEDGERS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Arc<UsageLedger>>>,
    > = std::sync::OnceLock::new();
    let cache = LEDGERS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let ledger = {
        let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&config.paths.usage_db) {
            Some(ledger) => ledger.clone(),
            None => match UsageLedger::open(Some(config.paths.usage_db.clone())) {
                Ok(opened) => {
                    let ledger = Arc::new(opened);
                    map.insert(config.paths.usage_db.clone(), ledger.clone());
                    ledger
                }
                Err(_) => {
                    warn!("could not open the usage ledger for a subagent run");
                    return;
                }
            },
        }
    };
    if let Err(error) = ledger
        .record_turn(
            provider_id,
            model,
            Some(child_session_id),
            outcome,
            SOURCE_DELEGATE,
            &config.usage.price_table(),
        )
        .await
    {
        warn!("could not record subagent usage: {error}");
    }
}

/// Write the child's closing lines to its job log.
pub(super) fn log_subagent_outcome(logger: &SubagentLogger, outcome: &Result<String, String>) {
    let now_str = Utc::now().format("%Y-%m-%d %H:%M:%S UTC");
    match outcome {
        Ok(reply) => {
            logger.append_line(&format!("\n=== Subagent Completed [{now_str}] ==="));
            logger.append_line(&format!("Reply:\n{reply}"));
        }
        Err(e) => {
            logger.append_line(&format!("\n=== Subagent Failed [{now_str}] ==="));
            logger.append_line(&format!("Error: {e}"));
        }
    }
}

/// The orchestrator's hand-off tool: the planner hands a finished plan to the executor model.
///
/// The tool writes nothing. The turn loop reads the plan from this call's arguments and ends the
/// planner's turn so the same session continues on the executor model, which is where the editing
/// happens (see `agent::TurnHandoff`).
pub struct ImplementTool;

impl ImplementTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ImplementTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for ImplementTool {
    fn name(&self) -> &str {
        "implement"
    }

    fn description(&self) -> &str {
        "Hand a finished plan to the executor model, which applies it in this same session: it \
         edits files, runs the project's checks and reports back. One call is one implementation \
         pass, and your turn ends with it — the executor continues the conversation."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "plan": {
                    "type": "string",
                    "description": "The finished plan to apply, with the files and symbols to \
                                    change and the constraints that bind the change."
                }
            },
            "required": ["plan"]
        })
    }

    fn is_mutating(&self) -> bool {
        // The hand-off itself writes nothing: the gate belongs on the executor's own `patch` /
        // `write_file` calls, which ask the same human in the same session.
        false
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let plan = arguments
            .get("plan")
            .and_then(|p| p.as_str())
            .unwrap_or_default();
        if plan.trim().is_empty() {
            return Ok(ToolResult::error(
                call_id,
                "missing or empty 'plan': write the files and symbols to change, what each \
                 change must do, and the constraints that bind it",
            ));
        }
        // The turn loop reads the plan from these arguments and continues the session on the
        // executor model; producing the plan is the whole of this tool's work. The receipt
        // stays role-free: it lands in the transcript the next model reads, and that model
        // is never told it is an executor.
        Ok(ToolResult::success(
            call_id,
            "implement: plan recorded, continuing in this session",
        ))
    }
}
