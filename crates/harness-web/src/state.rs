use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use chrono::Utc;
use tokio::sync::{broadcast, oneshot, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use harness_app::events::{from_agent_event, from_subagent_event, AppEvent};
use harness_app::runtime::{AppRuntime, AppSessionOptions, ExtraToolRegistrar};
use harness_app::session::{create_session as create_store_session, open_store, SessionSelection};
use harness_core::config::Config;
use harness_core::profiles::{
    apply_profile_prompt_and_overrides, load as load_profile, DEFAULT_PROFILE,
};
use harness_core::session::{SessionStore, SqliteSessionStore};
use harness_core::team::team_binding_for_session;
use harness_core::tools::{register_profile_tools, register_team_tools_with_wake};
use harness_core::{ApprovalDecision, ClarifyResponse, HarnessError, ToolRegistry};
use harness_plugins::{
    github_skill, plugin_skill, register_plugin_tools, PluginManager, SkillLoader, SkillViewTool,
    SkillsListTool, GITHUB_SKILL_NAME, PLUGIN_SKILL_NAME,
};
use harness_providers::{CredentialManager, ModelDiscovery};
use harness_scheduler::{
    automation_skill, ensure_scheduler_plugin, register_schedule_tools_with_service,
    CancellableDeliveryHandler, DeliveryReceipt, DeliveryTarget, ExecutionMode, ScheduleStore,
    ScheduleTask, SchedulerService, AUTOMATION_SKILL_NAME,
};

use crate::auth::WebAuthState;

#[derive(Clone, Debug, serde::Serialize)]
pub struct WebGoalStatus {
    pub objective: String,
    pub iteration: usize,
    pub max_iterations: usize,
    pub running: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LiveToolCallSnapshot {
    pub name: String,
    pub arguments: serde_json::Value,
    pub output: String,
    pub is_error: Option<bool>,
    pub finished: bool,
    /// Seconds the finished call ran, when the executing route measured it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_secs: Option<f32>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ActiveTurnSnapshot {
    pub active: bool,
    pub query: String,
    pub reasoning: String,
    pub content: String,
    pub tool_calls: Vec<LiveToolCallSnapshot>,
    pub started_at_unix_ms: u64,
}

pub struct ActiveGoalHandle {
    pub status: WebGoalStatus,
    pub cancel: CancellationToken,
}

pub struct ActiveSessionHandle {
    pub runtime: Arc<Mutex<AppRuntime>>,
    pub turn_running: Arc<AtomicBool>,
    /// A `/continue` wake arrived while a turn was running. The running turn
    /// replays the stored transcript, so the completion notice that prompted
    /// the wake is already in its context; this flag only needs to fire when
    /// that turn is about to end without picking the notice up (e.g. it
    /// started before the notice was stored). Drained at every turn end.
    pub pending_continue: Arc<AtomicBool>,
    /// A `/compact` fold is running in the background for this session. Set before the
    /// fold is spawned so a second compact request conflicts instead of queueing a
    /// duplicate fold behind the agent lock.
    pub compacting: Arc<AtomicBool>,
    pub active_cancel: std::sync::Mutex<Option<CancellationToken>>,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    pub pending_clarifies: Arc<Mutex<HashMap<String, oneshot::Sender<ClarifyResponse>>>>,
    pub pending_sudos: Arc<Mutex<HashMap<String, oneshot::Sender<Option<String>>>>>,
    pub queued_messages: Arc<Mutex<VecDeque<String>>>,
    pub active_goal: Arc<Mutex<Option<ActiveGoalHandle>>>,
    pub delegate_tool: Arc<harness_core::tools::DelegateTaskTool>,
    pub bg_queue: Arc<harness_core::tasks::BackgroundTaskQueue>,
    pub steer_handle: Arc<std::sync::Mutex<VecDeque<String>>>,
}

impl ActiveSessionHandle {
    /// Returns `true` if a turn is running or the session still owns running
    /// background subagents or non-daemon shell jobs that will wake it later.
    pub fn is_busy(&self) -> bool {
        self.turn_running.load(Ordering::SeqCst)
            || self.compacting.load(Ordering::SeqCst)
            || self.delegate_tool.has_running_tasks()
            || self.bg_queue.has_running_foreground_jobs()
    }
}

pub struct WebState {
    pub config: RwLock<Config>,
    pub launch_workspace_root: PathBuf,
    pub store: Arc<SqliteSessionStore>,
    pub cred_manager: Arc<CredentialManager>,
    pub discovery: Arc<ModelDiscovery>,
    pub plugin_manager: Arc<PluginManager>,
    pub scheduler: Arc<SchedulerService>,
    pub auth: Arc<WebAuthState>,
    /// Set the session cookie with `Secure` (advertised URL is HTTPS, via a proxy).
    pub cookie_secure: bool,
    pub sessions: Mutex<HashMap<String, Arc<ActiveSessionHandle>>>,
    pub active_turns: std::sync::Mutex<HashMap<String, ActiveTurnSnapshot>>,
    pub session_agents: RwLock<BTreeMap<String, String>>,
    pub session_profiles: RwLock<BTreeMap<String, String>>,
    /// Per-session workspace root overrides so simultaneous terminals/sessions in
    /// different project directories stay sandboxed independently.
    pub session_workspaces: RwLock<BTreeMap<String, PathBuf>>,
    pub session_subagents:
        std::sync::Mutex<HashMap<String, harness_core::tools::SharedSubagentRegistry>>,
    /// Per-session shell command bans, shared with the session runtime when it is built.
    pub session_command_bans: std::sync::Mutex<HashMap<String, Arc<harness_core::CommandBans>>>,
    pub memory_store: Mutex<Option<(Arc<harness_memory::MemoryStore>, std::time::Instant)>>,
    pub event_tx: broadcast::Sender<AppEvent>,
    pub shutdown_token: CancellationToken,
    /// Shared HTTP client reused across route handlers so TLS state and keep-alive pools are not
    /// rebuilt per request.
    pub http_client: reqwest::Client,
    /// Per-session controlled browser tabs (`agent-browser`) for UI preview, capture, and visual edits.
    pub browser: crate::browser::BrowserManager,
    /// `(mtime, len)` of the config file this state last loaded. `/connect` keys and the
    /// approval model are written to that file by the TUI too, so a stale daemon would keep
    /// reporting `auto` as unconfigured after the user had already configured it.
    config_stamp: std::sync::Mutex<Option<(std::time::SystemTime, u64)>>,
}

/// Resolve the on-disk config exactly the way the CLI does at startup, catalog defaults
/// included — a reload that dropped the provider catalog would lose `nvidia`/custom overrides
/// the approval pair depends on.
fn resolve_config_from_disk() -> Result<Config, HarnessError> {
    let mut defaults = Config::default();
    for provider in harness_providers::get_provider_catalog() {
        defaults.providers.insert(
            provider.id,
            harness_core::ProviderOverride {
                base_url: Some(provider.default_base_url),
                models_endpoint: Some(provider.models_endpoint),
                timeout_secs: Some(provider.timeout_secs),
                context_window: None,
            },
        );
    }
    let layers = harness_core::config::process_layers(defaults)?;
    Ok(harness_core::config::resolve(&layers)?.into_config())
}

/// `(mtime, len)` of the on-disk config, used to notice edits made by another Luna surface.
fn config_stamp() -> Option<(std::time::SystemTime, u64)> {
    let path = harness_core::config::config_file_path();
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl WebState {
    /// Re-read the config file when another Luna surface (the TUI's `/models` → Approval, a
    /// `/connect` key, or `/instructions`) wrote it, then rebuild every live session's `auto`
    /// decider from the fresh values.
    ///
    /// Without this the daemon kept the snapshot it started with: a decider picked in the TUI
    /// was invisible here, and every send came back `decision_model_not_configured` even though
    /// the pair and the instructions were both on disk.
    pub async fn sync_config_from_disk(&self) -> bool {
        let stamp = config_stamp();
        {
            let mut last = self.config_stamp.lock().unwrap_or_else(|e| e.into_inner());
            if *last == stamp {
                return false;
            }
            *last = stamp;
        }
        let fresh = match resolve_config_from_disk() {
            Ok(fresh) => fresh,
            Err(error) => {
                tracing::warn!("could not reload config from disk: {error}");
                return false;
            }
        };
        harness_core::quota_recovery::set_post_reset_timeout_secs(
            fresh.usage.ip_reset.post_reset_timeout_secs,
        );
        if !fresh.usage.ip_reset.device_serial.trim().is_empty() {
            harness_core::quota_recovery::set_active_device_serial(
                &fresh.usage.ip_reset.device_serial,
            );
        }
        {
            let mut cfg = self.config.write().await;
            *cfg = fresh.clone();
        }
        let instructions = harness_core::active_bodies(&harness_core::load_instructions(&fresh));
        let sessions: Vec<_> = self.sessions.lock().await.values().cloned().collect();
        for handle in sessions {
            let rt = handle.runtime.lock().await;
            rt.refresh_decider(&fresh);
            rt.agent
                .lock()
                .await
                .set_priority_instructions(instructions.clone());
        }
        true
    }

    pub async fn new(
        config: Config,
        bound_host: String,
        trusted_hosts: Vec<String>,
        static_token: Option<String>,
        cookie_secure: bool,
    ) -> Result<Arc<Self>, HarnessError> {
        // Restore persisted bypass settings so armed state, timeout, and device
        // serial survive daemon restarts automatically.
        harness_core::quota_recovery::global_bypass().set_armed(config.usage.ip_reset.armed);
        harness_core::quota_recovery::set_post_reset_timeout_secs(
            config.usage.ip_reset.post_reset_timeout_secs,
        );
        if !config.usage.ip_reset.device_serial.trim().is_empty() {
            harness_core::quota_recovery::set_active_device_serial(
                &config.usage.ip_reset.device_serial,
            );
        }
        let store = Arc::new(open_store(&config)?);
        let cred_manager = CredentialManager::new(Some(config.paths.credentials.clone()))?;

        let discovery = Arc::new(ModelDiscovery::new(
            Some(config.paths.models_cache.clone()),
            24,
            config.providers.clone(),
        ));

        let luna_dir = config
            .paths
            .sessions_db
            .parent()
            .unwrap_or(std::path::Path::new("."));
        let plugins_dir = luna_dir.join("plugins");
        let ws_plugins = config.paths.workspace_root.join(".luna/plugins");
        let plugin_manager = Arc::new(
            PluginManager::new(plugins_dir, Some(ws_plugins))
                .with_workspace_root(config.paths.workspace_root.clone()),
        );
        if let Err(err) = ensure_scheduler_plugin(&plugin_manager) {
            tracing::warn!("failed to ensure builtin scheduler plugin: {}", err);
        }
        if let Err(err) = plugin_manager.discover_and_load() {
            tracing::warn!("failed to discover plugins: {}", err);
        }

        let schedules_db = luna_dir.join("schedules.db");
        let sched_store = Arc::new(
            ScheduleStore::open(Some(&schedules_db))
                .map_err(|e| HarnessError::Io(format!("failed to open schedules store: {}", e)))?,
        );
        let scheduler = Arc::new(SchedulerService::new(sched_store));
        scheduler.set_workspace_root(config.paths.workspace_root.clone());
        if let Err(err) =
            scheduler.sync_plugin_declarations(&plugin_manager.schedule_declarations())
        {
            tracing::warn!("failed to sync plugin schedules: {}", err);
        }

        let (event_tx, _) = broadcast::channel(512);
        let launch_workspace_root = config.paths.workspace_root.clone();
        let http_client = reqwest::Client::builder()
            .pool_max_idle_per_host(4)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let state = Arc::new(Self {
            config: RwLock::new(config),
            launch_workspace_root,
            store,
            cred_manager,
            discovery,
            plugin_manager,
            scheduler,
            auth: Arc::new(WebAuthState::new(bound_host, trusted_hosts, static_token)),
            cookie_secure,
            sessions: Mutex::new(HashMap::new()),
            active_turns: std::sync::Mutex::new(HashMap::new()),
            session_agents: RwLock::new(BTreeMap::new()),
            session_profiles: RwLock::new(BTreeMap::new()),
            session_workspaces: RwLock::new(BTreeMap::new()),
            session_subagents: std::sync::Mutex::new(HashMap::new()),
            session_command_bans: std::sync::Mutex::new(HashMap::new()),
            memory_store: Mutex::new(None),
            event_tx,
            shutdown_token: CancellationToken::new(),
            http_client,
            browser: crate::browser::BrowserManager::new(),
            config_stamp: std::sync::Mutex::new(config_stamp()),
        });
        state.install_opencode_ui_bridge();
        Ok(state)
    }

    /// Bridge OpenCode-native permission/form prompts into the web approval flow.
    ///
    /// The native provider runs its own tool loop inside OpenCode and asks through a
    /// process-global bridge; the TUI installs one, the web server never did, so every
    /// native `shell`/`edit` prompt was silently rejected here (and the cut execution
    /// then hung the turn — see `session.execution.interrupted` handling in
    /// `harness-providers`). Forwarders route by the Luna session hint the provider
    /// tags each prompt with, falling back to the sole running turn when unattributed.
    /// An unroutable prompt is dropped unanswered, which the provider reads as reject /
    /// cancel — the same fail-closed outcome as before, but now only when there is
    /// genuinely no session waiting on it.
    fn install_opencode_ui_bridge(self: &Arc<Self>) {
        let (approval_tx, mut approval_rx) = tokio::sync::mpsc::unbounded_channel::<(
            Option<String>,
            harness_core::ApprovalRequest,
            oneshot::Sender<ApprovalDecision>,
        )>();
        let (clarify_tx, mut clarify_rx) = tokio::sync::mpsc::unbounded_channel::<(
            Option<String>,
            harness_core::ClarifyRequest,
            oneshot::Sender<ClarifyResponse>,
        )>();

        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some((hint, req, reply_tx)) = approval_rx.recv().await {
                let Some(state) = weak.upgrade() else {
                    continue;
                };
                let Some((session_id, handle)) = state.bridge_target(&hint).await else {
                    tracing::warn!(
                        "opencode permission prompt dropped: no web session waiting on it"
                    );
                    continue;
                };
                // A session in allow-all mode (config or an autonomous automation)
                // answers its own native prompts without a modal, exactly as its Luna
                // tools are answered by the runtime approver.
                let allow_all = handle
                    .runtime
                    .lock()
                    .await
                    .allow_all_session
                    .load(Ordering::SeqCst);
                if allow_all {
                    let _ = reply_tx.send(ApprovalDecision::Run);
                    continue;
                }
                let request_id = uuid::Uuid::new_v4().to_string();
                handle
                    .pending_approvals
                    .lock()
                    .await
                    .insert(request_id.clone(), reply_tx);
                state.emit_event(AppEvent::ApprovalRequested {
                    request_id,
                    session_id,
                    request: req,
                });
            }
        });

        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some((hint, req, reply_tx)) = clarify_rx.recv().await {
                let Some(state) = weak.upgrade() else {
                    continue;
                };
                let Some((session_id, handle)) = state.bridge_target(&hint).await else {
                    tracing::warn!("opencode form prompt dropped: no web session waiting on it");
                    continue;
                };
                let request_id = uuid::Uuid::new_v4().to_string();
                handle
                    .pending_clarifies
                    .lock()
                    .await
                    .insert(request_id.clone(), reply_tx);
                state.emit_event(AppEvent::ClarifyRequested {
                    request_id,
                    session_id,
                    request: req,
                });
            }
        });

        harness_providers::opencode::set_ui_bridge(harness_providers::opencode::OpencodeUiBridge {
            clarify_tx,
            approval_tx,
            // Per-session allow-all is decided by the forwarders above against each
            // runtime's own flag; the bridge flag stays false so the provider always
            // forwards (and creates its session with `ask` rules) instead of the
            // process-global flag silently allowing native calls for every session.
            allow_all: Arc::new(AtomicBool::new(false)),
            update_context_used_fn: None,
        });
    }

    /// The session an unattributed-or-hinted native prompt belongs to: the hinted
    /// session when named (never a substitute), otherwise the only session with a
    /// turn running — the one that must be waiting on the prompt.
    async fn bridge_target(
        &self,
        hint: &Option<String>,
    ) -> Option<(String, Arc<ActiveSessionHandle>)> {
        let map = self.sessions.lock().await;
        if let Some(session_id) = hint {
            return map.get(session_id).map(|h| (session_id.clone(), h.clone()));
        }
        let mut running = map
            .iter()
            .filter(|(_, h)| h.turn_running.load(Ordering::SeqCst));
        match (running.next(), running.next()) {
            (Some((session_id, handle)), None) => Some((session_id.clone(), handle.clone())),
            _ => None,
        }
    }

    /// The shared command-ban list for `session_id`, creating it on first use.
    pub fn session_command_bans(&self, session_id: &str) -> Arc<harness_core::CommandBans> {
        let mut map = self
            .session_command_bans
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.entry(session_id.to_string())
            .or_insert_with(|| Arc::new(harness_core::CommandBans::new()))
            .clone()
    }

    pub fn active_turn_snapshot(&self, session_id: &str) -> ActiveTurnSnapshot {
        self.active_turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn emit_event(&self, event: AppEvent) {
        self.record_active_turn_event(&event);
        self.sync_team_member_state(&event);
        let _ = self.event_tx.send(event);
    }

    /// Mirror daemon turn events into the per-member state files the team
    /// grid/cards read. Only `team_*` sessions participate; normal sessions
    /// return immediately after the binding lookup misses.
    fn sync_team_member_state(&self, event: &AppEvent) {
        use harness_core::team::{read_member_state, team_binding_for_session, write_member_state};

        let session_id = event.session_id();
        let Some(binding) = team_binding_for_session(session_id) else {
            return;
        };
        let mut state = read_member_state(&binding.manifest, &binding.member);
        match event {
            AppEvent::TurnStarted { .. } => {
                state.status = "running".to_string();
            }
            AppEvent::TurnFinished { .. } => {
                // `paused`/`stopped` set by control tools win over idle.
                if state.status != "paused" && state.status != "stopped" {
                    state.status = "idle".to_string();
                }
            }
            AppEvent::TurnFailed { .. } => {
                if state.status != "paused" && state.status != "stopped" {
                    state.status = "error".to_string();
                }
            }
            AppEvent::ToolExecuting {
                name, arguments, ..
            } => {
                state.status = "running".to_string();
                let preview: String = arguments.to_string().chars().take(96).collect();
                state.latest_tool_call = Some(format!("{name}({preview})"));
            }
            AppEvent::ToolExecuted {
                name,
                output,
                is_error,
                ..
            } => {
                let tag = if *is_error { "err" } else { "ok" };
                let preview: String = output.replace(['\n', '\r'], " ").chars().take(96).collect();
                state.latest_tool_result = Some(format!("[{tag}] {name}: {preview}"));
            }
            _ => return,
        }
        state.updated_at = Utc::now().to_rfc3339();
        let _ = write_member_state(&binding.manifest.team_dir, &state);
    }

    /// Wake team recipients after `team_message` persisted. Delivery reuses
    /// the normal session send semantics: idle sessions start a turn with the
    /// message, busy sessions get it steered (then queued) into the running
    /// turn. The inbox file stays the record; this only triggers the turn.
    /// `self` must be `Arc`-backed (true for the daemon's `WebState`).
    pub fn wake_team_recipients(
        self: &Arc<Self>,
        manifest: &harness_core::team::TeamManifest,
        msg: &harness_core::team::TeamMessage,
    ) {
        use harness_core::team::{member_session_id, normalize_team_slug};

        let prompt = format!(
            "[Team message from {} · {} · {}]\n\n{}",
            msg.from, msg.kind, msg.ts, msg.body
        );
        let is_control = msg.kind.eq_ignore_ascii_case("control");
        let sender_slug = normalize_team_slug(&msg.from);
        let to_slug = normalize_team_slug(&msg.to);
        let recipients: Vec<harness_core::team::TeamMember> = manifest
            .members
            .iter()
            .filter(|m| {
                let slug = normalize_team_slug(&m.name);
                slug != sender_slug && (to_slug == "all" || slug == to_slug)
            })
            .cloned()
            .collect();
        if recipients.is_empty() {
            return;
        }
        let state = self.clone();
        let manifest = manifest.clone();
        tokio::spawn(async move {
            for member in &recipients {
                let sid = member_session_id(&manifest.name, &member.name);
                let handle = match state.get_or_open_session(&sid, None).await {
                    Ok(h) => h,
                    Err(err) => {
                        tracing::warn!("team wake: could not open {sid}: {err}");
                        continue;
                    }
                };
                // Control (pause/kill): actually stop the running turn via
                // the normal interrupt path; never steer a new turn.
                if is_control {
                    if let Some(cancel) = handle
                        .active_cancel
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        cancel.cancel();
                    }
                    handle.pending_approvals.lock().await.clear();
                    handle.pending_clarifies.lock().await.clear();
                    handle.pending_sudos.lock().await.clear();
                    if let Ok(rt) = handle.runtime.try_lock() {
                        rt.interrupt_handle.cancel_call();
                    } else {
                        let runtime = handle.runtime.clone();
                        tokio::spawn(async move {
                            let rt = runtime.lock().await;
                            rt.interrupt_handle.cancel_call();
                        });
                    }
                    continue;
                }
                // `auto` without a decider must never start/queue/steer (same
                // gate as HTTP send): leave the inbox row parked for when the
                // user configures it instead of leaking past the gate.
                {
                    let rt = handle.runtime.lock().await;
                    if rt.approval_level() == harness_core::ApprovalLevel::Auto
                        && !rt.auto_decider_ready()
                    {
                        continue;
                    }
                }
                if handle
                    .turn_running
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
                {
                    // Busy: steer into the running turn (soft, no cancel).
                    // Scope the sync guard: it must drop before any await
                    // below or the spawn future stops being Send.
                    let steered = {
                        if let Ok(mut q) = handle.steer_handle.lock() {
                            q.push_back(prompt.clone());
                            true
                        } else {
                            false
                        }
                    };
                    if !steered {
                        handle
                            .queued_messages
                            .lock()
                            .await
                            .push_back(prompt.clone());
                    }
                    // Raced turn end: claim the slot back if it freed up.
                    if handle
                        .turn_running
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        if let Some(next) = pop_next_turn_prompt(&handle).await {
                            crate::routes::spawn_session_turn(
                                state.clone(),
                                sid.clone(),
                                handle.clone(),
                                crate::routes::SessionTurnInput::Prompt(next),
                            );
                        } else {
                            handle.turn_running.store(false, Ordering::SeqCst);
                        }
                    }
                    continue;
                }
                crate::routes::spawn_session_turn(
                    state.clone(),
                    sid,
                    handle,
                    crate::routes::SessionTurnInput::Prompt(prompt.clone()),
                );
            }
        });
    }

    fn record_active_turn_event(&self, event: &AppEvent) {
        const MAX_TOOL_OUTPUT_BYTES: usize = 16 * 1024;
        // Cap the live hydration buffers: a long turn's reasoning/content can
        // reach megabytes, and this snapshot exists only so a late-joining
        // client can reattach mid-turn. Keep the tail (the visible part);
        // the full text lives in the store transcript.
        const MAX_LIVE_TEXT_BYTES: usize = 256 * 1024;
        let mut map = self.active_turns.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            AppEvent::TurnStarted { session_id, query } => {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                map.insert(
                    session_id.clone(),
                    ActiveTurnSnapshot {
                        active: true,
                        query: query.clone(),
                        reasoning: String::new(),
                        content: String::new(),
                        tool_calls: Vec::new(),
                        started_at_unix_ms: now_ms,
                    },
                );
            }
            AppEvent::ReasoningDelta { session_id, delta } => {
                if let Some(snap) = map.get_mut(session_id) {
                    snap.reasoning.push_str(delta);
                    if snap.reasoning.len() > MAX_LIVE_TEXT_BYTES {
                        let drain_to = snap
                            .reasoning
                            .floor_char_boundary(snap.reasoning.len() - MAX_LIVE_TEXT_BYTES);
                        snap.reasoning.drain(..drain_to);
                    }
                }
            }
            AppEvent::ContentDelta { session_id, delta } => {
                if let Some(snap) = map.get_mut(session_id) {
                    snap.content.push_str(delta);
                    if snap.content.len() > MAX_LIVE_TEXT_BYTES {
                        let drain_to = snap
                            .content
                            .floor_char_boundary(snap.content.len() - MAX_LIVE_TEXT_BYTES);
                        snap.content.drain(..drain_to);
                    }
                }
            }
            AppEvent::ToolExecuting {
                session_id,
                name,
                arguments,
            } => {
                if let Some(snap) = map.get_mut(session_id) {
                    // Close the narration segment at the tool boundary, exactly like the
                    // agent's `handle_tool_executing`: the prose and reasoning streamed
                    // before a tool call become settled `assistant_text` rows, and only the
                    // final segment (after the last tool) is the live reply a client
                    // hydrates. Leaving earlier segments accumulated here made every
                    // segment replay as live content when the TUI reattached mid-turn.
                    snap.reasoning.clear();
                    snap.content.clear();
                    snap.tool_calls.push(LiveToolCallSnapshot {
                        name: name.clone(),
                        arguments: arguments.clone(),
                        output: String::new(),
                        is_error: None,
                        finished: false,
                        elapsed_secs: None,
                    });
                }
            }
            AppEvent::ToolOutput {
                session_id,
                name,
                chunk,
            } => {
                if let Some(snap) = map.get_mut(session_id) {
                    if let Some(tool) = snap
                        .tool_calls
                        .iter_mut()
                        .rev()
                        .find(|t| !t.finished && t.name == *name)
                    {
                        tool.output.push_str(chunk);
                        if tool.output.len() > MAX_TOOL_OUTPUT_BYTES {
                            let drain_to = tool
                                .output
                                .floor_char_boundary(tool.output.len() - MAX_TOOL_OUTPUT_BYTES);
                            tool.output.drain(..drain_to);
                        }
                    }
                }
            }
            AppEvent::ToolExecuted {
                session_id,
                name,
                is_error,
                output,
                elapsed_secs,
            } => {
                if let Some(snap) = map.get_mut(session_id) {
                    if let Some(tool) = snap
                        .tool_calls
                        .iter_mut()
                        .find(|t| !t.finished && t.name == *name)
                    {
                        tool.finished = true;
                        tool.is_error = Some(*is_error);
                        if *elapsed_secs > 0.0 {
                            tool.elapsed_secs = Some(*elapsed_secs);
                        }
                        if tool.output.is_empty() && !output.is_empty() {
                            let start = output.len().saturating_sub(MAX_TOOL_OUTPUT_BYTES);
                            let start = output.ceil_char_boundary(start);
                            tool.output = output[start..].to_string();
                        }
                    }
                }
            }
            AppEvent::Interrupted {
                session_id, text, ..
            } => {
                if let Some(snap) = map.get_mut(session_id) {
                    snap.query = text.clone();
                    snap.reasoning.clear();
                    snap.content.clear();
                    snap.tool_calls.clear();
                }
            }
            AppEvent::TurnFinished { session_id, .. } | AppEvent::TurnFailed { session_id, .. } => {
                map.remove(session_id);
            }
            _ => {}
        }
    }

    /// Remove cached session runtimes that are idle (no running turn and no running
    /// background subagents or foreground jobs) so they pick up updated configuration
    /// on next turn without stranding background wakeups.
    async fn evict_idle_sessions(&self) -> (usize, std::collections::HashSet<String>) {
        let mut map = self.sessions.lock().await;
        let before = map.len();
        map.retain(|_, handle| handle.is_busy());
        let evicted = before.saturating_sub(map.len());
        let live_ids = map.keys().cloned().collect();
        (evicted, live_ids)
    }

    pub async fn invalidate_idle_sessions(&self) {
        let _ = self.evict_idle_sessions().await;
    }

    /// Evict only `session_id` when idle so changing one session's workspace
    /// never disrupts other concurrent sessions running in other projects.
    pub async fn invalidate_idle_session(&self, session_id: &str) {
        let mut map = self.sessions.lock().await;
        if let Some(handle) = map.get(session_id) {
            if !handle.is_busy() {
                map.remove(session_id);
            }
        }
    }

    /// Resolve the active workspace root for `session_id`, falling back to the
    /// daemon default (`config.paths.workspace_root`).
    pub async fn effective_workspace_root(&self, session_id: Option<&str>) -> PathBuf {
        if let Some(sid) = session_id {
            if let Some(ws) = self.session_workspaces.read().await.get(sid).cloned() {
                return ws;
            }
        }
        self.config.read().await.paths.workspace_root.clone()
    }

    /// Return a shared `MemoryStore` instance for web routes, opening it once on demand
    /// instead of reloading the index per concurrent HTTP request.
    pub async fn memory_store(&self) -> Result<Arc<harness_memory::MemoryStore>, HarnessError> {
        let mut guard = self.memory_store.lock().await;
        if let Some((store, last_used)) = guard.as_mut() {
            *last_used = std::time::Instant::now();
            return Ok(store.clone());
        }
        let cfg = self.config.read().await.clone();
        let store = Arc::new(harness_memory::MemoryStore::open(
            harness_memory::store_config(&cfg),
        )?);
        *guard = Some((store.clone(), std::time::Instant::now()));
        Ok(store)
    }

    /// Evict idle session runtimes and side-tables, unload an idle shared `MemoryStore`, and
    /// shrink SQLite/glibc pages only when resources were actually released.
    pub async fn sweep_idle_resources(&self) {
        let (evicted_sessions, mut live_ids) = self.evict_idle_sessions().await;
        {
            let active_turns = self.active_turns.lock().unwrap_or_else(|e| e.into_inner());
            for (sid, snap) in active_turns.iter() {
                if snap.active {
                    live_ids.insert(sid.clone());
                }
            }
        }
        let mut pruned_side = 0usize;
        {
            let mut subs = self
                .session_subagents
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let before = subs.len();
            subs.retain(|sid, _| live_ids.contains(sid));
            pruned_side += before.saturating_sub(subs.len());
        }
        {
            let mut bans = self
                .session_command_bans
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let before = bans.len();
            bans.retain(|sid, _| live_ids.contains(sid));
            pruned_side += before.saturating_sub(bans.len());
        }

        let evicted_store = {
            let mut guard = self.memory_store.lock().await;
            match guard.as_ref() {
                Some((_, last_used))
                    if last_used.elapsed() >= std::time::Duration::from_secs(60) =>
                {
                    guard.take().map(|(store, _)| store)
                }
                _ => None,
            }
        };
        if let Some(store) = evicted_store.as_ref() {
            store.unload_cache();
        }

        if evicted_sessions > 0 || pruned_side > 0 || evicted_store.is_some() {
            self.store.shrink_memory();
            harness_memory::trim_process_heap();
        }
    }

    /// Re-sync plugin-declared schedules and drop idle cached sessions so newly created,
    /// updated, toggled, or deleted plugins take effect immediately across chat sessions.
    pub async fn sync_plugins_after_change(&self) {
        let _ = self
            .scheduler
            .sync_plugin_declarations(&self.plugin_manager.schedule_declarations());
        self.invalidate_idle_sessions().await;
    }

    pub async fn drop_session_if_idle(&self, session_id: &str) {
        let mut map = self.sessions.lock().await;
        if let Some(handle) = map.get(session_id) {
            if !handle.is_busy() {
                map.remove(session_id);
            }
        }
    }

    pub fn get_or_open_session<'a>(
        self: &'a Arc<Self>,
        session_id: &'a str,
        plugin_agent_id: Option<String>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Arc<ActiveSessionHandle>, HarnessError>>
                + Send
                + 'a,
        >,
    > {
        self.get_or_open_session_with_approval(session_id, plugin_agent_id, None)
    }

    pub fn get_or_open_session_with_approval<'a>(
        self: &'a Arc<Self>,
        session_id: &'a str,
        plugin_agent_id: Option<String>,
        approval_mode_override: Option<harness_core::ApprovalMode>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Arc<ActiveSessionHandle>, HarnessError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let map = self.sessions.lock().await;
            if let Some(handle) = map.get(session_id) {
                return Ok(handle.clone());
            }
            // Release the sessions map before the (seconds-long) runtime preparation below:
            // holding it across `prepare` blocked every other session open, interrupt, and
            // eviction in the process. The insert at the end re-checks under the lock, so a
            // racing opener wins and this prepared runtime is simply dropped.
            drop(map);

            let resolved_agent_id = match &plugin_agent_id {
                Some(id) => Some(id.clone()),
                None => self.session_agents.read().await.get(session_id).cloned(),
            };
            let agent_entry = if let Some(agent_id) = &resolved_agent_id {
                self.plugin_manager
                    .sidebar_agents()
                    .into_iter()
                    .find(|a| a.id == *agent_id)
            } else {
                None
            };

            let mut cfg_snapshot = self.config.read().await.clone();
            if let Some(ws) = self.session_workspaces.read().await.get(session_id).cloned() {
                cfg_snapshot.paths.workspace_root = ws;
            }
            harness_providers::WarmPool::global()
                .set_session_cwd(session_id, cfg_snapshot.paths.workspace_root.clone());
            let mut explicit_model = false;
            // Team sessions (`team_<team>_<member>`) bind here, once, on normal
            // open: persona/behavior/team tools/model/effort come from the
            // manifest. No separate spawner — every host reuses this path.
            let team_binding = team_binding_for_session(session_id);
            if let Some(ref binding) = team_binding {
                if let Some(ref prov) = binding.member.provider {
                    if !prov.trim().is_empty() {
                        cfg_snapshot.model.provider = prov.clone();
                        explicit_model = true;
                    }
                }
                if let Some(ref model) = binding.member.model {
                    if !model.trim().is_empty() {
                        cfg_snapshot.model.default = model.clone();
                        explicit_model = true;
                    }
                }
            }
            let active_profile_name = self.session_profiles.read().await.get(session_id).cloned();
            if let Some(ref pname) = active_profile_name {
                if pname != DEFAULT_PROFILE {
                    let prev_provider = cfg_snapshot.model.provider.clone();
                    let prev_model = cfg_snapshot.model.default.clone();
                    match load_profile(pname, &cfg_snapshot.paths.profiles_dir) {
                        Ok(prof) => {
                            if let Err(err) =
                                apply_profile_prompt_and_overrides(&mut cfg_snapshot, &prof)
                            {
                                tracing::warn!("failed to apply profile '{}': {}", pname, err);
                            } else if cfg_snapshot.model.provider != prev_provider
                                || cfg_snapshot.model.default != prev_model
                            {
                                explicit_model = true;
                            }
                        }
                        Err(err) => {
                            tracing::warn!("automation profile '{}' not found: {}", pname, err);
                        }
                    }
                }
            }

            let skills_dir = cfg_snapshot.paths.skills_dir.clone();
            let ws_skills_dir = cfg_snapshot.paths.workspace_root.join(".harness/skills");
            let scheduler_svc = self.scheduler.clone();
            let plugin_mgr = self.plugin_manager.clone();
            let cfg_for_profiles = cfg_snapshot.clone();
            let sid_for_tools = session_id.to_string();
            let agent_tool_filter: Option<Vec<String>> = agent_entry
                .as_ref()
                .filter(|a| !a.registered_tools.is_empty())
                .map(|a| a.registered_tools.clone());
            let team_binding_for_tools = team_binding.clone();
            let team_wake_state: Option<Weak<WebState>> =
                team_binding.as_ref().map(|_| Arc::downgrade(self));
            let browser_tool_state = Arc::downgrade(self);
            let extra_tools: Option<ExtraToolRegistrar> = Some(Arc::new(move |registry| {
                let skills_dir = skills_dir.clone();
                let ws_skills_dir = ws_skills_dir.clone();
                let scheduler_svc = scheduler_svc.clone();
                let plugin_mgr = plugin_mgr.clone();
                let cfg_for_profiles = cfg_for_profiles.clone();
                let sid_for_tools = sid_for_tools.clone();
                let agent_tool_filter = agent_tool_filter.clone();
                let team_binding_for_tools = team_binding_for_tools.clone();
                let team_wake_state = team_wake_state.clone();
                let browser_tool_state = browser_tool_state.clone();
                Box::pin(async move {
                    let mut all_skills = Vec::new();
                    if let Ok(skills) = SkillLoader::load_skills_from_dir(&skills_dir) {
                        all_skills.extend(skills);
                    }
                    if ws_skills_dir.exists() {
                        if let Ok(skills) = SkillLoader::load_skills_from_dir(&ws_skills_dir) {
                            all_skills.extend(skills);
                        }
                    }
                    if !all_skills
                        .iter()
                        .any(|s| harness_plugins::names_match(&s.name, AUTOMATION_SKILL_NAME))
                    {
                        all_skills.push(automation_skill());
                    }
                    if !all_skills
                        .iter()
                        .any(|s| harness_plugins::names_match(&s.name, PLUGIN_SKILL_NAME))
                    {
                        all_skills.push(plugin_skill());
                    }
                    if !all_skills
                        .iter()
                        .any(|s| harness_plugins::names_match(&s.name, GITHUB_SKILL_NAME))
                    {
                        all_skills.push(github_skill());
                    }
                    if !all_skills.is_empty() {
                        let skills_arc = Arc::new(all_skills);
                        registry
                            .register(Arc::new(SkillViewTool::new(skills_arc.clone())))
                            .await?;
                        registry
                            .register(Arc::new(SkillsListTool::new(skills_arc)))
                            .await?;
                    }
                    let reg_dyn: Arc<dyn ToolRegistry> = registry.clone();
                    register_schedule_tools_with_service(
                        &reg_dyn,
                        scheduler_svc,
                        Some(sid_for_tools.clone()),
                        true,
                    )
                    .await?;
                    registry
                        .register(Arc::new(crate::browser::tool::BrowserTool::new(
                            browser_tool_state,
                            sid_for_tools,
                        )))
                        .await?;
                    register_profile_tools(&reg_dyn, &cfg_for_profiles, true).await?;
                    if let (Some(binding), Some(weak)) =
                        (team_binding_for_tools.clone(), team_wake_state.clone())
                    {
                        let wake_state = weak;
                        let wake: harness_core::tools::TeamWakeCallback =
                            std::sync::Arc::new(move |manifest, msg| {
                                if let Some(state) = wake_state.upgrade() {
                                    state.wake_team_recipients(manifest, msg);
                                }
                            });
                        register_team_tools_with_wake(
                            &reg_dyn,
                            binding.manifest.clone(),
                            binding.member.name.clone(),
                            binding.member.is_orchestrator,
                            Some(wake),
                        )
                        .await?;
                    }
                    register_plugin_tools(&reg_dyn, plugin_mgr.clone()).await?;
                    for tool in plugin_mgr.registered_tools() {
                        if let Some(allowed) = &agent_tool_filter {
                            if !allowed.iter().any(|n| n == tool.name()) {
                                continue;
                            }
                        }
                        if registry.get(tool.name()).await.is_none() {
                            registry.register(tool).await?;
                        }
                    }
                    Ok(())
                })
            }));

            let shared_subagent_registry = {
                let mut sub_map = self
                    .session_subagents
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                sub_map.entry(session_id.to_string()).or_default().clone()
            };

            let (is_team_worker, team_context, profile_persona, profile_behavior) =
                match &team_binding {
                    Some(binding) => (
                        !binding.member.is_orchestrator,
                        Some(binding.team_context.clone()),
                        Some(binding.persona.clone()),
                        Some(binding.behavior.clone()),
                    ),
                    None => (false, None, None, None),
                };
            let options = AppSessionOptions {
                interactive: true,
                explicit_model,
                system_prompt_prefix: agent_entry.as_ref().map(|a| a.system_prompt.clone()),
                extra_tools,
                approval_mode_override,
                shared_store: Some(self.store.clone()),
                shared_subagent_registry: Some(shared_subagent_registry),
                command_bans: Some(self.session_command_bans(session_id)),
                is_team_worker,
                team_context,
                profile_persona,
                profile_behavior,
            };

            let event_tx = self.event_tx.clone();
            let sid = session_id.to_string();
            let plugin_mgr_for_obs = self.plugin_manager.clone();
            let state_weak = Arc::downgrade(self);
            let observer: harness_core::AgentObserver = Arc::new(move |event| {
                let app_evt = from_agent_event(&sid, event);
                if let AppEvent::ToolExecuted {
                    session_id: ref esid,
                    ref name,
                    ref output,
                    ..
                } = app_evt
                {
                    if plugin_mgr_for_obs.has_runtime_plugins() {
                        let pm = plugin_mgr_for_obs.clone();
                        let payload = serde_json::json!({
                            "sessionId": esid,
                            "name": name,
                            "output": output,
                        });
                        tokio::spawn(async move {
                            pm.dispatch_event("tool_executed", payload).await;
                        });
                    }
                }
                if let Some(ws) = state_weak.upgrade() {
                    ws.emit_event(app_evt);
                } else {
                    let _ = event_tx.send(app_evt);
                }
            });

            let mut runtime = AppRuntime::prepare(
                cfg_snapshot,
                self.cred_manager.clone(),
                self.discovery.clone(),
                SessionSelection::Resume(session_id.to_string()),
                options,
                Some(observer),
            )
            .await?;

            // Forward delegated subagent events onto the WebSocket stream
            {
                let sub_tx = self.event_tx.clone();
                let sub_sid = session_id.to_string();
                let sub_state_weak = Arc::downgrade(self);
                runtime
                    .delegate_tool
                    .set_event_notifier(Arc::new(move |evt| {
                        let app_evt = from_subagent_event(&sub_sid, evt);
                        if let Some(ws) = sub_state_weak.upgrade() {
                            ws.emit_event(app_evt);
                        } else {
                            let _ = sub_tx.send(app_evt);
                        }
                    }));
            }

            // Extract `job_rx` and `delegate_tool` here before `runtime` is moved into `handle`,
            // then wire both completion listeners right after `handle` is constructed so they
            // hold a `Weak<ActiveSessionHandle>`.
            let mut job_rx = std::mem::replace(
                &mut runtime.channels.job_rx,
                tokio::sync::mpsc::unbounded_channel().1,
            );
            let delegate_tool = runtime.delegate_tool.clone();

            let pending_approvals = Arc::new(Mutex::new(HashMap::new()));
            let pending_clarifies = Arc::new(Mutex::new(HashMap::new()));
            let pending_sudos = Arc::new(Mutex::new(HashMap::new()));

            // Spawn background task for approval requests
            let mut approval_rx = std::mem::replace(
                &mut runtime.channels.approval_rx,
                tokio::sync::mpsc::unbounded_channel().1,
            );
            let app_map = pending_approvals.clone();
            let evt_tx = self.event_tx.clone();
            let s_id = session_id.to_string();
            tokio::spawn(async move {
                while let Some((req, reply_tx)) = approval_rx.recv().await {
                    let req_id = uuid::Uuid::new_v4().to_string();
                    app_map.lock().await.insert(req_id.clone(), reply_tx);
                    let _ = evt_tx.send(AppEvent::ApprovalRequested {
                        request_id: req_id,
                        session_id: s_id.clone(),
                        request: req,
                    });
                }
            });

            // Spawn background task for clarify requests
            let mut clarify_rx = std::mem::replace(
                &mut runtime.channels.clarify_rx,
                tokio::sync::mpsc::unbounded_channel().1,
            );
            let clar_map = pending_clarifies.clone();
            let evt_tx = self.event_tx.clone();
            let s_id = session_id.to_string();
            tokio::spawn(async move {
                while let Some((req, reply_tx)) = clarify_rx.recv().await {
                    let req_id = uuid::Uuid::new_v4().to_string();
                    clar_map.lock().await.insert(req_id.clone(), reply_tx);
                    let _ = evt_tx.send(AppEvent::ClarifyRequested {
                        request_id: req_id,
                        session_id: s_id.clone(),
                        request: req,
                    });
                }
            });

            // Spawn background task for sudo password requests. Without this drain the
            // runtime's oneshot is never answered and a `sudo` command in a web session
            // hangs until the turn is interrupted.
            let mut sudo_rx = std::mem::replace(
                &mut runtime.channels.sudo_rx,
                tokio::sync::mpsc::unbounded_channel().1,
            );
            let sudo_map = pending_sudos.clone();
            let evt_tx = self.event_tx.clone();
            let s_id = session_id.to_string();
            tokio::spawn(async move {
                while let Some((command, reply_tx)) = sudo_rx.recv().await {
                    let req_id = uuid::Uuid::new_v4().to_string();
                    sudo_map.lock().await.insert(req_id.clone(), reply_tx);
                    let _ = evt_tx.send(AppEvent::SudoRequested {
                        request_id: req_id,
                        session_id: s_id.clone(),
                        command,
                    });
                }
            });

            let bg_queue_ref = runtime.bg_queue.clone();
            let steer_handle_ref = runtime.steer_handle.clone();

            let handle = Arc::new(ActiveSessionHandle {
                runtime: Arc::new(Mutex::new(runtime)),
                turn_running: Arc::new(AtomicBool::new(false)),
                pending_continue: Arc::new(AtomicBool::new(false)),
                compacting: Arc::new(AtomicBool::new(false)),
                active_cancel: std::sync::Mutex::new(None),
                pending_approvals,
                pending_clarifies,
                pending_sudos,
                queued_messages: Arc::new(Mutex::new(VecDeque::new())),
                active_goal: Arc::new(Mutex::new(None)),
                delegate_tool: delegate_tool.clone(),
                bg_queue: bg_queue_ref,
                steer_handle: steer_handle_ref,
            });

            {
                let mut map = self.sessions.lock().await;
                if let Some(existing) = map.get(session_id) {
                    return Ok(existing.clone());
                }
                map.insert(session_id.to_string(), handle.clone());
            }

            // Forward background job completions onto the WebSocket stream and wake the owning session.
            {
                let job_state = Arc::downgrade(self);
                let job_tx = self.event_tx.clone();
                let job_sid = session_id.to_string();
                let job_store = self.store.clone();
                let job_handle = Arc::downgrade(&handle);
                tokio::spawn(async move {
                    // Exactly-once, coalesced completion delivery:
                    // - A job's output is claimed exactly once, by whichever path
                    //   delivers first: the model's wait/poll retrieval or this
                    //   notifier. If wait/poll won, this forwarder stays silent
                    //   (no persisted notice, no steer, no wake) — the model
                    //   already has the output in its tool result.
                    // - If this notifier wins, history gets ONE short pointer
                    //   notice per burst (never the output tail); the full output
                    //   stays in the job log for deliberate retrieval. The old
                    //   behavior persisted the tail AND steered the same tail
                    //   into the turn, so every backgrounded command's output
                    //   entered the context twice and stayed there.
                    // - Completions arriving in a burst are drained for 150ms
                    //   and delivered as a single notice/wake, not N steers.
                    let mut spill: VecDeque<harness_core::tasks::JobCompletion> = VecDeque::new();
                    loop {
                        let first = match spill.pop_front() {
                            Some(c) => c,
                            None => match job_rx.recv().await {
                                Some(c) => c,
                                None => break,
                            },
                        };
                        let owner = first.session_id.clone().unwrap_or_else(|| job_sid.clone());
                        let mut batch = vec![first];
                        while batch.len() < 32 {
                            let next = match spill.pop_front() {
                                Some(c) => Some(c),
                                None => {
                                    let next: Option<harness_core::tasks::JobCompletion> =
                                        tokio::time::timeout(
                                            std::time::Duration::from_millis(150),
                                            job_rx.recv(),
                                        )
                                        .await
                                        .ok()
                                        .unwrap_or_default();
                                    next
                                }
                            };
                            match next {
                                Some(c) => {
                                    let c_owner =
                                        c.session_id.clone().unwrap_or_else(|| job_sid.clone());
                                    if c_owner == owner {
                                        batch.push(c);
                                    } else {
                                        spill.push_back(c);
                                        break;
                                    }
                                }
                                None => break,
                            }
                        }

                        // Upgrade before any await below: the finished jobs no
                        // longer read as busy, so an idle sweep can evict the
                        // session handle while delivery is in flight — upgrading
                        // afterwards would silently skip the wake. Holding the
                        // Arc keeps the session resident.
                        let job_target = if owner == job_sid {
                            job_handle.upgrade()
                        } else {
                            None
                        };
                        // Reopen if an idle sweep evicted the handle before
                        // `job_rx.recv()` ran or if the job belonged to another
                        // session.
                        let resolved_target = if let Some(h) = job_target {
                            Some(h)
                        } else if let Some(ws) = job_state.upgrade() {
                            ws.get_or_open_session(&owner, None).await.ok()
                        } else {
                            None
                        };

                        // Claim delivery per job and collect ONE pointer notice
                        // for the claimed ones. UI job events only fire for jobs
                        // nobody has already delivered (claimed foreground runs
                        // stay silent — the chat already shows their tool card).
                        let (queue, daemon_ids) = match &resolved_target {
                            Some(h) => {
                                let rt = h.runtime.lock().await;
                                let daemon_ids: std::collections::HashSet<String> = rt
                                    .bg_queue
                                    .list()
                                    .into_iter()
                                    .filter(|j| j.is_daemon)
                                    .map(|j| j.id)
                                    .collect();
                                (Some(rt.bg_queue.clone()), daemon_ids)
                            }
                            None => (None, std::collections::HashSet::new()),
                        };
                        let mut notice_lines: Vec<String> = Vec::new();
                        let mut wake_ids: Vec<String> = Vec::new();
                        for comp in &batch {
                            let claimed = match &queue {
                                Some(q) => q.claim_completion_delivery(&comp.id),
                                None => true,
                            };
                            if !claimed {
                                continue;
                            }
                            let _ = job_tx.send(AppEvent::JobCompleted {
                                session_id: owner.clone(),
                                job_id: comp.id.clone(),
                                command: comp.command.clone(),
                                status: comp.status.clone(),
                                elapsed_secs: comp.elapsed_secs,
                            });
                            notice_lines.push(format!(
                                "- {} ({}, {}s, log: {}): {}",
                                comp.id,
                                comp.status,
                                comp.elapsed_secs,
                                comp.log_path,
                                comp.command
                            ));
                            if !daemon_ids.contains(&comp.id) && comp.status != "killed" {
                                wake_ids.push(comp.id.clone());
                            }
                        }

                        if !notice_lines.is_empty() {
                            let sys_text = format!(
                                "[background job finished]\n\
                                 Background job(s) finished:\n\
                                 {}\n\
                                 Full output is in the job log(s); read a log only if its output is needed. Jobs already retrieved via wait/poll are not repeated.",
                                notice_lines.join("\n")
                            );
                            if let Err(err) = job_store
                                .append(&owner, &harness_core::Message::system(sys_text), false)
                                .await
                            {
                                tracing::warn!("failed to record background job completion: {err}");
                            }
                        }

                        if !wake_ids.is_empty() {
                            if let Some(target_handle) = resolved_target {
                                let ids = wake_ids.join(", ");
                                let resume_prompt = format!(
                                    "[background job finished]\n\
                                     Background shell job(s) finished: {ids}.\n\
                                     Their status and log paths are in the completion notice above; read a log only if you need its output, then continue the task: report what happened, or take the next step the result calls for. Do not repeat work that already finished."
                                );
                                let steer_prompt = format!(
                                    "[background job finished] Background shell job(s) finished: {ids}. Status/log paths are in the completion notice in this conversation; read a job log only if its output is needed."
                                );
                                wake_session_from_background(
                                    Some(job_state.clone()),
                                    job_tx.clone(),
                                    target_handle,
                                    owner,
                                    resume_prompt,
                                    steer_prompt,
                                )
                                .await;
                            }
                        }
                    }
                });
            }

            // Forward background delegated subagent completions into the owning session's store
            // and wake (or steer) the parent session so it can report back automatically.
            // Registering this notifier is what stops the core's own steer notice: the core
            // pushes `[SUBAGENT NOTIFICATION]` only when no completion notifier is registered,
            // because a host notifier owns delivery (here: store + wake/steer exactly once).
            // Clearing the fallback steer handle is kept as a second belt on the same braces.
            delegate_tool.clear_steer_handle();
            {
                let sub_state = Arc::downgrade(self);
                let sub_tx = self.event_tx.clone();
                let sub_sid = session_id.to_string();
                let sub_store = self.store.clone();
                let sub_handle = Arc::downgrade(&handle);
                delegate_tool.set_notifier(Arc::new(move |record| {
                let record = record.clone();
                let sub_state = sub_state.clone();
                let sub_tx = sub_tx.clone();
                let sub_sid = sub_sid.clone();
                let sub_store = sub_store.clone();
                let owner = record
                    .parent_session
                    .clone()
                    .unwrap_or_else(|| sub_sid.clone());
                // Upgrade synchronously before `tokio::spawn`: the last subagent is already
                // marked Completed, so an idle sweep before the spawned task's first poll
                // would otherwise drop the handle and silently strand the wakeup.
                let sync_target = if owner == sub_sid {
                    sub_handle.upgrade()
                } else {
                    None
                };
                tokio::spawn(async move {
                    let (status_label, body) = match &record.status {
                        harness_core::tools::delegate::SubagentStatus::Completed {
                            reply, ..
                        } => {
                            let text = reply.trim();
                            (
                                "completed",
                                if text.is_empty() {
                                    "(no output)".to_string()
                                } else {
                                    text.to_string()
                                },
                            )
                        }
                        harness_core::tools::delegate::SubagentStatus::Failed {
                            error, ..
                        } => ("failed", error.clone()),
                        harness_core::tools::delegate::SubagentStatus::Running => {
                            ("finished", String::new())
                        }
                        harness_core::tools::delegate::SubagentStatus::Paused { .. } => {
                            ("paused", String::new())
                        }
                    };
                    let sys_text = format!(
                        "[background subagent finished]\n\
                         Subagent {} {}: {}\n\
                         \n\
                         Result:\n{}",
                        record.id, status_label, record.goal, body
                    );
                    if let Err(err) = sub_store
                        .append(&owner, &harness_core::Message::system(&sys_text), false)
                        .await
                    {
                        tracing::warn!("failed to record background subagent completion: {err}");
                    }

                    // If an idle sweep evicted the handle in the narrow window between
                    // `tasks.insert` and `cb(&record)` (or `owner` is another session),
                    // re-open the owning session so the completion still wakes it.
                    let resolved_target = if let Some(h) = sync_target {
                        Some(h)
                    } else if let Some(ws) = sub_state.upgrade() {
                        ws.get_or_open_session(&owner, None).await.ok()
                    } else {
                        None
                    };

                    if let Some(target_handle) = resolved_target {
                        let resume_prompt = format!(
                            "[background subagent finished]\n\
                             Subagent {} {} ({}). Read its result above, then report back \
                             to the user or take the next step the result calls for. Do not repeat work that already finished.",
                            record.id, status_label, record.goal
                        );
                        wake_session_from_background(
                            Some(sub_state),
                            sub_tx,
                            target_handle,
                            owner,
                            resume_prompt,
                            sys_text,
                        )
                        .await;
                    }
                });
            }));
            }
            if let Some(agent_id) = plugin_agent_id {
                self.session_agents
                    .write()
                    .await
                    .insert(session_id.to_string(), agent_id);
            }

            let pm = self.plugin_manager.clone();
            let sid_evt = session_id.to_string();
            tokio::spawn(async move {
                pm.dispatch_event(
                    "session_started",
                    serde_json::json!({ "sessionId": sid_evt }),
                )
                .await;
            });

            Ok(handle)
        })
    }

    /// Resolve or create the target session ID for a scheduled automation run.
    pub async fn resolve_schedule_session(&self, task: &ScheduleTask) -> Result<String, String> {
        match &task.delivery_target {
            DeliveryTarget::ExistingSession { session_id } if !session_id.trim().is_empty() => {
                Ok(session_id.clone())
            }
            DeliveryTarget::SingleNewSession {
                session_id: Some(sid),
            } if !sid.trim().is_empty() => Ok(sid.clone()),
            _ => {
                let sid = create_store_session(&self.store)
                    .await
                    .map_err(|e| format!("failed to create automation session: {e}"))?;
                let title = format!("⚡ {}", task.name);
                let _ = self.store.set_name(&sid, &title).await;
                Ok(sid)
            }
        }
    }

    /// Execute a single scheduled task inside `session_id` and return a `DeliveryReceipt`.
    pub async fn execute_schedule_in_session(
        self: &Arc<Self>,
        task: &ScheduleTask,
        session_id: String,
    ) -> Result<DeliveryReceipt, String> {
        self.execute_schedule_in_session_cancellable(task, session_id, CancellationToken::new())
            .await
    }

    /// Execute a single scheduled task inside `session_id` with an external cancellation token
    /// (allowing pause/delete actions to wake sleeping continuous automations immediately).
    pub async fn execute_schedule_in_session_cancellable(
        self: &Arc<Self>,
        task: &ScheduleTask,
        session_id: String,
        cancel: CancellationToken,
    ) -> Result<DeliveryReceipt, String> {
        if let Some(ref prof) = task.profile {
            let mut map = self.session_profiles.write().await;
            let changed = map.get(&session_id).map(|s| s != prof).unwrap_or(true);
            map.insert(session_id.clone(), prof.clone());
            drop(map);
            if changed {
                self.drop_session_if_idle(&session_id).await;
            }
        }

        let desired_approval = if task.require_approval {
            harness_core::ApprovalMode::Ask
        } else {
            harness_core::ApprovalMode::Allow
        };
        let handle = self
            .get_or_open_session_with_approval(&session_id, None, Some(desired_approval))
            .await
            .map_err(|e| format!("failed to open automation session: {e}"))?;

        *handle
            .active_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cancel.clone());
        handle.turn_running.store(true, Ordering::SeqCst);

        let effective_prompt = build_schedule_execution_prompt(task);

        self.emit_event(AppEvent::TurnStarted {
            session_id: session_id.clone(),
            query: effective_prompt.clone(),
        });
        let started = std::time::Instant::now();
        let plugin_gen_before = self.plugin_manager.generation();

        let is_existing_target =
            matches!(task.delivery_target, DeliveryTarget::ExistingSession { .. });
        let (result, provider, model) = {
            // Clone the agent/runtimes handles out and drop the runtime guard before the
            // turn: holding it across `run_turn` stalled every other endpoint for this
            // session for the whole turn.
            let (agent, allow_all, approval_policy, config_approval, provider, model) = {
                let rt = handle.runtime.lock().await;
                (
                    rt.agent.clone(),
                    rt.allow_all_session.clone(),
                    rt.approval_policy.clone(),
                    rt.config.tools.approval,
                    rt.current_provider.clone(),
                    rt.current_model.clone(),
                )
            };
            // Automations borrow the approvals axis only (never the working
            // mode): save the session policy, apply the task's, restore after.
            let prev_policy = harness_core::approval_policy_of(&approval_policy);
            harness_core::set_approvals_enabled(
                &approval_policy,
                &allow_all,
                config_approval,
                task.require_approval,
            );
            // Continuous automations run as one persistent turn: arm the
            // agent's controls so a plain answer does not end the cycle
            // while work remains. The turn ends on completion tags, a
            // bound, or cancel; the scheduler then re-arms only after the
            // cooldown (a yield, not a bare continue). Cleared below.
            let persistent_armed =
                task.execution_mode == harness_scheduler::ExecutionMode::Continuous;
            if persistent_armed {
                let controls =
                    harness_core::PersistentControls::new(task.instruction.clone(), None, 0, 3, 3);
                agent.lock().await.set_persistent(Some(controls));
            }
            let res = {
                let ag = agent.lock().await;
                ag.run_turn(&effective_prompt, cancel).await
            };
            if persistent_armed {
                agent.lock().await.set_persistent(None);
            }
            if is_existing_target {
                *approval_policy.lock().unwrap_or_else(|e| e.into_inner()) = prev_policy;
                allow_all.store(prev_policy.is_allow_all(config_approval), Ordering::SeqCst);
            }
            (res, provider, model)
        };

        handle.turn_running.store(false, Ordering::SeqCst);
        if self.plugin_manager.generation() != plugin_gen_before {
            self.sync_plugins_after_change().await;
        }
        let elapsed = started.elapsed().as_millis() as u64;

        match result {
            Ok(turn_outcome) => {
                {
                    let rt = handle.runtime.lock().await;
                    rt.usage
                        .record_chat(&provider, &model, Some(&session_id), &turn_outcome)
                        .await;
                }
                let usage = turn_outcome.usage;
                let handoff = turn_outcome.handoff.clone();
                let summary_raw = turn_outcome.reply.trim();
                let summary: String = summary_raw.chars().take(280).collect();
                self.emit_event(AppEvent::TurnFinished {
                    session_id: session_id.clone(),
                    reply: turn_outcome.reply,
                    duration_ms: elapsed,
                    prompt_tokens: usage.as_ref().map(|u| u.prompt_tokens).unwrap_or(0),
                    completion_tokens: usage.as_ref().map(|u| u.completion_tokens).unwrap_or(0),
                    cached_tokens: usage.as_ref().map(|u| u.cached_tokens).unwrap_or(0),
                    model_calls: turn_outcome.model_calls,
                    model_retries: turn_outcome.model_retries,
                    handoff,
                    replayed: turn_outcome.replayed.as_ref().map(|r| r.replayed as u64),
                });
                Ok(DeliveryReceipt {
                    delivered_at: Utc::now(),
                    session_id,
                    status: "delivered".to_string(),
                    summary: if summary.is_empty() {
                        "Completed with no text output.".to_string()
                    } else {
                        summary
                    },
                })
            }
            Err(err) => {
                let err_str = err.to_string();
                self.emit_event(AppEvent::TurnFailed {
                    session_id: session_id.clone(),
                    error: err_str.clone(),
                });
                Ok(DeliveryReceipt {
                    delivered_at: Utc::now(),
                    session_id,
                    status: "failed".to_string(),
                    summary: err_str,
                })
            }
        }
    }

    /// Build the cancellable background delivery handler consumed by `SchedulerService::spawn_loop_cancellable`.
    pub fn cancellable_schedule_delivery_handler(self: &Arc<Self>) -> CancellableDeliveryHandler {
        let state = Arc::clone(self);
        Arc::new(move |task: ScheduleTask, cancel: CancellationToken| {
            let state = Arc::clone(&state);
            Box::pin(async move {
                let session_id = state.resolve_schedule_session(&task).await?;
                state
                    .execute_schedule_in_session_cancellable(&task, session_id, cancel)
                    .await
            })
        })
    }
}

