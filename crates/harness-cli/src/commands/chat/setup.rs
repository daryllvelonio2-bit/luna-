//! Startup wiring for a chat session.
//!
//! One session is opened, its model and compact model resolved, the tool registry filled, and the
//! agent assembled with the chat screen's observer. The result is the [`ChatRuntime`] both loops
//! run against.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use dialoguer::console::Term;

use harness_core::tools::TodoScope;
use harness_core::{
    Agent, ApprovalRequest, ApprovalSettings, Config, DefaultToolRegistry, HarnessError,
    SessionStore, SqliteSessionStore,
};
use harness_memory::build_memory_engine;
use harness_notes::FileNotesEngine;
use harness_providers::{CredentialManager, GenericProviderClient, ModelDiscovery};
use tokio::sync::{mpsc, oneshot};

use super::commands::FeatureToggles;
use super::render::TurnProcessItem;
use super::tui::web_bridge::WebBridge;
use super::turn;
use super::ui::ChatUi;
use super::ChatAgent;
use crate::commands::context_window::context_window;
use crate::commands::sessions::{open_store, resolve_session, SessionSelection};
use crate::commands::usage::UsageRecorder;

/// Everything the two chat loops need from the startup phase.
///
/// The channels are the input side of the screen: approvals, sudo passwords, clarifications and
/// background job completions. The handles are shared with the agent, so the loop and the turn
/// see the same rows, messages and flags.
pub(super) struct ChatRuntime {
    pub(super) config: Config,
    pub(super) cred_manager: Arc<CredentialManager>,
    pub(super) discovery: Arc<ModelDiscovery>,
    pub(super) store: Arc<SqliteSessionStore>,
    pub(super) usage: Arc<UsageRecorder>,
    pub(super) session_id: String,
    pub(super) todo_scope: TodoScope,
    pub(super) current_provider: String,
    pub(super) current_model: String,
    pub(super) compact_provider: Option<String>,
    pub(super) compact_model: Option<String>,
    pub(super) feature_toggles: FeatureToggles,
    pub(super) skills_arc: Option<Arc<Vec<harness_plugins::Skill>>>,
    pub(super) skills_readout: Option<String>,
    pub(super) bg_queue: Arc<harness_core::tasks::BackgroundTaskQueue>,
    pub(super) delegate_tool: Arc<harness_core::tools::DelegateTaskTool>,
    /// Session-scoped shell command bans (shared with the local stub registry).
    pub(super) command_bans: Arc<harness_core::CommandBans>,
    pub(super) is_attended: bool,
    pub(super) ui: Arc<ChatUi>,
    pub(super) approval_rx: mpsc::UnboundedReceiver<(
        Option<String>,
        ApprovalRequest,
        oneshot::Sender<harness_core::ApprovalDecision>,
    )>,
    pub(super) approval_activity: Arc<tokio::sync::Notify>,
    pub(super) sudo_rx:
        mpsc::UnboundedReceiver<(Option<String>, String, oneshot::Sender<Option<String>>)>,
    pub(super) clarify_rx: mpsc::UnboundedReceiver<(
        Option<String>,
        crate::commands::clarify::ClarifyRequest,
        oneshot::Sender<crate::commands::clarify::ClarifyResponse>,
    )>,
    pub(super) job_rx: mpsc::UnboundedReceiver<harness_core::tasks::JobCompletion>,
    /// Finished delegated children, handed to the loop the way `job_rx` hands it shell jobs:
    /// the loop stores each result in its parent session and wakes an idle parent.
    pub(super) delegate_rx:
        mpsc::UnboundedReceiver<harness_core::tools::delegate::SubagentTaskRecord>,
    pub(super) allow_all_session: Arc<AtomicBool>,
    pub(super) plan_mode: Arc<AtomicBool>,
    /// True exactly while the working mode is `WorkingMode::Work`.
    pub(super) work_mode: Arc<AtomicBool>,
    /// The `/approvals` axis: session policy, mirrored into `allow_all_session`.
    pub(super) approval_policy: harness_core::ApprovalPolicyCell,
    /// Approval outcome counters shared with the approver (Work loop input).
    pub(super) approval_stats: harness_core::ApprovalStats,
    pub(super) agent: Arc<tokio::sync::Mutex<ChatAgent>>,
    pub(super) steer_handle: Arc<Mutex<std::collections::VecDeque<String>>>,
    pub(super) interrupt_handle: Arc<harness_core::InterruptHandle>,
    pub(super) in_flight_tools: Arc<Mutex<Vec<TurnProcessItem>>>,
    pub(super) interruptions: Arc<Mutex<Vec<turn::InterruptNotice>>>,
    pub(super) compacting: Arc<AtomicBool>,
    pub(super) display_settings: Arc<std::sync::RwLock<harness_core::DisplaySettings>>,
    /// The shared `auto` decider cell for this session. The loops consult it for the
    /// send-time gate and rebuild it after `/instructions` or approval-model edits, so a
    /// mid-session pick takes effect without a restart.
    pub(super) decider_cell: Arc<std::sync::Mutex<Option<Arc<harness_app::AutoDecider>>>>,
    /// The mandatory `luna web` daemon bridge. `setup::web_only` creates it,
    /// so TUI, classic REPL and piped chat all execute turns remotely.
    pub(super) web_bridge: Option<WebBridge>,
    pub(super) remote_event_rx:
        Option<tokio::sync::mpsc::UnboundedReceiver<harness_app::events::AppEvent>>,
}

