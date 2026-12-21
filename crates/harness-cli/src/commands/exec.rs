//! `luna exec`: one prompt, one turn, machine-readable output.
//!
//! The interactive chat is built for a person at a terminal — live regions, redraws, prompts. None
//! of that belongs in a CI job. `exec` runs the same agent with the same tool surface and prints
//! either the answer (plain) or a JSON event stream (`--json`), so a script can drive it:
//!
//! ```bash
//! luna exec "which module owns the approval gate?"                 # answer on stdout
//! luna exec --json "fix the failing test" | jq -c 'select(.type=="result")'
//! echo "summarise PROGRESS.md" | luna exec -                         # prompt from stdin
//! ```
//!
//! **Headless is fail-closed.** There is nobody to answer a prompt, so a mutating call that no
//! `allow` rule covers is denied rather than approved by default — `--yes` (or
//! `tools.approval=allow`) is the way to say otherwise. A tool that quietly approved everything
//! because stdin was not a terminal would make `exec` a way around the gate rather than through it.

use std::io::{Read, Write};
use std::sync::Arc;

use harness_core::approval::{AllowAll, ApprovalMode, Approver};
use harness_core::{
    approval, Agent, AgentConfig, AgentEvent, Config, DefaultToolRegistry, HarnessError,
    PermissionEngine, ReplayNotice, SessionBinding, SessionStore, ToolRegistry,
};
use harness_memory::{
    build_memory_engine, ForgetMemoryTool, MemorySearchTool, SaveMemoryTool, UpdateMemoryTool,
};
use harness_notes::{
    DeleteNoteTool, FileNotesEngine, ListNotesTool, ReadNoteTool, SaveNoteTool, SearchNotesTool,
    UpdateNoteTool,
};
use harness_providers::{CredentialManager, GenericProviderClient, ModelDiscovery};

use super::approval::approval_settings;
use super::chat::ChatAgent;
use super::sessions::{open_store, resolve_session, SessionSelection};

/// How `luna exec` was invoked.
pub struct ExecOptions {
    /// The prompt, or `None` to read it from stdin.
    pub prompt: Option<String>,
    /// Emit NDJSON events instead of a plain answer.
    pub json: bool,
    /// Which session to run in: resume one (`--session`), fork one, continue the latest, or start
    /// a fresh one. Mirrors `luna chat`.
    pub selection: SessionSelection,
    /// Approve every mutating call: the headless equivalent of `/yes` in the chat.
    pub yes: bool,
    /// Exit non-zero when any tool call failed, even if the turn itself completed.
    pub strict: bool,
}

/// One JSON line, written and flushed immediately so a consumer can read as it happens.
pub(crate) fn emit(line: &serde_json::Value) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

pub(crate) struct ExecTools {
    pub(crate) memory: Arc<harness_memory::MemoryEngineKind>,
    pub(crate) notes: Arc<FileNotesEngine>,
    pub(crate) registry: Arc<DefaultToolRegistry>,
    pub(crate) checkpoints: Arc<harness_core::CheckpointController>,
    /// The session's `delegate_task` tool, retained so the headless driver can wait for
    /// background children it spawned instead of abandoning them at process exit.
    pub(crate) delegate_tool: Arc<harness_core::tools::DelegateTaskTool>,
    /// The same scope the `todo_list` tool was registered with, so the agent
    /// injects the unfinished list into every turn (see `Agent::with_todo_scope`).
    pub(crate) todo_scope: harness_core::tools::TodoScope,
}

pub(crate) async fn resolve_exec_session(
    config: &Config,
    selection: SessionSelection,
) -> Result<
    (
        Arc<harness_core::SqliteSessionStore>,
        String,
        String,
        String,
    ),
    HarnessError,
> {
    let store = Arc::new(open_store(config)?);
    let session_id = resolve_session(store.as_ref(), selection).await?;

    // The session carries its model, so `--session` resumes on the model it was using.
    let record = store.get(&session_id).await?;
    let (provider_id, model_id) = match record.model.clone() {
        Some((provider, model)) => (provider, model),
        None => (config.model.provider.clone(), config.model.default.clone()),
    };
    if provider_id.is_empty() {
        return Err(HarnessError::ConfigurationError(
            "No LLM provider configured. Run 'luna auth' or pass '--provider <name>'.".to_string(),
        ));
    }
    store
        .set_model(&session_id, &provider_id, &model_id)
        .await?;

    Ok((store, session_id, provider_id, model_id))
}

