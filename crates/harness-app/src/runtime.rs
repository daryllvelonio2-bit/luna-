//! UI-agnostic session wiring and runtime assembly (`AppRuntime`).
//!
//! Prepares a complete agent session (store, provider, memory, notes, tools, MCP, checkpoints,
//! subagents, approval/clarify/sudo channels) without touching terminal I/O. Both `harness-cli`
//! and `harness-gui` build sessions on top of these primitives.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use harness_core::tools::TodoScope;
use harness_core::{
    Agent, AgentObserver, ApprovalDecision, ApprovalRequest, BackgroundSaver, CheckpointController,
    Config, DefaultToolRegistry, HarnessError, InterruptHandle, ModelProvider, SessionBinding,
    SessionStore, SqliteSessionStore, ToolRegistry,
};
use harness_memory::{
    build_memory_engine, ForgetMemoryTool, MemoryEngineKind, MemorySearchTool, SaveMemoryTool,
    UpdateMemoryTool,
};
use harness_notes::{
    DeleteNoteTool, FileNotesEngine, ListNotesTool, ReadNoteTool, SaveNoteTool, SearchNotesTool,
    UpdateNoteTool,
};
use harness_providers::{CredentialManager, GenericProviderClient, ModelDiscovery};
use tokio::sync::{mpsc, oneshot};

use crate::approval::{approval_settings_with_decider, build_headless_approver, ChannelApprover};
use crate::clarify::{ClarifyRequest, ClarifyResponse, ClarifyTool};
use crate::context_window::context_window;
use crate::decider::AutoDecider;
use crate::features::FeatureToggles;
use crate::memory_writer;
use crate::prompts::ChannelSudoPrompter;
use crate::session::{open_store, resolve_session, SessionSelection};
use crate::usage::UsageRecorder;

pub type AppAgent =
    Agent<GenericProviderClient, MemoryEngineKind, FileNotesEngine, DefaultToolRegistry>;

/// Extra tool-registration callback so callers (CLI desktop tools, plugin tools, scheduler tools)
/// can inject domain-specific tools into the shared registry during session preparation.
pub type ExtraToolRegistrar = Arc<
    dyn Fn(
            Arc<DefaultToolRegistry>,
        ) -> Pin<Box<dyn Future<Output = Result<(), HarnessError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone, Default)]
pub struct AppSessionOptions {
    pub interactive: bool,
    pub explicit_model: bool,
    pub system_prompt_prefix: Option<String>,
    pub extra_tools: Option<ExtraToolRegistrar>,
    /// Optional per-session approval mode override (e.g. autonomous automations).
    pub approval_mode_override: Option<harness_core::ApprovalMode>,
    /// Optional shared session store so multi-session hosts reuse one SQLite connection and page
    /// cache instead of opening a fresh `sessions.db` handle per session.
    pub shared_store: Option<Arc<SqliteSessionStore>>,
    /// Optional shared subagent registry so reopened sessions keep task visibility.
    pub shared_subagent_registry: Option<harness_core::tools::SharedSubagentRegistry>,
    /// Optional shared session command ban list, so bans survive runtime rebuilds.
    pub command_bans: Option<Arc<harness_core::CommandBans>>,
    /// When true, this runtime belongs to a specialist team member (cannot call `delegate_task`
    /// or orchestrator-only `team_*` control tools).
    pub is_team_worker: bool,
    /// Optional team roster & communication prompt injected into the member's system prompt.
    pub team_context: Option<String>,
    /// Optional job-based persona override (for team members).
    pub profile_persona: Option<String>,
    /// Optional job-based behavior override (for team members).
    pub profile_behavior: Option<String>,
}