/// The session row, model choice and todo scope resolved before anything is built.
struct SessionSetup {
    session_id: String,
    todo_scope: TodoScope,
    current_provider: String,
    current_model: String,
    compact_provider: Option<String>,
    compact_model: Option<String>,
    record_pinned_skills: Vec<String>,
}

/// Resolve the session row, its model choice, and the compact-model overrides.
async fn prepare_session(
    config: &mut Config,
    store: &Arc<SqliteSessionStore>,
    discovery: &Arc<ModelDiscovery>,
    selection: SessionSelection,
    explicit_model: bool,
) -> Result<SessionSetup, HarnessError> {
    // Every turn is appended to this session; a resumed one replays its recent transcript.
    // Resolved before the provider client so the session's stored model choice can take effect.
    let session_id = resolve_session(store.as_ref(), selection).await?;
    // The todo list belongs to the session, not to the workspace: a new session starts
    // with an empty list and never sees another session's tasks. The scope is a shared
    // handle, so the tools follow the session when it forks or starts over.
    let todo_scope =
        harness_core::tools::TodoScope::new(config.paths.todos_dir.clone(), &session_id);

    let mut current_provider = config.model.provider.clone();
    let mut current_model = config.model.default.clone();

    // A session carries its own model choice: `/model` stamps it on the session row, so a
    // resumed session returns to the model that conversation was switched to even when the
    // config default has moved on. An explicit CLI `--provider`/`--model` outranks the stored
    // choice for the run but does not overwrite it.
    let record = store.get(&session_id).await?;
    if !explicit_model {
        if let Some((provider, model)) = record.model.clone() {
            current_provider = provider;
            current_model = model;
        }
    }

    // An empty provider is a valid state: the session opens, `/model` sets one, and the first turn
    // says how. Refusing here is what made a first run unable to reach the TUI at all.

    // Fold against the model's own window, not a fixed bar: a 300k threshold on a 256k model only
    // folds after the provider has already refused the request. Keeping the number on the shared
    // config also hands the same ceiling to delegated subagents, which clone this config.
    config.agent.context_window =
        Some(context_window(config, discovery, &current_provider, &current_model) as usize);

    // Stamp the model this session starts on (a fresh session, or a row written before model
    // persistence existed) so the choice stays durable even after the config default changes.
    if record.model.is_none() {
        store
            .set_model(&session_id, &current_provider, &current_model)
            .await?;
    }

    let compact_provider: Option<String> = record
        .compact_model
        .as_ref()
        .map(|(p, _)| p.clone())
        .or_else(|| {
            config
                .agent
                .compaction_provider
                .clone()
                .filter(|p| !p.is_empty())
        });
    let compact_model: Option<String> = record
        .compact_model
        .as_ref()
        .map(|(_, m)| m.clone())
        .or_else(|| {
            config
                .agent
                .compaction_model
                .clone()
                .filter(|m| !m.is_empty())
        });

    // Prune any abandoned empty sessions from previous runs, sparing the current session.
    let _ = store.prune_empty_sessions(Some(&session_id)).await;

    Ok(SessionSetup {
        session_id,
        todo_scope,
        current_provider,
        current_model,
        compact_provider,
        compact_model,
        record_pinned_skills: record.pinned_skills,
    })
}

