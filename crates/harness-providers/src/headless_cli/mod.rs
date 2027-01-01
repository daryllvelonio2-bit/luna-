//! ToS-safe bidirectional headless CLI drivers for local coding CLIs
//! (`agy acp`, `claude stream-json`, `codex app-server`).
//!
//! Design goals (matching `t3code`-style UX):
//! - Zero credential scraping, zero header spoofing, zero account rotation.
//!   Only executes the user's own officially installed, unmodified CLI binary
//!   through its documented stdio protocol.
//! - Persistent warm subprocess pool keyed by `(driver, session_id, cwd)` so
//!   selecting a provider/model pre-warms it in the background and turns start
//!   without cold-start delay.
//! - Bidirectional permission bridge: every tool/command approval request from
//!   the CLI routes back through Luna's own permission handler (`ask` / `auto`
//!   / `yolo` / ban rules).

pub mod context;
pub mod detect;
pub mod protocol;
pub mod session;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use harness_core::{CompletionOptions, HarnessError, Message, StreamEvent};

use context::{hash_text, prepare_prompt, SyncedContextState};
pub use detect::{
    detect_all_drivers, detect_driver, fetch_driver_models, parse_agy_models_output, CliDetection,
};
pub use protocol::{CliPermissionDecision, CliPermissionRequest};
pub use session::WarmSession;

/// Supported local headless CLI providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeadlessDriver {
    /// Antigravity CLI via `agy acp --stdio`.
    Agy,
    /// Claude Code CLI via `claude -p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool stdio`.
    Claude,
    /// OpenAI Codex CLI via `codex app-server`.
    Codex,
}

impl HeadlessDriver {
    pub const ALL: [Self; 3] = [Self::Agy, Self::Claude, Self::Codex];

    pub fn from_provider_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "agy-cli" => Some(Self::Agy),
            "claude-cli" => Some(Self::Claude),
            "codex-cli" => Some(Self::Codex),
            _ => None,
        }
    }

    pub fn provider_id(self) -> &'static str {
        match self {
            Self::Agy => "agy-cli",
            Self::Claude => "claude-cli",
            Self::Codex => "codex-cli",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Agy => "Antigravity CLI",
            Self::Claude => "Claude Code CLI",
            Self::Codex => "Codex CLI",
        }
    }

    pub fn binary_name(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn protocol_label(self) -> &'static str {
        match self {
            Self::Agy => "agy acp",
            Self::Claude => "claude stream-json",
            Self::Codex => "codex app-server",
        }
    }

    pub fn default_models(self) -> &'static [&'static str] {
        match self {
            Self::Agy => &[
                "gemini-4-neon-medium",
                "gemini-4-carbon-medium",
                "gemini-helium-high",
                "gemini-4-hydrogen-medium",
                "gemini-pro-orchestrator-neon",
                "gemini-pro-orchestrator",
                "claude-opus-5-5-medium",
                "claude-sonnet-5-5-medium",
            ],
            Self::Claude => &["sonnet", "opus", "haiku"],
            Self::Codex => &["gpt-5-codex", "gpt-5", "o3", "o4-mini"],
        }
    }

    pub fn default_model(self) -> &'static str {
        self.default_models()[0]
    }

    pub fn install_hint(self) -> &'static str {
        match self {
            Self::Agy => "Install Antigravity CLI (`agy`), then run `agy acp --login`",
            Self::Claude => "Install Claude Code (`npm i -g @anthropic-ai/claude-code`)",
            Self::Codex => "Install Codex CLI (`npm i -g @openai/codex`), then run `codex login`",
        }
    }
}

/// Live warm state shown in Settings → Providers & Models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarmStatus {
    NotInstalled,
    Idle,
    Warming,
    Warm,
    Error(String),
}

impl WarmStatus {
    pub fn badge(&self) -> &'static str {
        match self {
            Self::NotInstalled => "Not installed",
            Self::Idle => "Detected",
            Self::Warming => "Warming…",
            Self::Warm => "Warm",
            Self::Error(_) => "Error",
        }
    }
}

/// Host permission bridge callback so Luna's own approval modal / `auto`
/// decision model / `yolo` / ban rules gate every CLI tool call.
pub type PermissionBridge = Arc<
    dyn Fn(CliPermissionRequest) -> Pin<Box<dyn Future<Output = CliPermissionDecision> + Send>>
        + Send
        + Sync,
>;

fn permission_bridge_slot() -> &'static Mutex<Option<PermissionBridge>> {
    static SLOT: OnceLock<Mutex<Option<PermissionBridge>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Install the host permission bridge (called once when TUI/App starts).