pub struct AppSessionChannels {
    pub approval_tx: mpsc::UnboundedSender<(ApprovalRequest, oneshot::Sender<ApprovalDecision>)>,
    pub approval_rx: mpsc::UnboundedReceiver<(ApprovalRequest, oneshot::Sender<ApprovalDecision>)>,
    pub approval_activity: Arc<tokio::sync::Notify>,
    pub clarify_tx: mpsc::UnboundedSender<(ClarifyRequest, oneshot::Sender<ClarifyResponse>)>,
    pub clarify_rx: mpsc::UnboundedReceiver<(ClarifyRequest, oneshot::Sender<ClarifyResponse>)>,
    pub sudo_rx: mpsc::UnboundedReceiver<(String, oneshot::Sender<Option<String>>)>,
    pub job_rx: mpsc::UnboundedReceiver<harness_core::tasks::JobCompletion>,
}

pub struct AppRuntime {
    pub config: Config,
    pub cred_manager: Arc<CredentialManager>,
    pub discovery: Arc<ModelDiscovery>,
    pub store: Arc<SqliteSessionStore>,
    pub usage: Arc<UsageRecorder>,
    pub session_id: String,
    pub todo_scope: TodoScope,
    pub current_provider: String,
    pub current_model: String,
    pub compact_provider: Option<String>,
    pub compact_model: Option<String>,
    pub feature_toggles: FeatureToggles,
    pub registry: Arc<DefaultToolRegistry>,
    /// Session-scoped shell command bans enforced by the registry and terminal tool.
    pub command_bans: Arc<harness_core::CommandBans>,
    pub memory: Arc<MemoryEngineKind>,
    pub notes: Arc<FileNotesEngine>,
    pub bg_queue: Arc<harness_core::tasks::BackgroundTaskQueue>,
    pub delegate_tool: Arc<harness_core::tools::DelegateTaskTool>,
    pub checkpoints: Arc<CheckpointController>,
    pub allow_all_session: Arc<AtomicBool>,
    pub plan_mode: Arc<AtomicBool>,
    /// True exactly while the working mode is [`harness_core::WorkingMode::Work`].
    pub work_mode: Arc<AtomicBool>,
    /// The `/approvals` axis: session policy, mirrored into `allow_all_session`.
    pub approval_policy: harness_core::ApprovalPolicyCell,
    /// Approval outcome counters shared with the approver (Work loop input).
    pub approval_stats: harness_core::ApprovalStats,
    /// The `auto` decision model for this session, when configured. Shared with the approver
    /// through a cell (see [`Self::refresh_decider`]) so a Settings save applies live.
    pub decider_cell: Arc<std::sync::Mutex<Option<Arc<crate::decider::AutoDecider>>>>,
    pub agent: Arc<tokio::sync::Mutex<AppAgent>>,
    pub steer_handle: Arc<Mutex<VecDeque<String>>>,
    pub interrupt_handle: Arc<InterruptHandle>,
    /// Zen free-limit recovery coordinator (`/opencode-free-bypass`); `None` when no
    /// device serial is configured in `usage.ip_reset`.
    pub quota_recovery: Option<Arc<harness_core::quota_recovery::QuotaRecovery>>,
    pub channels: AppSessionChannels,
}