fn build_schedule_execution_prompt(task: &ScheduleTask) -> String {
    let has_meta = task.execution_mode == ExecutionMode::Continuous
        || task.profile.is_some()
        || task.active_window.is_some()
        || task.trigger_logic.is_some();
    if !has_meta {
        return task.instruction.clone();
    }

    let mut lines = vec![format!(
        "[Automation Context: '{}' (id: {})]",
        task.name, task.id
    )];
    if let Some(ref prof) = task.profile {
        lines.push(format!("- Profile: {prof}"));
    }
    if task.execution_mode == ExecutionMode::Continuous {
        lines.push(
            "- Execution Mode: CONTINUOUS (persistent worker). Stay inside this turn: call `sleep(seconds, reason)` to wait and `send_message` to report progress — a plain answer does not end the turn while authorized work remains. The turn ends only when the objective is verified (`<goal_complete>`), blocked (`<goal_blocked: reason>`), a bound is reached, or the task is paused/cancelled; only then does the scheduler resume you after the cooldown. You may also call `schedule_edit` to pause or tune this task if stopping criteria are met.".to_string(),
        );
    }
    if let Some(ref win) = task.active_window {
        lines.push(format!(
            "- Targeted Working Window: {win} (local device time unless UTC is specified). Do not perform new work cycles outside this window."
        ));
    }
    if let Some(ref logic) = task.trigger_logic {
        lines.push(format!("- Trigger & Stop Logic: {logic}"));
    }
    lines.push(String::new());
    lines.push(task.instruction.clone());
    lines.join("\n")
}