/// Build the `auto` decision model for a session: the explicit approval pair from config plus
/// the active priority instructions. Either half missing means no decider (legacy `auto`
/// behaviour) — the send-time gate is what prompts the user to configure it.
pub(super) fn build_auto_decider(
    config: &Config,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    session_id: &str,
) -> Option<Arc<harness_app::AutoDecider>> {
    let (provider, model) = config.tools.explicit_approval_model()?;
    let instructions = harness_core::active_instruction_bodies(config);
    if !config.tools.auto_decider_configured(instructions.len()) {
        return None;
    }
    let client = harness_providers::GenericProviderClient::new(
        provider.clone(),
        model.clone(),
        cred_manager.clone(),
        discovery.clone(),
        config.providers.get(&provider),
    )
    .ok()?
    .with_session_id(session_id);
    Some(Arc::new(harness_app::AutoDecider::new(
        Arc::new(client),
        model,
        config.tools.approval_reasoning_effort,
        instructions,
    )))
}

/// Whether the terminal can draw an interactive chat (console says so, or we are in kitty).
fn detect_attended_terminal() -> bool {
    let in_kitty = std::env::var("KITTY_WINDOW_ID").is_ok();
    Term::stdout().features().is_attended() || in_kitty
}

/// Web-only chat runtime: resolve the session row/model only. No provider
/// client, tool registry, memory/notes engines, MCP, plugins, or local agent
/// are built — every turn goes to the `luna web` daemon (see `web_bridge`).
///
/// Transitional handles: fields whose call sites have not been rewritten to
/// the bridge yet (`agent`, `bg_queue`, `delegate_tool`, the local approval/
/// sudo/clarify/job/delegate channels) are inert empty stubs so the listed
/// modules still compile. They carry no work: sending on those channels goes
/// nowhere, and the agent is fail-closed (`DenyAll`, empty registry). Each
/// stub is deleted when its last consumer moves to the bridge.
pub(super) async fn web_only(
    mut config: Config,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    selection: SessionSelection,
    explicit_model: bool,
) -> Result<ChatRuntime, HarnessError> {
    let store = Arc::new(open_store(&config)?);
    let usage = Arc::new(crate::commands::usage::UsageRecorder::from_config(&config));
    let session =
        prepare_session(&mut config, &store, &discovery, selection, explicit_model).await?;
    crate::startup_trace::mark("web_only_session_done");

    let is_attended = detect_attended_terminal();
    let ui = Arc::new(ChatUi::new(is_attended));
    ui.set_display_block_limit(config.display.block_limit);
    let display_settings = Arc::new(std::sync::RwLock::new(config.display.clone()));

    // Restore persisted per-session mode & approval policy (same pattern as
    // `reasoning_effort`): reopen resumes the exact mode and ask/auto/yolo
    // level the user last picked instead of resetting to defaults.
    let session_record = store.get(&session.session_id).await.ok();
    let initial_mode = session_record
        .as_ref()
        .map(|r| r.working_mode)
        .unwrap_or_default();
    let initial_policy = session_record
        .as_ref()
        .map(|r| r.approval_policy)
        .unwrap_or(harness_core::SessionApprovalPolicy::Inherited);
    let allow_all_session = Arc::new(AtomicBool::new(
        config.tools.approval == harness_core::ApprovalMode::Allow
            || initial_policy.is_allow_all(config.tools.approval),
    ));
    let plan_mode = Arc::new(AtomicBool::new(
        initial_mode == harness_core::WorkingMode::Plan,
    ));
    let work_mode = Arc::new(AtomicBool::new(
        initial_mode == harness_core::WorkingMode::Work,
    ));
    let approval_policy = harness_core::new_approval_policy_cell(initial_policy);
    let decider_cell: Arc<std::sync::Mutex<Option<Arc<harness_app::AutoDecider>>>> =
        Arc::new(std::sync::Mutex::new(if is_attended {
            build_auto_decider(&config, &cred_manager, &discovery, &session.session_id)
        } else {
            None
        }));

    // Inert agent placeholder (transitional — deleted with its last consumer).
    // Fail-closed approver and empty registry: a stray local `run_turn` denies
    // mutating calls instead of executing anything locally.
    let stub_provider = Arc::new(
        GenericProviderClient::new(
            session.current_provider.clone(),
            session.current_model.clone(),
            cred_manager.clone(),
            discovery.clone(),
            config.providers.get(&session.current_provider),
        )
        .unwrap_or_else(|_| {
            // An empty/invalid provider is a valid first-run state; fall back to
            // a client bound to the config default so construction never fails.
            GenericProviderClient::new(
                config.model.provider.clone(),
                config.model.default.clone(),
                cred_manager.clone(),
                discovery.clone(),
                None,
            )
            .expect("config default provider client must construct")
        }),
    );
    let stub_memory = build_memory_engine(&config)?;
    let stub_notes = Arc::new(FileNotesEngine::new(
        config.paths.notes_dir.clone(),
        Some(config.paths.notes_db.clone()),
    )?);
    let stub_registry = Arc::new(DefaultToolRegistry::new());
    let command_bans = stub_registry.command_bans();
    let mut stub_agent = Agent::new(
        stub_provider,
        stub_memory,
        stub_notes,
        stub_registry,
        config.agent.clone(),
    )
    .with_approval(Arc::new(harness_core::DenyAll), ApprovalSettings::default());
    // Default startup footer/stub agent to the user's sticky thinking
    // preference so restarts and new sessions keep the last chosen level.
    stub_agent.set_reasoning_effort(config.model.reasoning_effort);
    let steer_handle = stub_agent.steer_handle();
    let interrupt_handle = stub_agent.interrupt_handle();

    // Inert delegate/bg handles (transitional).
    let bg_queue = Arc::new(
        harness_core::tasks::BackgroundTaskQueue::new(config.paths.jobs_dir.clone())
            .with_command_bans(command_bans.clone()),
    );
    command_bans.register_queue(&bg_queue);
    let delegate_tool = Arc::new(harness_core::tools::DelegateTaskTool::new(
        Arc::new(
            GenericProviderClient::new(
                session.current_provider.clone(),
                session.current_model.clone(),
                cred_manager.clone(),
                discovery.clone(),
                config.providers.get(&session.current_provider),
            )
            .unwrap_or_else(|_| {
                GenericProviderClient::new(
                    config.model.provider.clone(),
                    config.model.default.clone(),
                    cred_manager.clone(),
                    discovery.clone(),
                    None,
                )
                .expect("config default provider client must construct")
            }),
        ),
        stub_agent.memory().clone(),
        stub_agent.notes().clone(),
        Some(store.clone()),
        config.clone(),
    ));

    let (_approval_tx, approval_rx) = mpsc::unbounded_channel::<(
        Option<String>,
        ApprovalRequest,
        oneshot::Sender<harness_core::ApprovalDecision>,
    )>();
    let (_sudo_tx, sudo_rx) =
        mpsc::unbounded_channel::<(Option<String>, String, oneshot::Sender<Option<String>>)>();
    let (_clarify_tx, clarify_rx) = mpsc::unbounded_channel::<(
        Option<String>,
        crate::commands::clarify::ClarifyRequest,
        oneshot::Sender<crate::commands::clarify::ClarifyResponse>,
    )>();
    let (_job_tx, job_rx) = mpsc::unbounded_channel::<harness_core::tasks::JobCompletion>();
    let (_delegate_tx, delegate_rx) = mpsc::unbounded_channel();

    // Session-pinned skills readout is informational only in web-only mode.
    let skills_readout = if session.record_pinned_skills.is_empty() {
        None
    } else {
        Some(format!(
            "Pinned skills for this session: {}",
            session.record_pinned_skills.join(", ")
        ))
    };
    // The local skill list feeds the `/skills` popup, pinning, and `<skill>` slash dispatch.
    // The daemon loads its own copy for `skill_view`/`skills_list`; the TUI needs this one.
    let skills_arc = load_skills(&config);
    let feature_toggles = FeatureToggles::from_config(&config);
    let (remote_event_tx, remote_event_rx) = mpsc::unbounded_channel();
    let remote_notifier = ui.tui_notifier();
    let web_bridge = WebBridge::connect_or_start(
        &config,
        &session.session_id,
        remote_event_tx,
        remote_notifier.clone(),
    )
    .await
    .ok_or_else(|| {
        HarnessError::ConfigurationError(
            "luna web daemon could not be started or reached; chat requires it \
             (run `luna web` and check ~/.luna/web.log, or remove the stale \
             daemon with `luna web --stop`)"
                .to_string(),
        )
    })?;
    if let Some(warning) = web_bridge.take_startup_warning() {
        ui.set_transient_error(Some(warning));
    }
    if let Err(error) = web_bridge
        .set_session_tui_output(&session.session_id, true)
        .await
    {
        ui.set_transient_error(Some(error));
    }
    // Follow the terminal's launch directory automatically whenever `config.yaml` does not
    // explicitly pin `paths.workspace_root` (e.g. opening `luna` inside a VS Code project
    // terminal attaches to an existing daemon that may have started in another folder).
    if !harness_core::config::file_pins_workspace_root(&harness_core::config::config_file_path()) {
        if let Ok(cwd) = std::env::current_dir() {
            let canonical = harness_core::fsutil::canonicalize(&cwd).unwrap_or(cwd);
            let cwd_str = canonical.to_string_lossy().into_owned();
            if web_bridge
                .set_workspace(Some(&cwd_str), Some("session"), false)
                .await
                .is_ok()
            {
                config.paths.workspace_root = canonical;
            }
        }
    }

    Ok(ChatRuntime {
        config,
        cred_manager,
        discovery,
        store,
        usage,
        session_id: session.session_id,
        todo_scope: session.todo_scope,
        current_provider: session.current_provider,
        current_model: session.current_model,
        compact_provider: session.compact_provider,
        compact_model: session.compact_model,
        feature_toggles,
        skills_arc,
        skills_readout,
        bg_queue,
        delegate_tool,
        command_bans,
        is_attended,
        ui,
        approval_rx,
        approval_activity: Arc::new(tokio::sync::Notify::new()),
        sudo_rx,
        clarify_rx,
        job_rx,
        delegate_rx,
        allow_all_session,
        plan_mode,
        work_mode,
        approval_policy,
        approval_stats: harness_core::ApprovalStats::default(),
        agent: Arc::new(tokio::sync::Mutex::new(stub_agent)),
        steer_handle,
        interrupt_handle,
        in_flight_tools: Arc::new(Mutex::new(Vec::new())),
        interruptions: Arc::new(Mutex::new(Vec::new())),
        compacting: Arc::new(AtomicBool::new(false)),
        display_settings,
        decider_cell,
        web_bridge: Some(web_bridge),
        remote_event_rx: Some(remote_event_rx),
    })
}

/// Load the installed skills for the TUI's local command surface.
///
/// Mirrors what the daemon loads for `skill_view`/`skills_list`: global skills, workspace
/// `.harness/skills`, the built-ins, and the scheduler/plugin skills. The TUI does not
/// execute tools itself in web-only mode, but `/skills` and `/<skill>` dispatch read this list.
fn load_skills(config: &Config) -> Option<Arc<Vec<harness_plugins::Skill>>> {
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
    all_skills.extend(crate::commands::desktop::builtin_skills());
    if !all_skills
        .iter()
        .any(|s| harness_plugins::names_match(&s.name, harness_scheduler::AUTOMATION_SKILL_NAME))
    {
        all_skills.push(harness_scheduler::automation_skill());
    }
    if !all_skills
        .iter()
        .any(|s| harness_plugins::names_match(&s.name, harness_plugins::PLUGIN_SKILL_NAME))
    {
        all_skills.push(harness_plugins::plugin_skill());
    }
    if !all_skills
        .iter()
        .any(|s| harness_plugins::names_match(&s.name, harness_plugins::GITHUB_SKILL_NAME))
    {
        all_skills.push(harness_plugins::github_skill());
    }
    (!all_skills.is_empty()).then(|| Arc::new(all_skills))
}