pub fn set_permission_bridge(bridge: Option<PermissionBridge>) {
    *permission_bridge_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = bridge;
}

/// Ask the registered host permission bridge for a decision.
/// Defaults to [`CliPermissionDecision::Deny`] when no host bridge is registered
/// (fail-closed so tools never execute silently without approval).
pub async fn request_host_permission(req: CliPermissionRequest) -> CliPermissionDecision {
    let bridge = permission_bridge_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match bridge {
        Some(b) => b(req).await,
        None => CliPermissionDecision::Deny,
    }
}

/// Key uniquely identifying one warm headless CLI subprocess.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WarmKey {
    pub driver: HeadlessDriver,
    pub session_id: String,
    pub cwd: PathBuf,
}

/// Process-wide pool of warm headless CLI subprocesses.
pub struct WarmPool {
    sessions: Mutex<HashMap<WarmKey, Arc<WarmSession>>>,
    driver_status: Mutex<HashMap<HeadlessDriver, WarmStatus>>,
    remote_session_ids: Mutex<HashMap<(HeadlessDriver, String), String>>,
    synced_contexts: Mutex<HashMap<(HeadlessDriver, String), SyncedContextState>>,
    session_cwds: Mutex<HashMap<String, PathBuf>>,
    discovered_models: Mutex<HashMap<HeadlessDriver, Vec<String>>>,
}

impl WarmPool {
    fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            driver_status: Mutex::new(HashMap::new()),
            remote_session_ids: Mutex::new(HashMap::new()),
            synced_contexts: Mutex::new(HashMap::new()),
            session_cwds: Mutex::new(HashMap::new()),
            discovered_models: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_session_cwd(&self, luna_session: &str, cwd: PathBuf) {
        self.session_cwds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(luna_session.to_string(), cwd);
    }

    pub fn session_cwd(&self, luna_session: &str) -> Option<PathBuf> {
        self.session_cwds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(luna_session)
            .cloned()
    }