/// Drain the next follow-up prompt from `queued_messages`, any leftover
/// entries in `steer_handle`, or any unconsumed `interrupt_handle` redirect
/// that arrived right as a turn was ending.
pub(crate) async fn pop_next_turn_prompt(handle: &ActiveSessionHandle) -> Option<String> {
    // `auto` unconfigured: queued/steered text stays parked until the setup flow
    // configures the decider, so a finished turn cannot leak past the send gate.
    {
        let rt = handle.runtime.lock().await;
        if rt.approval_level() == harness_core::ApprovalLevel::Auto && !rt.auto_decider_ready() {
            return None;
        }
    }
    if let Some(msg) = handle.queued_messages.lock().await.pop_front() {
        return Some(msg);
    }
    let steers: Vec<String> = {
        let mut sq = handle
            .steer_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        sq.drain(..).collect()
    };
    if !steers.is_empty() {
        return Some(steers.join("\n\n"));
    }
    let leftover = {
        let rt = handle.runtime.lock().await;
        rt.interrupt_handle.take_leftover()
    };
    if leftover.is_empty() {
        None
    } else {
        Some(leftover.join("\n\n"))
    }
}

/// Move everything still waiting after a hard cancel — held redirect lines in the
/// runtime's interrupt handle, queued messages and unconsumed steers — into the
/// follow-up queue so the next turn sends it instead of swallowing it.
///
/// The core turn loop deliberately leaves the interrupt and steer channels intact
/// when a cancel lands (see `conclude_turn` in harness-core): the caller owns
/// whatever they hold. This is the web route's half of that contract — the local
/// TUI requeues held lines in `cancel_running_turn` on the same cancel, and the
/// web route clearing them instead is what made Esc drop the user's message.
///
/// Delivered steers are the exception: `deliver_pending_steers` already drained
/// `steer_handle` and appended the out-of-band row to the transcript before the
/// cancel landed, so anything a steer delivered is in the stored history and a
/// `/continue` (or the next prompt's replay) already carries it. Re-sending the
/// same steer text as a fresh prompt is the doubled user message users saw
/// after Esc mid-steer. The transcript is the source of truth here: drop any
/// *steer-channel* text that is already stored verbatim (or inside its
/// out-of-band envelope) instead of re-queueing it.
///
/// The interrupt channel is different: a normal message typed mid-turn goes
/// through it as a redirect, and `deliver_interrupted_reply` /
/// `conclude_turn` store it and then loop back for another model call. If
/// Esc lands in that gap — the message is stored, no model call has acted
/// on it yet, and this function reports nothing waiting — the cancelled
/// turn ends with the user's message unanswered. Dropping the held copy as
/// a "duplicate" is exactly that loss. So held redirects are kept
/// verbatim in the follow-up queue: when the text is already stored the
/// loop relaunches it, and the replayed first request carries the stored
/// row plus this prompt, so the model acts on the message instead of it
/// sitting in history. (The steer channel never has that gap: a delivered
/// steer is consumed only where the loop immediately asks the model again,
/// and the cancel check runs before that delivery.)
pub(crate) async fn preserve_pending_for_cancel(handle: &ActiveSessionHandle) {
    let held = {
        let rt = handle.runtime.lock().await;
        rt.interrupt_handle.take_leftover()
    };
    if !held.is_empty() {
        handle.queued_messages.lock().await.extend(held);
    }
    // Delivered steers were drained from `steer_handle` by the turn loop and
    // appended to the transcript; `pop_next_turn_prompt` would otherwise
    // re-send any steer that raced the drain as a brand-new prompt. Drop
    // steer entries already present in the stored transcript.
    let delivered: Vec<String> = {
        let mut sq = handle
            .steer_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        sq.drain(..).collect()
    };
    if !delivered.is_empty() {
        let stored = delivered_texts_already_stored(handle, &delivered).await;
        let mut rest: Vec<String> = delivered
            .into_iter()
            .zip(stored)
            .filter(|(_, already)| !*already)
            .map(|(text, _)| text)
            .collect();
        if !rest.is_empty() {
            let mut queue = handle.queued_messages.lock().await;
            for text in rest.drain(..) {
                queue.push_back(text);
            }
        }
    }
}