/// Build the Zen free-limit recovery coordinator and its `QuotaHitHook` when the
/// active provider is literally `opencode-free` and a device serial is configured.
/// Every other provider returns `(None, None)`.
pub fn build_zen_free_recovery(
    config: &Config,
    usage: &Arc<UsageRecorder>,
    provider: &str,
) -> (
    Option<Arc<harness_core::quota_recovery::QuotaRecovery>>,
    Option<harness_providers::client::QuotaHitHook>,
) {
    if !provider.eq_ignore_ascii_case("opencode-free") {
        return (None, None);
    }
    harness_core::quota_recovery::set_post_reset_timeout_secs(
        config.usage.ip_reset.post_reset_timeout_secs,
    );
    if harness_core::quota_recovery::active_device_serial().is_empty()
        && !config.usage.ip_reset.device_serial.trim().is_empty()
    {
        harness_core::quota_recovery::set_active_device_serial(
            &config.usage.ip_reset.device_serial,
        );
    }
    // Fresh connection per IP check (pool_idle_secs = 0): after a mobile-data
    // toggle a pooled connection rides the dead pre-toggle NAT mapping.
    let toggle: Arc<dyn harness_core::quota_recovery::DataToggle> =
        Arc::new(harness_providers::ip_segment::AdbDataToggle {
            adb_path: config.usage.ip_reset.adb_path.clone(),
            device_serial: config.usage.ip_reset.device_serial.clone(),
            http: harness_providers::shared_http_client(5, 0).unwrap_or_default(),
        });
    let recovery = harness_core::quota_recovery::QuotaRecovery::new(
        toggle,
        harness_core::quota_recovery::global_bypass(),
    );
    let recovery_cb = recovery.clone();
    let usage_cb = usage.clone();
    let hook: harness_providers::client::QuotaHitHook =
        Arc::new(move |segment: String, ip: Option<String>| {
            let recovery = recovery_cb.clone();
            let usage = usage_cb.clone();
            Box::pin(async move {
                let recovered = matches!(
                    recovery.recover(&segment, ip).await,
                    Some(harness_core::quota_recovery::RecoveryOutcome::RetryNow { .. })
                );
                if recovered {
                    // Persistent global counter shown beside the bypass indicator;
                    // survives sessions/restarts. Bump the process generation
                    // right alongside it so stop -> resend -> `/continue` fires
                    // ONLY when the IP reset count actually changed.
                    usage.record_bypass_reset().await;
                    harness_core::quota_recovery::note_ip_reset_changed();
                }
                recovered
            }) as futures_util::future::BoxFuture<'static, bool>
        });
    (Some(recovery), Some(hook))
}

/// Build the `auto` decision model from config: explicit approval pair plus at least one
/// active priority instruction. `None` in every other case (legacy `auto`).
pub fn build_auto_decider(
    config: &Config,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    session_id: &str,
) -> Option<Arc<AutoDecider>> {
    let (provider, model) = config.tools.explicit_approval_model()?;
    let bodies = harness_core::active_instruction_bodies(config);
    if !config.tools.auto_decider_configured(bodies.len()) {
        return None;
    }
    let client = GenericProviderClient::new(
        provider.clone(),
        model.clone(),
        cred_manager.clone(),
        discovery.clone(),
        config.providers.get(&provider),
    )
    .ok()?;
    Some(Arc::new(AutoDecider::new(
        Arc::new(client.with_session_id(session_id)),
        model,
        config.tools.approval_reasoning_effort,
        bodies,
    )))
}

impl AppRuntime {
    /// Current working mode, derived from the mode flags. Approvals are not
    /// consulted: switching mode never changes them and vice versa.
    pub fn working_mode(&self) -> harness_core::WorkingMode {
        if self.plan_mode.load(std::sync::atomic::Ordering::SeqCst) {
            harness_core::WorkingMode::Plan
        } else if self.work_mode.load(std::sync::atomic::Ordering::SeqCst) {
            harness_core::WorkingMode::Work
        } else {
            harness_core::WorkingMode::Default
        }
    }

    /// Switch the working mode. Touches only the mode flags — never the
    /// approval policy / allow-all mirror.
    pub fn set_working_mode(&self, mode: harness_core::WorkingMode) {
        use std::sync::atomic::Ordering::SeqCst;
        self.plan_mode
            .store(mode == harness_core::WorkingMode::Plan, SeqCst);
        self.work_mode
            .store(mode == harness_core::WorkingMode::Work, SeqCst);
    }

    /// Whether approvals are effectively on for this session.
    pub fn approvals_enabled(&self) -> bool {
        harness_core::approval_policy_of(&self.approval_policy)
            .approvals_enabled(self.config.tools.approval)
    }

    /// Turn approvals on/off for this session (`/approvals`).
    pub fn set_approvals_enabled(&self, enabled: bool) {
        harness_core::set_approvals_enabled(
            &self.approval_policy,
            &self.allow_all_session,
            self.config.tools.approval,
            enabled,
        );
    }