/// The tool surface matches the interactive chat: a headless run that could do less than the chat
/// could would be a different agent wearing the same name.
pub(crate) async fn build_exec_tools(
    config: &Config,
    session_id: &str,
    provider: &Arc<GenericProviderClient>,
    store: &Arc<harness_core::SqliteSessionStore>,
) -> Result<ExecTools, HarnessError> {
    let memory = build_memory_engine(config)?;
    let notes = Arc::new(FileNotesEngine::new(
        config.paths.notes_dir.clone(),
        Some(config.paths.notes_db.clone()),
    )?);

    let background_mode = config.memory.mode.is_background();
    let registry = Arc::new(DefaultToolRegistry::new());
    register_exec_write_tools(&registry, &memory, &notes, background_mode).await?;
    register_exec_read_tools(&registry, &memory, &notes).await?;
    register_exec_skills(&registry, config).await?;
    crate::commands::desktop::tools::register(registry.as_ref()).await?;
    let (checkpoints, delegate_tool, todo_scope) = register_exec_core_tools(
        &registry, config, session_id, provider, &memory, &notes, store,
    )
    .await?;

    Ok(ExecTools {
        memory,
        notes,
        registry,
        checkpoints,
        delegate_tool,
        todo_scope,
    })
}

async fn register_exec_write_tools(
    registry: &Arc<DefaultToolRegistry>,
    memory: &Arc<harness_memory::MemoryEngineKind>,
    notes: &Arc<FileNotesEngine>,
    background_mode: bool,
) -> Result<(), HarnessError> {
    if background_mode {
        return Ok(());
    }
    registry
        .register(Arc::new(SaveMemoryTool::new(memory.clone())))
        .await?;
    registry
        .register(Arc::new(UpdateMemoryTool::new(memory.clone())))
        .await?;
    registry
        .register(Arc::new(ForgetMemoryTool::new(memory.clone())))
        .await?;
    registry
        .register(Arc::new(SaveNoteTool::new(notes.clone())))
        .await?;
    registry
        .register(Arc::new(UpdateNoteTool::new(notes.clone())))
        .await?;
    registry
        .register(Arc::new(DeleteNoteTool::new(notes.clone())))
        .await?;
    Ok(())
}

async fn register_exec_read_tools(
    registry: &Arc<DefaultToolRegistry>,
    memory: &Arc<harness_memory::MemoryEngineKind>,
    notes: &Arc<FileNotesEngine>,
) -> Result<(), HarnessError> {
    registry
        .register(Arc::new(SearchNotesTool::new(notes.clone())))
        .await?;
    registry
        .register(Arc::new(ListNotesTool::new(notes.clone())))
        .await?;
    registry
        .register(Arc::new(ReadNoteTool::new(notes.clone())))
        .await?;
    registry
        .register(Arc::new(
            MemorySearchTool::new(memory.clone()).with_notes(notes.clone()),
        ))
        .await?;
    Ok(())
}