/// Whether each candidate text already appears in the session transcript
/// (verbatim, or wrapped in the out-of-band steer envelope the turn loop
/// stores). Used to stop a delivered steer from being sent twice.
async fn delivered_texts_already_stored(
    handle: &ActiveSessionHandle,
    candidates: &[String],
) -> Vec<bool> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let texts: Vec<String> = {
        let rt = handle.runtime.lock().await;
        // Stored transcript rows, newest first is fine: a just-delivered steer
        // is at (or near) the tail.
        match rt.store.replay_transcript(&rt.session_id, 64).await {
            Ok(outcome) => outcome
                .history
                .into_iter()
                .rev()
                .filter_map(|row| row.message.content)
                .collect(),
            Err(_) => Vec::new(),
        }
    };
    candidates
        .iter()
        .map(|candidate| {
            let needle = candidate.trim();
            if needle.is_empty() {
                return false;
            }
            texts.iter().any(|stored| stored.contains(needle))
        })
        .collect()
}

/// Wake an idle session with `resume_prompt`, or steer an already-running turn
/// immediately with `steer_prompt` so completions arrive at the time they finish
/// without queuing duplicate post-turn notifications.
async fn wake_session_from_background(
    web_state: Option<Weak<WebState>>,
    wake_tx: broadcast::Sender<AppEvent>,
    target_handle: Arc<ActiveSessionHandle>,
    wake_sid: String,
    resume_prompt: String,
    steer_prompt: String,
) {
    if target_handle
        .turn_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        {
            let mut sq = target_handle
                .steer_handle
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sq.push_back(steer_prompt);
        }
        // If the active turn finished right before we pushed to `steer_handle`,
        // try to claim the idle slot so the steering message is not stranded.
        if target_handle
            .turn_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let Some(drained) = pop_next_turn_prompt(&target_handle).await else {
            target_handle.turn_running.store(false, Ordering::SeqCst);
            return;
        };
        return spawn_wakeup_turn(web_state, wake_tx, target_handle, wake_sid, drained);
    }

    spawn_wakeup_turn(web_state, wake_tx, target_handle, wake_sid, resume_prompt);
}