    /// The effective approval level (`ask`/`auto`/`yolo`/`deny`) for this session.
    pub fn approval_level(&self) -> harness_core::ApprovalLevel {
        harness_core::approval_policy_of(&self.approval_policy)
            .effective_level(self.config.tools.approval)
    }

    /// Whether `auto` has everything it needs to judge mutating calls: an
    /// explicit decision model with at least one active priority instruction.
    /// The web send gate and the queue drain both consult this so parked text
    /// cannot leak out before the setup flow finishes.
    pub fn auto_decider_ready(&self) -> bool {
        self.approval_level() != harness_core::ApprovalLevel::Auto
            || self
                .decider_cell
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    /// The live decider, if one is configured.
    pub fn decider(&self) -> Option<Arc<crate::decider::AutoDecider>> {
        self.decider_cell
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Rebuild the live session's decider after the global approval pair or
    /// the priority-instruction list changed in Settings. Rebuilds from the
    /// shared config cell value the web layer wrote, so a Settings save
    /// takes effect without a reopen; the agent's gate flag follows the cell.
    pub fn refresh_decider(&self, config: &Config) {
        let next = build_auto_decider(
            config,
            &self.cred_manager,
            &self.discovery,
            &self.session_id,
        );
        *self.decider_cell.lock().unwrap_or_else(|e| e.into_inner()) = next;
    }

    /// Refresh what the decider enforces (in place on the live decider) after
    /// `/instructions` (or the web Settings editor) changed the active list.
    pub fn refresh_decider_instructions(&self, bodies: Vec<String>) {
        if let Some(decider) = self.decider() {
            decider.set_instructions(bodies);
        }
    }

    /// Set the approval level for this session. The web layer persists the
    /// resulting policy on the session row (see `set_session_approvals`), so
    /// an explicit choice — including `yolo` — survives a restart/reopen;
    /// this setter itself only touches the live cell.
    pub fn set_approval_level(&self, level: harness_core::ApprovalLevel) {
        harness_core::set_approval_level(
            &self.approval_policy,
            &self.allow_all_session,
            self.config.tools.approval,
            level,
        );
    }

    /// Cycle ask -> auto -> yolo -> ask and return the new effective level.
    /// A hard config deny leaves the level at `deny`.
    pub fn cycle_approval_level(&self) -> harness_core::ApprovalLevel {
        let policy = harness_core::approval_policy_of(&self.approval_policy);
        let next = policy.cycled(self.config.tools.approval);
        if next != policy {
            *self
                .approval_policy
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = next;
            self.allow_all_session.store(
                next.is_allow_all(self.config.tools.approval),
                std::sync::atomic::Ordering::SeqCst,
            );
        }
        self.approval_level()
    }

    /// Assemble a complete headless session runtime.
    pub async fn prepare(
        mut config: Config,
        cred_manager: Arc<CredentialManager>,
        discovery: Arc<ModelDiscovery>,
        selection: SessionSelection,
        options: AppSessionOptions,
        observer: Option<AgentObserver>,
    ) -> Result<Self, HarnessError> {
        let store = match options.shared_store {
            Some(store) => store,
            None => Arc::new(open_store(&config)?),
        };
        let usage = Arc::new(UsageRecorder::from_config(&config));
        let session_id = resolve_session(store.as_ref(), selection).await?;
        let todo_scope = TodoScope::new(config.paths.todos_dir.clone(), &session_id);

        let mut current_provider = config.model.provider.clone();
        let mut current_model = config.model.default.clone();
        let record = store.get(&session_id).await?;
        if !options.explicit_model {
            if let Some((provider, model)) = record.model.clone() {
                current_provider = provider;
                current_model = model;
            }
        }
        // An empty provider is a valid state: the session opens, `/model` sets one, and the first turn
        // says how. Refusing here kept the web/desktop runtime closed on a fresh install.

        config.agent.context_window =
            Some(context_window(&config, &discovery, &current_provider, &current_model) as usize);

        if record.model.is_none() {
            store
                .set_model(&session_id, &current_provider, &current_model)
                .await?;
        }

        let compact_provider = record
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
        let compact_model = record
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

        for (prov, cred_id) in &record.credential_priorities {
            cred_manager.set_session_priority_credential(&session_id, prov, cred_id);
        }

        // Zen free-limit recovery, built before the client so the hook can capture the
        // coordinator directly: the send path awaits `recover()` inline (toggle +
        // IP-change verify), increments the persistent reset count, and hands off
        // to the one-shot stop -> resend -> `/continue` path. Scoped to sessions
        // whose provider is literally opencode-free; other providers never build a
        // coordinator, so the bypass cannot affect them at all.
        let (quota_recovery, quota_hit_callback) =
            build_zen_free_recovery(&config, &usage, &current_provider);

        let provider = Arc::new(
            GenericProviderClient::new(
                current_provider.clone(),
                current_model.clone(),
                cred_manager.clone(),
                discovery.clone(),
                config.providers.get(&current_provider),
            )?
            .with_session_id(&session_id)
            .with_ip_segment_store(usage.ip_segment_store())
            .with_quota_hit_callback(quota_hit_callback.clone())
            .with_image_fallback(
                config.model.image_fallback_provider.clone(),
                config.model.image_fallback_model.clone(),
            ),
        );

        let (comp_p, comp_m) = match &record.compact_model {
            Some((p, m)) => (p.clone(), m.clone()),
            None => (
                compact_provider
                    .clone()
                    .unwrap_or_else(|| current_provider.clone()),
                compact_model
                    .clone()
                    .unwrap_or_else(|| current_model.clone()),
            ),
        };
        // Never *default* compaction onto an OpenCode agent route (its build agent ignores
        // Luna's options and reports its own prompt size as usage); a pair the user pinned on
        // the session row or configured wholesale is honored as chosen.
        let compaction_explicit = record.compact_model.is_some()
            || (compact_provider.is_some() && compact_model.is_some());
        let compaction = if !compaction_explicit
            && harness_providers::is_opencode_agent_route(&comp_p)
        {
            tracing::warn!(
                provider = %comp_p,
                "context compaction is not defaulted to the OpenCode agent route; \
                 pick a direct-API compaction provider instead"
            );
            None
        } else {
            GenericProviderClient::new(
                comp_p.clone(),
                comp_m.clone(),
                cred_manager.clone(),
                discovery.clone(),
                config.providers.get(&comp_p),
            )
            .ok()
            .map(|client| harness_core::CompactionSetup {
                provider: Arc::new(client.with_session_id(&session_id)) as Arc<dyn ModelProvider>,
                model: comp_m,
            })
        };

        let memory = build_memory_engine(&config)?;
        let notes = Arc::new(FileNotesEngine::new(
            config.paths.notes_dir.clone(),
            Some(config.paths.notes_db.clone()),
        )?);
        let memory_dyn: Arc<dyn harness_core::MemoryEngine> = memory.clone();
        let memory_saver = memory_writer::build_saver(
            &config,
            &memory_dyn,
            notes.clone(),
            &current_provider,
            &current_model,
            &session_id,
            cred_manager.clone(),
            discovery.clone(),
        );
        let feature_toggles = FeatureToggles::from_config(&config);
        let command_bans = options
            .command_bans
            .clone()
            .unwrap_or_else(|| Arc::new(harness_core::CommandBans::new()));
        let registry = Arc::new(DefaultToolRegistry::with_command_bans(command_bans.clone()));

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
                MemorySearchTool::new(memory.clone())
                    .with_notes(notes.clone())
                    .with_notes_gate(feature_toggles.notes_atomic()),
            ))
            .await?;

        let bg_queue = Arc::new(
            harness_core::tasks::BackgroundTaskQueue::new(config.paths.jobs_dir.clone())
                .with_network_policy(config.tools.network)
                .with_command_bans(command_bans.clone()),
        );
        command_bans.register_queue(&bg_queue);
        let mut delegate_tool = harness_core::tools::DelegateTaskTool::new(
            provider.clone(),
            memory.clone(),
            notes.clone(),
            Some(store.clone()),
            config.clone(),
        );
        // The app crate cannot depend on the CLI command layer, so resolve the same way `luna
        // chat`/`luna exec` do: build each configured slot's client with this process's managers.
        let mut fallback_entries = Vec::with_capacity(config.subagents.len());
        for selection in &config.subagents {
            if let Ok(client) = harness_providers::GenericProviderClient::new(
                selection.provider.clone(),
                selection.model.clone(),
                cred_manager.clone(),
                discovery.clone(),
                config.providers.get(&selection.provider),
            ) {
                let (_, sub_quota_hook) =
                    build_zen_free_recovery(&config, &usage, &selection.provider);
                fallback_entries.push(harness_core::tools::SubagentPoolEntry {
                    client: Arc::new(
                        client
                            .with_session_id(session_id.as_str())
                            .with_ip_segment_store(usage.ip_segment_store())
                            .with_quota_hit_callback(sub_quota_hook),
                    ),
                    effort: selection.thinking,
                    provider_id: selection.provider.clone(),
                    model: selection.model.clone(),
                });
            }
        }
        delegate_tool.set_subagent_fallbacks(fallback_entries);
        if let Some(ref shared) = options.shared_subagent_registry {
            delegate_tool = delegate_tool.with_shared_registry(shared);
        }
        let delegate_tool = Arc::new(delegate_tool);
        if !options.is_team_worker {
            registry.register(delegate_tool.clone()).await?;
        }

        let sudo_cache = Arc::new(Mutex::new(std::env::var("SUDO_PASSWORD").ok()));
        let (sudo_tx, sudo_rx) =
            mpsc::unbounded_channel::<(String, oneshot::Sender<Option<String>>)>();
        let sudo_prompter = Arc::new(ChannelSudoPrompter::new(sudo_tx));

        let read_cache = harness_core::tools::ReadCache::new();
        let reg_dyn: Arc<dyn ToolRegistry> = registry.clone();
        harness_core::tools::register_core_tools_shared_queue(
            &reg_dyn,
            &config,
            read_cache,
            Some(sudo_cache),
            Some(sudo_prompter),
            bg_queue.clone(),
            todo_scope.clone(),
        )
        .await?;

        // On-demand artifact access: the model fetches a recorded screenshot/image only
        // when it asks (`list_artifacts` / `view_artifact`); nothing is injected into
        // the prompt per turn.
        harness_core::tools::register_artifact_tools(&reg_dyn, store.clone(), session_id.clone())
            .await?;

        // MCP servers are not spawned at startup: opening the app must not block on a server
        // whose host is not running. They register lazily when MCP is enabled for the session.

        if let Some(extra) = options.extra_tools {
            extra(registry.clone()).await?;
        }

        let checkpoints = Arc::new(CheckpointController::new(
            config.paths.checkpoints_dir.clone(),
            config.paths.workspace_root.clone(),
            &config.checkpoints,
        ));
        registry
            .register_middleware(Arc::new(harness_core::CheckpointMiddleware::new(
                checkpoints.clone(),
            )))
            .await;

        let (job_tx, job_rx) = mpsc::unbounded_channel::<harness_core::tasks::JobCompletion>();
        if options.interactive {
            bg_queue.set_completion_notifier(Arc::new(move |completion| {
                let _ = job_tx.send(completion);
            }));
        }

        let effective_approval = options
            .approval_mode_override
            .unwrap_or(config.tools.approval);
        let (approval_tx, approval_rx) =
            mpsc::unbounded_channel::<(ApprovalRequest, oneshot::Sender<ApprovalDecision>)>();
        let allow_all_session = Arc::new(AtomicBool::new(
            effective_approval == harness_core::ApprovalMode::Allow
                || record.approval_policy.is_allow_all(effective_approval),
        ));
        let plan_mode = Arc::new(AtomicBool::new(
            record.working_mode == harness_core::WorkingMode::Plan,
        ));
        let work_mode = Arc::new(AtomicBool::new(
            record.working_mode == harness_core::WorkingMode::Work,
        ));
        // Restore the persisted per-session policy: an explicit `/approvals
        // off` (yolo) recorded on the session row must survive this reopen
        // instead of silently resetting to the config default. Rows from
        // before the column existed carry `Inherited`.
        let approval_policy = harness_core::new_approval_policy_cell(record.approval_policy);
        let approval_stats = harness_core::ApprovalStats::default();
        // The `auto` decision model: explicit approval pair + active priority instructions.
        // Either half missing means no decider (legacy `auto`); the web send gate prompts the
        // user to configure whichever half is missing. Held in a shared cell so a Settings
        // save can rebuild it live (see `refresh_decider`).
        let priority_instructions = harness_core::active_instruction_bodies(&config);
        let decider: Option<Arc<crate::decider::AutoDecider>> =
            if options.interactive && effective_approval != harness_core::ApprovalMode::Deny {
                build_auto_decider(&config, &cred_manager, &discovery, &session_id)
            } else {
                None
            };
        let decider_cell: Arc<std::sync::Mutex<Option<Arc<crate::decider::AutoDecider>>>> =
            Arc::new(std::sync::Mutex::new(decider.clone()));
        let (approver, approval_activity): (
            Arc<dyn harness_core::Approver>,
            Arc<tokio::sync::Notify>,
        ) = if options.interactive && effective_approval != harness_core::ApprovalMode::Deny {
            let mut ch = ChannelApprover::new(
                approval_tx.clone(),
                allow_all_session.clone(),
                plan_mode.clone(),
            )
            .with_config_mode(effective_approval)
            .with_policy(approval_policy.clone())
            .with_stats(approval_stats.clone());
            if let Some(decider) = &decider {
                ch = ch.with_decider_cell(decider_cell.clone());
                let _ = decider;
            }
            let ch = Arc::new(ch);
            let act = ch.activity_handle();
            (ch, act)
        } else {
            (
                build_headless_approver(&config),
                Arc::new(tokio::sync::Notify::new()),
            )
        };

        let (clarify_tx, clarify_rx) =
            mpsc::unbounded_channel::<(ClarifyRequest, oneshot::Sender<ClarifyResponse>)>();
        registry
            .register(Arc::new(ClarifyTool::new(clarify_tx.clone())))
            .await?;

        let mut agent_config = config.agent.clone();
        if let Some(prefix) = options.system_prompt_prefix {
            agent_config.system_prompt_prefix = Some(match agent_config.system_prompt_prefix {
                Some(existing) if !existing.is_empty() => format!("{existing}\n\n{prefix}"),
                _ => prefix,
            });
        }
        agent_config.workspace_root = Some(config.paths.workspace_root.clone());
        agent_config.memory_mode = config.memory.mode;
        agent_config.memory_cards_per_turn = config.memory.cards_per_turn;
        agent_config.memory_enabled = config.memory_effective_enabled();
        agent_config.notes_enabled = config.notes_effective_enabled();
        agent_config.skills_enabled = config.skills_effective_enabled();
        agent_config.mcp_enabled = config.mcp_effective_enabled();

        // Resolve pinned skills (session-specific + global)
        let session_pinned = store
            .get_pinned_skills(&session_id)
            .await
            .unwrap_or_default();
        let mut combined_pinned = config.agent.pinned_skills.clone();
        for sp in session_pinned {
            if !combined_pinned
                .iter()
                .any(|p| harness_plugins::names_match(p, &sp))
            {
                combined_pinned.push(sp);
            }
        }
        if !combined_pinned.is_empty() {
            let mut available_skills = Vec::new();
            if let Ok(loaded) =
                harness_plugins::SkillLoader::load_skills_from_dir(&config.paths.skills_dir)
            {
                available_skills.extend(loaded);
            }
            let ws_skills = config.paths.workspace_root.join(".harness/skills");
            if ws_skills.exists() {
                if let Ok(loaded) = harness_plugins::SkillLoader::load_skills_from_dir(&ws_skills) {
                    available_skills.extend(loaded);
                }
            }
            available_skills.push(harness_plugins::plugin_skill());
            available_skills.push(harness_plugins::github_skill());
            agent_config.pinned_skills = combined_pinned.clone();
            agent_config.pinned_skill_instructions = harness_plugins::resolve_pinned_instructions(
                &combined_pinned,
                &available_skills,
                Some(&config.paths.skills_dir),
            );
        }
        // Priority instructions reach the web agent too — the CLI has always loaded them, the
        // headless runtime silently never did, which also meant `auto` judging had nothing to
        // enforce against here.
        agent_config.priority_instructions = priority_instructions.clone();
        agent_config.is_team_worker = options.is_team_worker;
        agent_config.team_context = options.team_context.clone();
        if let Some(persona) = options.profile_persona.clone() {
            agent_config.profile_persona = Some(persona);
        }
        if let Some(behavior) = options.profile_behavior.clone() {
            agent_config.profile_behavior = Some(behavior);
        }

        let mut agent = Agent::new(
            provider,
            memory.clone(),
            notes.clone(),
            registry.clone(),
            agent_config,
        )
        .with_todo_scope(todo_scope.clone())
        .with_permissions(harness_core::PermissionEngine::validate(
            config.tools.permissions.clone(),
        )?)
        .with_approval(
            approver.clone(),
            approval_settings_with_decider(&config, decider.is_some()),
        )
        .with_session(SessionBinding {
            store: store.clone(),
            session_id: session_id.clone(),
            resume_max_messages: config.session.resume_max_messages,
        });

        delegate_tool.set_worker_approver(approver);
        agent.set_background_saver(memory_saver.map(|s| s as Arc<dyn BackgroundSaver>));
        // Default every opened/reopened session to the user's sticky thinking
        // preference so switching sessions or restarting never resets it.
        agent.set_reasoning_effort(config.model.reasoning_effort);

        let hooks = Arc::new(harness_core::HookRunner::load(
            &config.paths.workspace_root,
            &config.hooks,
        )?);
        agent = agent
            .with_hooks(hooks)
            .with_checkpoints(checkpoints.clone());
        if let Some(obs) = observer {
            agent = agent.with_observer(obs);
        }
        if let Some(setup) = compaction {
            agent = agent.with_compaction(setup);
        }

        let steer_handle = agent.steer_handle();
        let interrupt_handle = agent.interrupt_handle();
        delegate_tool.set_steer_handle(steer_handle.clone());
        let agent = Arc::new(tokio::sync::Mutex::new(agent));

        {
            let ag = agent.lock().await;
            if let Err(error) = ag
                .emit_hook_event(harness_core::HookEvent::SessionStart, None)
                .await
            {
                tracing::warn!("session_start hook refused the run: {}", error);
            }
        }

        Ok(Self {
            config,
            cred_manager,
            discovery,
            store,
            usage,
            session_id,
            todo_scope,
            current_provider,
            current_model,
            compact_provider,
            compact_model,
            feature_toggles,
            registry,
            command_bans,
            memory,
            notes,
            bg_queue,
            delegate_tool,
            checkpoints,
            allow_all_session,
            plan_mode,
            work_mode,
            approval_policy,
            approval_stats,
            decider_cell,
            agent,
            steer_handle,
            interrupt_handle,
            quota_recovery,
            channels: AppSessionChannels {
                approval_tx,
                approval_rx,
                approval_activity,
                clarify_tx,
                clarify_rx,
                sudo_rx,
                job_rx,
            },
        })
    }
}