async fn register_exec_skills(
    registry: &Arc<DefaultToolRegistry>,
    config: &Config,
) -> Result<(), HarnessError> {
    let mut all_skills = Vec::new();
    let _ = std::fs::create_dir_all(&config.paths.skills_dir);
    if let Ok(skills) = harness_plugins::SkillLoader::load_skills_from_dir(&config.paths.skills_dir)
    {
        all_skills.extend(skills);
    }
    let workspace_skills = config.paths.workspace_root.join(".harness/skills");
    if workspace_skills.exists() {
        if let Ok(skills) = harness_plugins::SkillLoader::load_skills_from_dir(&workspace_skills) {
            all_skills.extend(skills);
        }
    }
    // The skills the harness ships with, including the desktop skill.
    all_skills.extend(crate::commands::desktop::builtin_skills());
    if !all_skills.is_empty() {
        let skills_arc = Arc::new(all_skills);
        registry
            .register(Arc::new(harness_plugins::SkillViewTool::new(
                skills_arc.clone(),
            )))
            .await?;
        registry
            .register(Arc::new(harness_plugins::SkillsListTool::new(skills_arc)))
            .await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn register_exec_core_tools(
    registry: &Arc<DefaultToolRegistry>,
    config: &Config,
    session_id: &str,
    provider: &Arc<GenericProviderClient>,
    memory: &Arc<harness_memory::MemoryEngineKind>,
    notes: &Arc<FileNotesEngine>,
    store: &Arc<harness_core::SqliteSessionStore>,
) -> Result<
    (
        Arc<harness_core::CheckpointController>,
        Arc<harness_core::tools::DelegateTaskTool>,
        harness_core::tools::TodoScope,
    ),
    HarnessError,
> {
    // `delegate_task` used to be missing here entirely, so a headless run could not spawn
    // subagents at all. It registers like chat's does; the driver (`run_exec`) owns waiting
    // for its background children and reporting their results before exit.
    let delegate_tool = Arc::new(harness_core::tools::DelegateTaskTool::new(
        provider.clone(),
        memory.clone(),
        notes.clone(),
        Some(store.clone()),
        config.clone(),
    ));
    registry.register(delegate_tool.clone()).await?;
    let reg_dyn: Arc<dyn ToolRegistry> = registry.clone();
    let bg_queue = Arc::new(
        harness_core::tasks::BackgroundTaskQueue::new(config.paths.jobs_dir.clone())
            .with_network_policy(config.tools.network),
    );
    // The todo list belongs to the session this run belongs to.
    let todo_scope =
        harness_core::tools::TodoScope::new(config.paths.todos_dir.clone(), session_id);
    harness_core::tools::register_core_tools_shared_queue(
        &reg_dyn,
        config,
        harness_core::tools::ReadCache::new(),
        None,
        None,
        bg_queue,
        todo_scope.clone(),
    )
    .await?;
    harness_core::tools::register_profile_tools(&reg_dyn, config, true).await?;

    // Same undo net as the chat: a headless edit is still an edit.
    let checkpoints = Arc::new(harness_core::CheckpointController::new(
        config.paths.checkpoints_dir.clone(),
        config.paths.workspace_root.clone(),
        &config.checkpoints,
    ));
    registry
        .register_middleware(Arc::new(harness_core::CheckpointMiddleware::new(
            checkpoints.clone(),
        )))
        .await;
    Ok((checkpoints, delegate_tool, todo_scope))
}

pub(crate) fn install_exec_observer(agent: &mut ChatAgent, json: bool) {
    if json {
        let observer: harness_core::AgentObserver = Arc::new(|event| {
            let line = match event {
                AgentEvent::ReasoningDelta(text) => {
                    serde_json::json!({"type": "reasoning", "text": text})
                }
                AgentEvent::ToolExecuting { name, arguments } => {
                    serde_json::json!({"type": "tool_call", "name": name, "arguments": arguments})
                }
                AgentEvent::ToolExecuted {
                    name,
                    output,
                    is_error,
                    elapsed_secs,
                } => serde_json::json!({
                    "type": "tool_result",
                    "name": name,
                    "ok": !is_error,
                    "output": output,
                    "elapsed_secs": elapsed_secs,
                }),
                AgentEvent::Steered { text } => {
                    serde_json::json!({"type": "steered", "text": text})
                }
                AgentEvent::ContextTokensUpdated { tokens_used, .. } => {
                    serde_json::json!({"type": "context_tokens", "tokens_used": tokens_used})
                }
                // Compaction is reported by the turn's own output in headless mode, where there is
                // no animation to drive.
                _ => return,
            };
            emit(&line);
        });
        agent.set_observer(observer);
    } else {
        // Plain mode: the trace goes to stderr, so `$(luna exec …)` captures only the answer.
        let observer: harness_core::AgentObserver = Arc::new(|event| match event {
            AgentEvent::ToolExecuting { name, .. } => eprintln!("→ {name}"),
            AgentEvent::ToolExecuted {
                name,
                is_error,
                output,
                elapsed_secs: _,
            } => {
                let mark = if is_error { "✖" } else { "✔" };
                let first_line = output.lines().next().unwrap_or("").trim();
                let short: String = first_line.chars().take(120).collect();
                eprintln!("{mark} {name} {short}");
            }
            _ => {}
        });
        agent.set_observer(observer);
    }
}

/// One headless turn plus its usage record. Session hooks are the caller's job: a run may
/// take several turns (the initial prompt plus delegate follow-ups), and `session_start` /
/// `session_end` must fire once around all of them, not around each.
async fn run_exec_turn(
    agent: &mut ChatAgent,
    prompt: &str,
    usage: &Arc<super::usage::UsageRecorder>,
    provider_id: &str,
    model_id: &str,
    session_id: &str,
) -> Result<harness_core::TurnOutcome, HarnessError> {
    let outcome = agent
        .run_turn(
            &crate::commands::prompt_images::inline_image_paths(prompt),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;

    if let Ok(outcome) = &outcome {
        usage
            .record(
                provider_id,
                model_id,
                Some(session_id),
                outcome,
                harness_core::usage::SOURCE_EXEC,
            )
            .await;
    }

    outcome
}

/// Bound on delegate follow-up rounds in one headless run.
///
/// Each round reports one batch of finished children. The cap exists so a model that keeps
/// spawning children from its own report-backs cannot keep a scripted run alive forever;
/// children themselves still finish (or idle out) regardless, and anything left running at
/// the cap is named in the warning the drain emits.
const MAX_DELEGATE_DRAIN_ROUNDS: usize = 8;

/// Route finished subagents to the headless driver on a channel (the chat loop's `job_rx`
/// pattern): registering a completion notifier makes the driver own delivery, per the core
/// contract — the result is stored in the transcript and reported by a follow-up turn
/// instead of being stranded in a steer queue no headless turn drains.
pub(crate) fn install_headless_delegate_notifier(
    delegate_tool: &Arc<harness_core::tools::DelegateTaskTool>,
    json: bool,
) -> tokio::sync::mpsc::UnboundedReceiver<harness_core::tools::delegate::SubagentTaskRecord> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    delegate_tool.set_notifier(Arc::new(move |record| {
        let status = match &record.status {
            harness_core::tools::delegate::SubagentStatus::Completed { .. } => "completed",
            harness_core::tools::delegate::SubagentStatus::Failed { .. } => "failed",
            harness_core::tools::delegate::SubagentStatus::Running => "running",
            harness_core::tools::delegate::SubagentStatus::Paused { .. } => "paused",
        };
        if json {
            emit(&serde_json::json!({
                "type": "subagent_finished",
                "id": record.id,
                "goal": record.goal,
                "status": status,
                "session": record.parent_session,
            }));
        } else {
            eprintln!("✔ subagent {} {}: {}", record.id, status, record.goal);
        }
        let _ = tx.send(record.clone());
    }));
    rx
}

/// Store every finished child already queued on `rx`, returning this session's records.
///
/// Anything for another session is stored in that session too (its next turn replays it);
/// only this session's records drive a follow-up turn, so ownership is part of the filter.
pub(crate) async fn collect_delegate_completions(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<
        harness_core::tools::delegate::SubagentTaskRecord,
    >,
    store: &Arc<harness_core::SqliteSessionStore>,
    session_id: &str,
) -> Vec<harness_core::tools::delegate::SubagentTaskRecord> {
    let mut own = Vec::new();
    while let Ok(record) = rx.try_recv() {
        let owner = record.parent_session.as_deref().unwrap_or(session_id);
        let message = harness_core::Message::system(
            super::chat::render::format_subagent_system_message(&record),
        );
        match store.append(owner, &message, false).await {
            Ok(_) => {
                if owner == session_id {
                    own.push(record);
                }
            }
            Err(error) => {
                tracing::warn!("failed to store subagent completion: {}", error);
            }
        }
    }
    own
}

fn report_exec_outcome(
    outcome: Result<harness_core::TurnOutcome, HarnessError>,
    json: bool,
    strict: bool,
    session_id: &str,
) -> Result<(), HarnessError> {
    match outcome {
        Ok(outcome) => report_exec_success(&outcome, json, strict, session_id),
        Err(error) => {
            if json {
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

fn report_exec_success(
    outcome: &harness_core::TurnOutcome,
    json: bool,
    strict: bool,
    session_id: &str,
) -> Result<(), HarnessError> {
    let failed_tools = outcome
        .tool_calls
        .iter()
        .filter(|call| call.is_error)
        .count();
    let denied = outcome.tool_calls.iter().filter(|call| call.denied).count();

    if json {
        // The turn completed; `ok` says so. Which tools errored is in `tool_calls`, where
        // the caller can see that a failing command or a sandbox refusal was the task's
        // point rather than a broken run — a turn that ends normally is not a failed run.
        emit(&serde_json::json!({
            "type": "result",
            "ok": true,
            "answer": outcome.reply,
            "reasoning": outcome.reasoning,
            "session": session_id,
            "tool_calls": outcome.tool_calls.iter().map(|call| serde_json::json!({
                "name": call.name,
                "ok": !call.is_error,
                "denied": call.denied,
                "output": call.output,
            })).collect::<Vec<_>>(),
            "replayed": outcome.replayed.as_ref().map(|replay: &ReplayNotice| replay.replayed),
            "usage": outcome.usage.as_ref().map(|usage| serde_json::json!({
                "prompt_tokens": usage.prompt_tokens,
                "completion_tokens": usage.completion_tokens,
                "total_tokens": usage.total_tokens,
            })),
            "duration_ms": outcome.duration_ms,
        }));
    } else {
        println!("{}", outcome.reply);
    }

    // A denial always fails the run, `--strict` or not: the caller asked for work that
    // policy refused, and a green exit status would claim it happened.
    if denied > 0 {
        return Err(HarnessError::ApprovalRejected(format!(
            "luna exec: {denied} tool call(s) were denied — see the tool results above"
        )));
    }
    if strict && failed_tools > 0 {
        return Err(HarnessError::StrictFailure(format!(
            "luna exec --strict: {failed_tools} tool call(s) failed"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_headless_agent(
    config: &Config,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    store: &Arc<harness_core::SqliteSessionStore>,
    session_id: &str,
    provider_id: &str,
    model_id: &str,
    yes: bool,
) -> Result<(ChatAgent, Arc<harness_core::tools::DelegateTaskTool>), HarnessError> {
    let ip_store = super::usage::UsageRecorder::from_config(config).ip_segment_store();
    let provider = Arc::new(
        GenericProviderClient::new(
            provider_id.to_string(),
            model_id.to_string(),
            cred_manager.clone(),
            discovery.clone(),
            config.providers.get(provider_id),
        )?
        .with_ip_segment_store(ip_store),
    );

    let ExecTools {
        memory,
        notes,
        registry,
        checkpoints,
        delegate_tool,
        todo_scope,
    } = build_exec_tools(config, session_id, &provider, store).await?;

    let permissions = PermissionEngine::validate(config.tools.permissions.clone())?;
    let approver = headless_approver(config, yes);
    crate::commands::chat::commands::apply_subagent_fallbacks(
        &delegate_tool,
        config,
        cred_manager,
        discovery,
        session_id,
    );
    // Children ask the same fail-closed headless gate as the parent turn; without this they
    // would fall back to it implicitly, but stating it keeps one approver per run.
    delegate_tool.set_worker_approver(approver.clone());

    let mut agent_cfg = AgentConfig {
        require_hitl_for_mutation: config.agent.require_hitl_for_mutation,
        ..AgentConfig::default()
    };
    agent_cfg.system_prompt_prefix = config.agent.system_prompt_prefix.clone();
    agent_cfg.profile_persona = config.agent.profile_persona.clone();
    agent_cfg.profile_behavior = config.agent.profile_behavior.clone();
    agent_cfg.workspace_root = Some(config.paths.workspace_root.clone());
    agent_cfg.memory_mode = config.memory.mode;
    agent_cfg.memory_cards_per_turn = config.memory.cards_per_turn;
    agent_cfg.memory_enabled = config.memory_effective_enabled();
    agent_cfg.notes_enabled = config.notes_effective_enabled();
    agent_cfg.skills_enabled = config.skills_effective_enabled();
    agent_cfg.mcp_enabled = config.mcp_effective_enabled();
    // Follow the model's real window rather than the config's fixed bar; a headless run must fold
    // before the provider rejects the request, not after.
    agent_cfg.context_window =
        Some(super::context_window::context_window_for(config, provider_id, model_id) as usize);

    // Hooks are part of the agent, not part of the REPL: `luna exec` and `luna goal` are the paths
    // CI and scripts take, and a guardrail that only arms in an interactive session is a guardrail
    // that is off exactly where nobody is watching. Same fail-closed loader as `chat`.
    let hooks = Arc::new(harness_core::HookRunner::load(
        &config.paths.workspace_root,
        &config.hooks,
    )?);

    Ok((
        Agent::new(provider, memory, notes, registry, agent_cfg)
            .with_todo_scope(todo_scope)
            .with_permissions(permissions)
            .with_hooks(hooks)
            .with_checkpoints(checkpoints)
            .with_approval(approver, approval_settings(config))
            .with_session(SessionBinding {
                store: store.clone(),
                session_id: session_id.to_string(),
                resume_max_messages: config.session.resume_max_messages,
            }),
        delegate_tool,
    ))
}

pub async fn run_exec(
    config: Config,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    options: ExecOptions,
) -> Result<(), HarnessError> {
    let prompt = read_prompt(options.prompt.clone())?;
    if prompt.trim().is_empty() {
        return Err(HarnessError::ConfigurationError(
            "luna exec: empty prompt".to_string(),
        ));
    }

    let (store, session_id, provider_id, model_id) =
        resolve_exec_session(&config, options.selection).await?;

    let (mut agent, delegate_tool) = build_headless_agent(
        &config,
        &cred_manager,
        &discovery,
        &store,
        &session_id,
        &provider_id,
        &model_id,
        options.yes,
    )
    .await?;
    let usage = Arc::new(super::usage::UsageRecorder::from_config(&config));

    if options.json {
        emit(&serde_json::json!({
            "type": "start",
            "session": session_id,
            "provider": provider_id,
            "model": model_id,
            "prompt": prompt,
        }));
    }

    install_exec_observer(&mut agent, options.json);
    let mut delegate_rx = install_headless_delegate_notifier(&delegate_tool, options.json);

    // `session_start` before the first turn and `session_end` after the last, mirroring the
    // REPL: delegate follow-up turns below are part of this one session, not new sessions.
    agent
        .emit_hook_event(harness_core::HookEvent::SessionStart, None)
        .await?;
    let mut outcome = run_exec_turn(
        &mut agent,
        &prompt,
        &usage,
        &provider_id,
        &model_id,
        &session_id,
    )
    .await;

    // A turn that ended while its background children are still running has not finished
    // the work it promised to report back. Wait for each batch, store its result, and run
    // the turn that reacts to it — the headless twin of the chat loop's idle wake. The
    // reported outcome is the last turn's, so the answer a script reads includes the
    // children's results. Only a successful turn drains: a failed one reports as-is.
    let mut drain_rounds = 0usize;
    while outcome.is_ok() {
        let mut batch = collect_delegate_completions(&mut delegate_rx, &store, &session_id).await;
        if batch.is_empty() {
            if !delegate_tool.has_running_tasks() {
                break;
            }
            // Children are still running and none has finished yet: wait for the next one.
            // A closed channel means the notifier is gone, so nothing more can arrive.
            match delegate_rx.recv().await {
                Some(record) => {
                    let owner = record.parent_session.as_deref().unwrap_or(&session_id);
                    let message = harness_core::Message::system(
                        super::chat::render::format_subagent_system_message(&record),
                    );
                    if store.append(owner, &message, false).await.is_ok() && owner == session_id {
                        batch.push(record);
                    }
                }
                None => break,
            }
            if batch.is_empty() {
                continue;
            }
        }
        if drain_rounds >= MAX_DELEGATE_DRAIN_ROUNDS {
            eprintln!(
                "luna exec: {} subagent(s) still running after {} report-back rounds; \
                 exiting without their results",
                delegate_tool
                    .list_tasks()
                    .await
                    .iter()
                    .filter(|t| matches!(
                        t.status,
                        harness_core::tools::delegate::SubagentStatus::Running
                    ))
                    .count(),
                drain_rounds
            );
            break;
        }
        drain_rounds += 1;
        outcome = run_exec_turn(
            &mut agent,
            &super::chat::render::background_subagent_resume_prompt(),
            &usage,
            &provider_id,
            &model_id,
            &session_id,
        )
        .await;
    }

    // `session_end` fires even when a turn failed: a hook that tears down a container or
    // flushes a log must not be skipped because the model errored.
    if let Err(error) = agent
        .emit_hook_event(harness_core::HookEvent::SessionEnd, None)
        .await
    {
        tracing::warn!("session_end hook refused: {}", error);
    }

    report_exec_outcome(outcome, options.json, options.strict, &session_id)
}

/// Headless approval is fail-closed unless the caller said `--yes` or the config says `allow`.
///
/// Deliberately *not* `build_approver`, which treats an unattended `Ask` as "approve everything":
/// correct for a chat someone launched, wrong as the default for a job nobody is watching.
fn headless_approver(config: &Config, yes: bool) -> Arc<dyn Approver> {
    if yes || config.tools.approval == ApprovalMode::Allow {
        Arc::new(AllowAll)
    } else {
        eprintln!(
            "luna exec: mutations are denied unless a tools.permissions rule allows them — pass --yes to approve all"
        );
        Arc::new(approval::DenyAll)
    }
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