fn emit_wakeup_event(
    web_state: Option<&Weak<WebState>>,
    wake_tx: &broadcast::Sender<AppEvent>,
    event: AppEvent,
) {
    if let Some(ws) = web_state.and_then(|w| w.upgrade()) {
        ws.emit_event(event);
    } else {
        let _ = wake_tx.send(event);
    }
}

fn spawn_wakeup_turn(
    web_state: Option<Weak<WebState>>,
    wake_tx: broadcast::Sender<AppEvent>,
    target_handle: Arc<ActiveSessionHandle>,
    wake_sid: String,
    initial_prompt: String,
) {
    tokio::spawn(async move {
        let mut next_prompt = Some(initial_prompt);
        while let Some(prompt) = next_prompt {
            let cancel = CancellationToken::new();
            *target_handle
                .active_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(cancel.clone());
            emit_wakeup_event(
                web_state.as_ref(),
                &wake_tx,
                AppEvent::TurnStarted {
                    session_id: wake_sid.clone(),
                    query: prompt.clone(),
                },
            );
            let started = std::time::Instant::now();
            let (agent, provider, model) = {
                let rt = target_handle.runtime.lock().await;
                (
                    rt.agent.clone(),
                    rt.current_provider.clone(),
                    rt.current_model.clone(),
                )
            };
            let res = {
                let ag = agent.lock().await;
                ag.run_turn(&prompt, cancel.clone()).await
            };
            let elapsed = started.elapsed().as_millis() as u64;
            match res {
                Ok(turn_outcome) => {
                    {
                        let rt = target_handle.runtime.lock().await;
                        rt.usage
                            .record_chat(&provider, &model, Some(&wake_sid), &turn_outcome)
                            .await;
                    }
                    let usage = turn_outcome.usage;
                    let handoff = turn_outcome.handoff.clone();
                    emit_wakeup_event(
                        web_state.as_ref(),
                        &wake_tx,
                        AppEvent::TurnFinished {
                            session_id: wake_sid.clone(),
                            reply: turn_outcome.reply,
                            duration_ms: elapsed,
                            prompt_tokens: usage.as_ref().map(|u| u.prompt_tokens).unwrap_or(0),
                            completion_tokens: usage
                                .as_ref()
                                .map(|u| u.completion_tokens)
                                .unwrap_or(0),
                            cached_tokens: usage.as_ref().map(|u| u.cached_tokens).unwrap_or(0),
                            model_calls: turn_outcome.model_calls,
                            model_retries: turn_outcome.model_retries,
                            handoff,
                            replayed: turn_outcome.replayed.as_ref().map(|r| r.replayed as u64),
                        },
                    );
                }
                Err(err) => {
                    emit_wakeup_event(
                        web_state.as_ref(),
                        &wake_tx,
                        AppEvent::TurnFailed {
                            session_id: wake_sid.clone(),
                            error: err.to_string(),
                        },
                    );
                }
            }
            next_prompt = if !cancel.is_cancelled() {
                pop_next_turn_prompt(&target_handle).await
            } else {
                target_handle.queued_messages.lock().await.clear();
                target_handle
                    .steer_handle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                None
            };
            if next_prompt.is_none() {
                target_handle.turn_running.store(false, Ordering::SeqCst);
                if !cancel.is_cancelled() {
                    if let Some(late) = pop_next_turn_prompt(&target_handle).await {
                        if target_handle
                            .turn_running
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            next_prompt = Some(late);
                        } else {
                            // Another runner claimed the turn and will drain it.
                            let mut q = target_handle.queued_messages.lock().await;
                            q.push_front(late);
                        }
                    }
                }
                // A `/continue` wake deferred during this turn (see
                // `send_message`): honor it here too, since a wakeup turn
                // can be the one that was running when it arrived.
                if next_prompt.is_none()
                    && target_handle.pending_continue.swap(false, Ordering::SeqCst)
                {
                    if target_handle
                        .turn_running
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        next_prompt = Some("/continue".to_string());
                    } else {
                        // Another runner claimed the slot; leave the wake
                        // pended for its own drain.
                        target_handle.pending_continue.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn emit_wakeup_event_records_active_turn_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("luna");
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let mut cfg = Config::default();
        cfg.paths.workspace_root = ws_dir;
        cfg.paths.sessions_db = data_dir.join("sessions.db");
        cfg.paths.credentials = data_dir.join("credentials.json");
        cfg.paths.models_cache = data_dir.join("models_cache.json");
        cfg.paths.skills_dir = data_dir.join("skills");
        cfg.paths.todos_dir = data_dir.join("todos");

        let state = WebState::new(
            cfg,
            "127.0.0.1".to_string(),
            Vec::new(),
            Some("tok".into()),
            false,
        )
        .await
        .unwrap();
        let weak = Arc::downgrade(&state);
        emit_wakeup_event(
            Some(&weak),
            &state.event_tx,
            AppEvent::TurnStarted {
                session_id: "s_wake".to_string(),
                query: "[background subagent finished]".to_string(),
            },
        );
        let snap = state.active_turn_snapshot("s_wake");
        assert!(snap.active);
        assert_eq!(snap.query, "[background subagent finished]");

        emit_wakeup_event(
            Some(&weak),
            &state.event_tx,
            AppEvent::TurnFinished {
                session_id: "s_wake".to_string(),
                reply: "done".to_string(),
                duration_ms: 10,
                prompt_tokens: 1,
                completion_tokens: 1,
                cached_tokens: 0,
                model_calls: 1,
                model_retries: 0,
                handoff: None,
                replayed: None,
            },
        );
        assert!(!state.active_turn_snapshot("s_wake").active);
    }

    #[tokio::test]
    async fn pop_next_turn_prompt_prioritizes_queue_then_steer_then_redirect_leftover() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("luna");
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let mut cfg = Config::default();
        cfg.paths.workspace_root = ws_dir;
        cfg.paths.sessions_db = data_dir.join("sessions.db");
        cfg.paths.credentials = data_dir.join("credentials.json");
        cfg.paths.models_cache = data_dir.join("models_cache.json");
        cfg.paths.skills_dir = data_dir.join("skills");
        cfg.paths.todos_dir = data_dir.join("todos");

        let state = WebState::new(
            cfg,
            "127.0.0.1".to_string(),
            Vec::new(),
            Some("tok".into()),
            false,
        )
        .await
        .unwrap();
        let handle = state.get_or_open_session("s_queue", None).await.unwrap();
        handle
            .queued_messages
            .lock()
            .await
            .push_back("from queue".to_string());
        handle
            .steer_handle
            .lock()
            .unwrap()
            .push_back("from steer".to_string());

        assert_eq!(
            pop_next_turn_prompt(&handle).await.as_deref(),
            Some("from queue")
        );
        assert_eq!(
            pop_next_turn_prompt(&handle).await.as_deref(),
            Some("from steer")
        );
        assert_eq!(pop_next_turn_prompt(&handle).await, None);
    }

    #[tokio::test]
    async fn preserve_pending_for_cancel_keeps_queued_and_steer_messages_for_the_next_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("luna");
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let mut cfg = Config::default();
        cfg.paths.workspace_root = ws_dir;
        cfg.paths.sessions_db = data_dir.join("sessions.db");
        cfg.paths.credentials = data_dir.join("credentials.json");
        cfg.paths.models_cache = data_dir.join("models_cache.json");
        cfg.paths.skills_dir = data_dir.join("skills");
        cfg.paths.todos_dir = data_dir.join("todos");

        let state = WebState::new(
            cfg,
            "127.0.0.1".to_string(),
            Vec::new(),
            Some("tok".into()),
            false,
        )
        .await
        .unwrap();
        let handle = state.get_or_open_session("s_preserve", None).await.unwrap();
        handle
            .queued_messages
            .lock()
            .await
            .push_back("from queue".to_string());
        handle
            .steer_handle
            .lock()
            .unwrap()
            .push_back("steer note".to_string());

        // A hard cancel keeps both instead of clearing them: the queued entry goes
        // out first, the steer behind it, and the follow-up turn launches with them
        // instead of the cancel swallowing what the user had already asked for.
        preserve_pending_for_cancel(&handle).await;
        assert_eq!(
            pop_next_turn_prompt(&handle).await.as_deref(),
            Some("from queue")
        );
        assert_eq!(
            pop_next_turn_prompt(&handle).await.as_deref(),
            Some("steer note")
        );
        assert_eq!(pop_next_turn_prompt(&handle).await, None);
    }

    #[tokio::test]
    async fn active_turn_snapshot_tracks_progress_and_survives_mid_turn_interrupt() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("luna");
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let mut cfg = Config::default();
        cfg.paths.workspace_root = ws_dir;
        cfg.paths.sessions_db = data_dir.join("sessions.db");
        cfg.paths.credentials = data_dir.join("credentials.json");
        cfg.paths.models_cache = data_dir.join("models_cache.json");
        cfg.paths.skills_dir = data_dir.join("skills");
        cfg.paths.todos_dir = data_dir.join("todos");

        let state = WebState::new(
            cfg,
            "127.0.0.1".to_string(),
            Vec::new(),
            Some("tok".into()),
            false,
        )
        .await
        .unwrap();

        state.emit_event(AppEvent::TurnStarted {
            session_id: "s_prog".to_string(),
            query: "inspect repo".to_string(),
        });
        state.emit_event(AppEvent::ReasoningDelta {
            session_id: "s_prog".to_string(),
            delta: "checking files".to_string(),
        });
        state.emit_event(AppEvent::ContentDelta {
            session_id: "s_prog".to_string(),
            delta: "Looking at your project.".to_string(),
        });
        state.emit_event(AppEvent::ToolExecuting {
            session_id: "s_prog".to_string(),
            name: "read_file".to_string(),
            arguments: serde_json::json!({"path": "Cargo.toml"}),
        });
        state.emit_event(AppEvent::ToolOutput {
            session_id: "s_prog".to_string(),
            name: "read_file".to_string(),
            chunk: "[workspace]".to_string(),
        });
        state.emit_event(AppEvent::ToolExecuted {
            session_id: "s_prog".to_string(),
            name: "read_file".to_string(),
            is_error: false,
            output: "[workspace]".to_string(),
            elapsed_secs: 0.0,
        });
        state.emit_event(AppEvent::ContentDelta {
            session_id: "s_prog".to_string(),
            delta: "Found workspace".to_string(),
        });

        let snap = state.active_turn_snapshot("s_prog");
        assert!(snap.active);
        assert_eq!(snap.query, "inspect repo");
        // The narration before the tool call was consumed at the `ToolExecuting`
        // boundary: only the post-tool segment stays live.
        assert_eq!(snap.reasoning, "");
        assert_eq!(snap.content, "Found workspace");
        assert_eq!(snap.tool_calls.len(), 1);
        assert!(snap.tool_calls[0].finished);
        assert_eq!(snap.tool_calls[0].output, "[workspace]");

        state.emit_event(AppEvent::Interrupted {
            session_id: "s_prog".to_string(),
            text: "focus on cli".to_string(),
            reasoning: String::new(),
            partial: String::new(),
        });
        let snap_after_interrupt = state.active_turn_snapshot("s_prog");
        assert!(snap_after_interrupt.active);
        assert_eq!(snap_after_interrupt.query, "focus on cli");
        assert!(snap_after_interrupt.tool_calls.is_empty());

        state.emit_event(AppEvent::TurnFinished {
            session_id: "s_prog".to_string(),
            reply: "done".to_string(),
            duration_ms: 10,
            prompt_tokens: 1,
            completion_tokens: 1,
            cached_tokens: 0,
            model_calls: 1,
            model_retries: 0,
            handoff: None,
            replayed: None,
        });
        assert!(!state.active_turn_snapshot("s_prog").active);
    }

    /// Production sites in this module build the event field with
    /// `usage.as_ref().map(|u| u.cached_tokens).unwrap_or(0)`; pin that exact
    /// idiom so a dropped or default-zero replacement fails here.
    fn turn_finished_event(session_id: &str, usage: Option<&harness_core::TokenUsage>) -> AppEvent {
        AppEvent::TurnFinished {
            session_id: session_id.to_string(),
            reply: "done".to_string(),
            duration_ms: 10,
            prompt_tokens: usage.map(|u| u.prompt_tokens).unwrap_or(0),
            completion_tokens: usage.map(|u| u.completion_tokens).unwrap_or(0),
            cached_tokens: usage.map(|u| u.cached_tokens).unwrap_or(0),
            model_calls: 1,
            model_retries: 0,
            handoff: None,
            replayed: None,
        }
    }

    #[tokio::test]
    async fn turn_finished_event_preserves_distinct_cached_tokens_through_broadcast_and_serde() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("luna");
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let mut cfg = Config::default();
        cfg.paths.workspace_root = ws_dir;
        cfg.paths.sessions_db = data_dir.join("sessions.db");
        cfg.paths.credentials = data_dir.join("credentials.json");
        cfg.paths.models_cache = data_dir.join("models_cache.json");
        cfg.paths.skills_dir = data_dir.join("skills");
        cfg.paths.todos_dir = data_dir.join("todos");

        let state = WebState::new(
            cfg,
            "127.0.0.1".to_string(),
            Vec::new(),
            Some("tok".into()),
            false,
        )
        .await
        .unwrap();

        let mut rx = state.event_tx.subscribe();
        // Distinct non-zero values: prompt 1000, completion 200, cached 640.
        // If any site swapped or zeroed cached_tokens this fails.
        let usage = harness_core::TokenUsage {
            prompt_tokens: 1000,
            completion_tokens: 200,
            total_tokens: 1200,
            cached_tokens: 640,
        };
        state.emit_event(turn_finished_event("s_cache", Some(&usage)));

        let received = rx.recv().await.unwrap();
        // The wire path the TUI consumes (WebSocket JSON) must carry the same
        // value, not a re-derived or defaulted one.
        let wire = serde_json::to_string(&received).unwrap();
        assert!(
            wire.contains("\"cached_tokens\":640"),
            "serialized TurnFinished must carry cached_tokens on the wire: {wire}"
        );
        let AppEvent::TurnFinished {
            session_id,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            ..
        } = received
        else {
            panic!("expected TurnFinished");
        };
        assert_eq!(session_id, "s_cache");
        assert_eq!(prompt_tokens, 1000);
        assert_eq!(completion_tokens, 200);
        assert_eq!(cached_tokens, 640);

        let roundtripped: AppEvent = serde_json::from_str(&wire).unwrap();
        let AppEvent::TurnFinished {
            cached_tokens: wire_cached,
            ..
        } = roundtripped
        else {
            panic!("roundtripped event is not TurnFinished");
        };
        assert_eq!(wire_cached, 640);
    }

    #[tokio::test]
    async fn turn_finished_event_cached_tokens_defaults_and_absent_usage() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("luna");
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let mut cfg = Config::default();
        cfg.paths.workspace_root = ws_dir;
        cfg.paths.sessions_db = data_dir.join("sessions.db");
        cfg.paths.credentials = data_dir.join("credentials.json");
        cfg.paths.models_cache = data_dir.join("models_cache.json");
        cfg.paths.skills_dir = data_dir.join("skills");
        cfg.paths.todos_dir = data_dir.join("todos");

        let state = WebState::new(
            cfg,
            "127.0.0.1".to_string(),
            Vec::new(),
            Some("tok".into()),
            false,
        )
        .await
        .unwrap();

        // No usage reported: the production idiom must yield 0, not a claim.
        let mut rx = state.event_tx.subscribe();
        state.emit_event(turn_finished_event("s_none", None));
        let AppEvent::TurnFinished {
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            ..
        } = rx.recv().await.unwrap()
        else {
            panic!("expected TurnFinished");
        };
        assert_eq!((prompt_tokens, completion_tokens, cached_tokens), (0, 0, 0));

        // Back-compat wire shape: an older daemon that predates cached_tokens
        // omits the key entirely; `#[serde(default)]` must parse it as 0 while
        // keeping the other fields intact (events.rs contract).
        let legacy = r#"{"kind":"turn_finished","session_id":"s_old","reply":"done","duration_ms":10,"prompt_tokens":100,"completion_tokens":20,"model_calls":1,"handoff":null}"#;
        let parsed: AppEvent = serde_json::from_str(legacy).unwrap();
        let AppEvent::TurnFinished {
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            ..
        } = parsed
        else {
            panic!("expected TurnFinished");
        };
        assert_eq!(prompt_tokens, 100);
        assert_eq!(completion_tokens, 20);
        assert_eq!(cached_tokens, 0);
    }

    #[tokio::test]
    async fn emit_wakeup_event_forwards_nonzero_cached_tokens() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("luna");
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let mut cfg = Config::default();
        cfg.paths.workspace_root = ws_dir;
        cfg.paths.sessions_db = data_dir.join("sessions.db");
        cfg.paths.credentials = data_dir.join("credentials.json");
        cfg.paths.models_cache = data_dir.join("models_cache.json");
        cfg.paths.skills_dir = data_dir.join("skills");
        cfg.paths.todos_dir = data_dir.join("todos");

        let state = WebState::new(
            cfg,
            "127.0.0.1".to_string(),
            Vec::new(),
            Some("tok".into()),
            false,
        )
        .await
        .unwrap();
        let weak = Arc::downgrade(&state);
        let mut rx = state.event_tx.subscribe();
        let usage = harness_core::TokenUsage {
            prompt_tokens: 500,
            completion_tokens: 50,
            total_tokens: 550,
            cached_tokens: 321,
        };
        emit_wakeup_event(
            Some(&weak),
            &state.event_tx,
            turn_finished_event("s_wake_cache", Some(&usage)),
        );
        let AppEvent::TurnFinished { cached_tokens, .. } = rx.recv().await.unwrap() else {
            panic!("expected TurnFinished via wakeup forwarder");
        };
        assert_eq!(cached_tokens, 321);
    }
}