    pub fn synced_context(
        &self,
        driver: HeadlessDriver,
        luna_session: &str,
    ) -> Option<SyncedContextState> {
        self.synced_contexts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(driver, luna_session.to_string()))
            .cloned()
    }

    pub fn commit_synced_context(
        &self,
        driver: HeadlessDriver,
        luna_session: &str,
        sent_hashes: Vec<u64>,
        assistant_reply: &str,
    ) {
        if sent_hashes.is_empty() {
            return;
        }
        let reply_hash = {
            let trimmed = assistant_reply.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(hash_text(trimmed))
            }
        };
        self.synced_contexts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                (driver, luna_session.to_string()),
                SyncedContextState {
                    sent_hashes,
                    last_reply_hash: reply_hash,
                },
            );
    }

    pub fn clear_synced_context(&self, driver: HeadlessDriver, luna_session: &str) {
        self.synced_contexts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(driver, luna_session.to_string()));
    }

    pub fn discovered_models(&self, driver: HeadlessDriver) -> Option<Vec<String>> {
        self.discovered_models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&driver)
            .cloned()
            .filter(|v| !v.is_empty())
    }

    pub fn record_discovered_models(&self, driver: HeadlessDriver, models: Vec<String>) {
        if models.is_empty() {
            return;
        }
        self.discovered_models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(driver, models);
    }

    pub fn global() -> &'static Self {
        static POOL: OnceLock<WarmPool> = OnceLock::new();
        POOL.get_or_init(WarmPool::new)
    }

    pub fn status(&self, driver: HeadlessDriver) -> WarmStatus {
        if let Some(st) = self
            .driver_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&driver)
            .cloned()
        {
            return st;
        }
        if detect_driver(driver).installed {
            WarmStatus::Idle
        } else {
            WarmStatus::NotInstalled
        }
    }

    fn set_status(&self, driver: HeadlessDriver, status: WarmStatus) {
        self.driver_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(driver, status);
    }

    pub fn remote_session_id(&self, driver: HeadlessDriver, luna_session: &str) -> Option<String> {
        self.remote_session_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(driver, luna_session.to_string()))
            .cloned()
    }

    pub fn record_remote_session_id(
        &self,
        driver: HeadlessDriver,
        luna_session: &str,
        remote_id: String,
    ) {
        self.remote_session_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((driver, luna_session.to_string()), remote_id);
    }

    /// Non-blocking warm-up trigger invoked when a user selects a CLI provider
    /// or model in Settings → Providers / Models or switches sessions.
    pub fn spawn_warm(
        &'static self,
        driver: HeadlessDriver,
        session_id: String,
        cwd: PathBuf,
        model: Option<String>,
        effort: Option<String>,
    ) {
        let det = detect_driver(driver);
        if !det.installed {
            self.set_status(driver, WarmStatus::NotInstalled);
            return;
        }
        self.set_status(driver, WarmStatus::Warming);
        tokio::spawn(async move {
            let key = WarmKey {
                driver,
                session_id,
                cwd,
            };
            match self
                .get_or_spawn(&key, model.as_deref(), effort.as_deref())
                .await
            {
                Ok(_) => self.set_status(driver, WarmStatus::Warm),
                Err(err) => {
                    tracing::warn!(
                        driver = driver.provider_id(),
                        error = %err,
                        "headless CLI warm-up failed"
                    );
                    self.set_status(driver, WarmStatus::Error(err.to_string()));
                }
            }
        });
    }

    pub async fn get_or_spawn(
        &self,
        key: &WarmKey,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Arc<WarmSession>, HarnessError> {
        if let Some(existing) = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
        {
            if existing.is_alive() {
                return Ok(existing);
            }
        }
        let detection = detect_driver(key.driver);
        let binary = detection.binary_path.ok_or_else(|| {
            HarnessError::ConfigurationError(format!(
                "{} binary (`{}`) not found on PATH. {}",
                key.driver.display_name(),
                key.driver.binary_name(),
                key.driver.install_hint()
            ))
        })?;
        let resume_id = self.remote_session_id(key.driver, &key.session_id);
        let session = Arc::new(
            WarmSession::spawn(
                key.driver,
                &binary,
                &key.cwd,
                model,
                effort,
                resume_id.as_deref(),
            )
            .await?,
        );
        if resume_id.is_none() {
            // A fresh CLI session has no prior history, so force a full verbatim handoff.
            self.clear_synced_context(key.driver, &key.session_id);
        }
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), session.clone());
        self.set_status(key.driver, WarmStatus::Warm);
        Ok(session)
    }

    pub async fn shutdown_driver(&self, driver: HeadlessDriver) {
        let to_stop: Vec<Arc<WarmSession>> = {
            let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<WarmKey> = map.keys().filter(|k| k.driver == driver).cloned().collect();
            keys.into_iter().filter_map(|k| map.remove(&k)).collect()
        };
        for s in to_stop {
            s.shutdown().await;
        }
        if detect_driver(driver).installed {
            self.set_status(driver, WarmStatus::Idle);
        } else {
            self.set_status(driver, WarmStatus::NotInstalled);
        }
    }

    pub async fn shutdown_all(&self) {
        let to_stop: Vec<Arc<WarmSession>> = {
            let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, v)| v).collect()
        };
        for s in to_stop {
            s.shutdown().await;
        }
    }
}

/// Stream a single turn through the warm headless CLI subprocess.
pub async fn stream_headless_completion(
    driver: HeadlessDriver,
    model: &str,
    messages: &[Message],
    options: &CompletionOptions,
    session_id: Option<String>,
) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
    let sid = session_id.unwrap_or_else(|| "default".to_string());
    let pool = WarmPool::global();
    let cwd = pool
        .session_cwd(&sid)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let key = WarmKey {
        driver,
        session_id: sid.clone(),
        cwd,
    };
    let effort = options.reasoning_effort.map(|e| e.to_string());
    let sess = pool
        .get_or_spawn(&key, Some(model), effort.as_deref())
        .await?;
    let synced = pool.synced_context(driver, &sid);
    let prepared = prepare_prompt(messages, synced.as_ref());
    sess.send_turn(
        prepared.text,
        prepared.pending_hashes,
        Some(model.to_string()),
        effort,
        sid,
    )
    .await
}

/// Non-streaming wrapper that collects [`stream_headless_completion`] into one [`Message`].
pub async fn execute_headless_completion(
    driver: HeadlessDriver,
    model: &str,
    messages: &[Message],
    options: &CompletionOptions,
    session_id: Option<String>,
) -> Result<Message, HarnessError> {
    let mut stream =
        stream_headless_completion(driver, model, messages, options, session_id).await?;
    let mut content = String::new();
    let mut reasoning = String::new();
    while let Some(item) = stream.next().await {
        match item? {
            StreamEvent::ContentDelta(t) => content.push_str(&t),
            StreamEvent::ReasoningDelta(r) => reasoning.push_str(&r),
            _ => {}
        }
    }
    let mut msg = Message::assistant(content);
    if !reasoning.is_empty() {
        msg.reasoning = Some(reasoning);
    }
    Ok(msg)
}
