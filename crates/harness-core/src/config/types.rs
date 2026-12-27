//! Configuration setting structs, enums, and defaults for Luna.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::approval::{ApprovalMode, DEFAULT_APPROVAL_TIMEOUT_SECS};
use crate::error::HarnessError;
use crate::types::ReasoningEffort;

pub use super::web::WebSettings;

/// Longest worker name accepted as a slash command (`/carbon` -> `carbon`).
pub const WORKER_NAME_MAX_CHARS: usize = 32;

/// A saved provider/model pair for a background worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerProfile {
    pub provider: String,
    pub model: String,
    /// Reasoning effort to ask for. `None` inherits the session's current effort when the
    /// worker is invoked, so a worker profile does not silently turn thinking off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

/// A provider/model/thinking entry inside an orchestrator preset.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OrchestratorModelSpec {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ReasoningEffort>,
}

/// Most selections the `/subagent` fallback list may hold. Five is the cap the command promises:
/// a longer list is a config typo, not a strategy, and silently using only the first five would
/// hide that the rest were never reached.
pub const SUBAGENT_MAX_SELECTIONS: usize = 5;

/// One provider/model selection in the `/subagent` fallback list.
///
/// `delegate_task` children start on the first selection and rotate to the next on a provider
/// error (rate limit, quota, auth, transient), continuing the same child session. An empty list
/// means children run on the session model, exactly as before this list existed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SubagentModelSpec {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ReasoningEffort>,
}

/// A user-configured orchestrator preset: one main (planner) model plus a pool of executor
/// models the same session switches to on `implement`, each with its own thinking/reasoning
/// effort. Executors are never spawned as subagents.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OrchestratorConfig {
    pub orchestrator: OrchestratorModelSpec,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<OrchestratorModelSpec>,
}

/// Validate an orchestrator name: non-empty, <= 32 chars, starting with an ASCII letter or digit,
/// and containing only lowercase ASCII letters, digits, `-`, or `_`.
pub fn validate_orchestrator_name(name: &str) -> Result<(), HarnessError> {
    if name.is_empty() {
        return Err(HarnessError::ConfigurationError(
            "orchestrator name must not be empty".to_string(),
        ));
    }
    if name.chars().count() > WORKER_NAME_MAX_CHARS {
        return Err(HarnessError::ConfigurationError(format!(
            "orchestrator name '{name}' is longer than {WORKER_NAME_MAX_CHARS} characters"
        )));
    }
    let mut chars = name.chars();
    if !chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return Err(HarnessError::ConfigurationError(format!(
            "orchestrator name '{name}' must start with a lowercase letter or digit"
        )));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(HarnessError::ConfigurationError(format!(
            "orchestrator name '{name}' may only contain lowercase letters, digits, '-' and '_'"
        )));
    }
    Ok(())
}

/// Validate a worker name as a slash command: lowercase letters, digits, `-` and `_`, starting
/// with a letter, and short enough to fit the slash menu.
pub fn validate_worker_name(name: &str) -> Result<(), HarnessError> {
    if name.is_empty() {
        return Err(HarnessError::ConfigurationError(
            "worker name must not be empty".to_string(),
        ));
    }
    if name.chars().count() > WORKER_NAME_MAX_CHARS {
        return Err(HarnessError::ConfigurationError(format!(
            "worker name '{name}' is longer than {WORKER_NAME_MAX_CHARS} characters"
        )));
    }
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_lowercase()) {
        return Err(HarnessError::ConfigurationError(format!(
            "worker name '{name}' must start with a letter"
        )));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(HarnessError::ConfigurationError(format!(
            "worker name '{name}' may only contain lowercase letters, digits, '-' and '_'"
        )));
    }
    Ok(())
}

/// Model Context Protocol (MCP) integration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpSettings {
    /// Master switch. Default `true`: servers only run because the user listed them.
    pub enabled: bool,
    /// Bound on the `initialize` handshake and `tools/list` at session start.
    pub startup_timeout_secs: u64,
    /// Bound on one `tools/call`. A hung server is reported as a tool error, not a stalled turn.
    pub call_timeout_secs: u64,
    pub servers: Vec<McpServerConfig>,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            startup_timeout_secs: 20,
            call_timeout_secs: 120,
            servers: Vec::new(),
        }
    }
}

impl McpSettings {
    /// Reject a config that cannot produce a usable tool surface: a server with no name, no
    /// command (for stdio), invalid URL (for HTTP/SSE), or a duplicate namespace would silently
    /// shadow another server's tools.
    pub fn validate(&self) -> Result<(), HarnessError> {
        if self.startup_timeout_secs == 0 {
            return Err(HarnessError::ConfigurationError(
                "mcp.startup_timeout_secs must be positive".to_string(),
            ));
        }
        if self.call_timeout_secs == 0 {
            return Err(HarnessError::ConfigurationError(
                "mcp.call_timeout_secs must be positive".to_string(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for server in &self.servers {
            let name = server.name.trim();
            if name.is_empty() {
                return Err(HarnessError::ConfigurationError(
                    "mcp.servers[].name must not be empty".to_string(),
                ));
            }
            match server.transport {
                McpTransportKind::Stdio => {
                    if server.command.trim().is_empty() {
                        return Err(HarnessError::ConfigurationError(format!(
                            "mcp server '{name}' uses stdio transport and has an empty command"
                        )));
                    }
                }
                McpTransportKind::StreamableHttp | McpTransportKind::Sse => {
                    let raw_url = server.url.as_deref().map(str::trim).unwrap_or("");
                    if raw_url.is_empty() {
                        return Err(HarnessError::ConfigurationError(format!(
                            "mcp server '{name}' uses {} transport and requires a url",
                            server.transport.as_str()
                        )));
                    }
                    let parsed = url::Url::parse(raw_url).map_err(|e| {
                        HarnessError::ConfigurationError(format!(
                            "mcp server '{name}' has invalid url '{raw_url}': {e}"
                        ))
                    })?;
                    if !matches!(parsed.scheme(), "http" | "https") {
                        return Err(HarnessError::ConfigurationError(format!(
                            "mcp server '{name}' url must use http or https scheme (got '{}')",
                            parsed.scheme()
                        )));
                    }
                }
            }
            if let Some(oauth) = &server.oauth {
                oauth.validate(name)?;
            }
            if !seen.insert(name.to_string()) {
                return Err(HarnessError::ConfigurationError(format!(
                    "duplicate mcp server name '{name}': names are the tool namespace and must be unique"
                )));
            }
        }
        Ok(())
    }
}

/// Transport used to reach an MCP server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    #[default]
    Stdio,
    #[serde(alias = "http", alias = "streamable-http")]
    StreamableHttp,
    Sse,
}

impl McpTransportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "streamable_http",
            Self::Sse => "sse",
        }
    }
}

/// OAuth 2.0 / 2.1 grant configuration for remote MCP servers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpOAuthConfig {
    /// Grant type: `"client_credentials"`, `"refresh_token"`, or `"authorization_code"`.
    /// When omitted and a `refresh_token` is present, refreshes automatically; otherwise
    /// defaults to `"client_credentials"` if `client_id` + `client_secret` are set.
    pub grant_type: Option<String>,
    /// Token endpoint URL. When omitted, discovered via RFC 9728 / RFC 8414 metadata.
    pub token_url: Option<String>,
    /// Authorization endpoint URL (for PKCE authorization code flow).
    pub authorization_url: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub scopes: Vec<String>,
    pub refresh_token: Option<String>,
    pub access_token: Option<String>,
    /// Optional redirect URI used when generating PKCE authorization URLs.
    pub redirect_uri: Option<String>,
    /// Optional path to cache OAuth tokens on disk (written with mode 0600 on Unix).
    pub token_cache_path: Option<PathBuf>,
}

impl Default for McpOAuthConfig {
    fn default() -> Self {
        Self {
            grant_type: None,
            token_url: None,
            authorization_url: None,
            client_id: None,
            client_secret: None,
            scopes: Vec::new(),
            refresh_token: None,
            access_token: None,
            redirect_uri: None,
            token_cache_path: None,
        }
    }
}

impl McpOAuthConfig {
    pub fn validate(&self, server_name: &str) -> Result<(), HarnessError> {
        for (field, val) in [
            ("token_url", self.token_url.as_deref()),
            ("authorization_url", self.authorization_url.as_deref()),
        ] {
            if let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) {
                let parsed = url::Url::parse(raw).map_err(|e| {
                    HarnessError::ConfigurationError(format!(
                        "mcp server '{server_name}' oauth.{field} is invalid: {e}"
                    ))
                })?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(HarnessError::ConfigurationError(format!(
                        "mcp server '{server_name}' oauth.{field} must use http or https scheme"
                    )));
                }
            }
        }
        if let Some(grant) = self.grant_type.as_deref().map(str::trim) {
            if !grant.is_empty()
                && !matches!(
                    grant,
                    "client_credentials" | "refresh_token" | "authorization_code"
                )
            {
                return Err(HarnessError::ConfigurationError(format!(
                    "mcp server '{server_name}' oauth.grant_type '{grant}' is unsupported; expected client_credentials, refresh_token, or authorization_code"
                )));
            }
        }
        Ok(())
    }
}

/// One MCP server (stdio, Streamable HTTP, or legacy SSE).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// Namespace for this server's tools, resources, and prompts. Must be non-empty and unique.
    pub name: String,
    /// Transport protocol (`stdio` by default for backwards compatibility).
    #[serde(default)]
    pub transport: McpTransportKind,
    /// Executable to spawn (stdio transport).
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables for the child process (stdio transport).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Working directory (stdio transport); defaults to `paths.workspace_root`. `~` is expanded.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Server endpoint URL (required for `streamable_http` and `sse` transports).
    #[serde(default)]
    pub url: Option<String>,
    /// Extra HTTP headers sent on remote transport requests.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Optional OAuth 2.0 / 2.1 configuration for remote transports.
    #[serde(default)]
    pub oauth: Option<McpOAuthConfig>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Tool-name allowlist. Empty means every tool the server advertises.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Expose MCP resource listing/reading tools when the server advertises resources.
    #[serde(default = "default_true")]
    pub resources: bool,
    /// Expose MCP prompt listing/retrieval tools when the server advertises prompts.
    #[serde(default = "default_true")]
    pub prompts: bool,
}

fn default_true() -> bool {
    true
}

/// Messaging platform gateway settings (Telegram, Discord, WhatsApp).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GatewaySettings {
    /// Enable messaging platform gateway. Default `false`.
    pub enabled: bool,
    /// Active platform name: "telegram", "discord", "whatsapp", or "none".
    pub platform: String,
    /// Telegram Bot token from @BotFather.
    pub telegram_bot_token: String,
    /// Allowed Telegram user IDs or usernames (empty = gateway refuses to start Telegram).
    pub telegram_allowed_users: Vec<String>,
    /// Discord Bot token from Discord Developer Portal.
    pub discord_bot_token: String,
    /// Default Discord channel ID to monitor.
    pub discord_channel_id: String,
    /// Allowed Discord user IDs (empty = gateway refuses to start Discord).
    pub discord_allowed_users: Vec<String>,
    /// WhatsApp Cloud API access token.
    pub whatsapp_token: String,
    /// WhatsApp Cloud Phone Number ID.
    pub whatsapp_phone_number_id: String,
    /// WhatsApp webhook verification token.
    pub whatsapp_verify_token: String,
    pub whatsapp_app_secret_env: String,
    /// Allowed WhatsApp sender numbers (empty = gateway refuses to start WhatsApp).
    pub whatsapp_allowed_users: Vec<String>,
    /// Port for webhook servers (e.g. WhatsApp). Default 8080.
    pub port: u16,
    /// Whether gateway turns can execute mutating tool calls without asking.
    pub allow_mutating_tools: bool,
}

impl Default for GatewaySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            platform: "none".to_string(),
            telegram_bot_token: String::new(),
            telegram_allowed_users: Vec::new(),
            discord_bot_token: String::new(),
            discord_channel_id: String::new(),
            discord_allowed_users: Vec::new(),
            whatsapp_token: String::new(),
            whatsapp_phone_number_id: String::new(),
            whatsapp_verify_token: String::new(),
            whatsapp_app_secret_env: String::new(),
            whatsapp_allowed_users: Vec::new(),
            port: 8080,
            allow_mutating_tools: false,
        }
    }
}

/// Hands-free voice interface and audio settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VoiceSettings {
    /// Enable voice interface. Default `false`.
    pub enabled: bool,
    /// Active voice provider / engine: "antigravity", "openai", "groq", "custom", or "none".
    pub provider: String,
    /// Wake word to listen for in hands-free mode. Default "Luna".
    pub wake_word: String,
    /// Voice name / personality (e.g. "Aoede", "Puck", "Charon", "Fenrir", "Kore", "alloy", "echo", etc.).
    pub voice_name: String,
    /// Speech-to-text model override.
    pub stt_model: String,
    /// Text-to-speech model override.
    pub tts_model: String,
    /// Custom base URL for custom voice endpoints.
    pub base_url: Option<String>,
    /// Custom API key environment variable name.
    pub api_key_env: Option<String>,
    /// Silence detection threshold in milliseconds before ending a speech turn. Default 800.
    pub silence_threshold_ms: u64,
    /// Enable barge-in (interrupt playback when user starts speaking or says wake word). Default true.
    pub enable_barge_in: bool,
    /// Automatically submit transcribed voice input (`true`, default) or place in the input box to verify before sending (`false`).
    pub auto_send: bool,
    /// Audio input device name (None = default system microphone).
    pub input_device: Option<String>,
    /// Audio output device name (None = default system speaker).
    pub output_device: Option<String>,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "antigravity".to_string(),
            wake_word: "Luna".to_string(),
            voice_name: "Aoede".to_string(),
            stt_model: String::new(),
            tts_model: String::new(),
            base_url: None,
            api_key_env: None,
            silence_threshold_ms: 800,
            enable_barge_in: true,
            auto_send: true,
            input_device: None,
            output_device: None,
        }
    }
}

impl VoiceSettings {
    pub fn validate(&self) -> Result<(), HarnessError> {
        if self.silence_threshold_ms < 100 || self.silence_threshold_ms > 10000 {
            return Err(HarnessError::ConfigurationError(format!(
                "voice.silence_threshold_ms must be between 100 and 10000, got {}",
                self.silence_threshold_ms
            )));
        }
        Ok(())
    }
}

/// Lifecycle-hook settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HooksSettings {
    /// Run hooks at all. Default `false`: an install that never opted in runs nothing.
    pub enabled: bool,
    /// Allow `<workspace>/.luna/hooks.json` (repository-supplied hooks) to run as well.
    pub trust_workspace: bool,
    /// A hook that has not finished within this window is killed. A gating event treats that as
    /// a denial; an observability event only records it.
    pub timeout_secs: u64,
    /// Event names to skip, e.g. `["post_tool_use"]`.
    pub disabled: Vec<String>,
}

impl Default for HooksSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            trust_workspace: false,
            timeout_secs: 30,
            disabled: Vec::new(),
        }
    }
}

/// Per-turn file checkpoint settings (see [`crate::checkpoint`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckpointSettings {
    /// Snapshot files before a tool writes them.
    pub enabled: bool,
    /// Turns kept per session; the oldest are pruned.
    pub keep_turns: usize,
    /// Watch the workspace for changes no file tool recorded.
    pub track_external: bool,
    /// Directory names the external scan skips. Matched against any path component.
    pub ignore: Vec<String>,
}

impl Default for CheckpointSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            keep_turns: crate::checkpoint::DEFAULT_KEEP_TURNS,
            track_external: true,
            ignore: crate::checkpoint::DEFAULT_IGNORED_DIRS
                .iter()
                .map(|dir| dir.to_string())
                .collect(),
        }
    }
}

/// Which provider and model `luna` talks to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelSettings {
    pub provider: String,
    pub default: String,
    /// Provider asked to describe a pasted image when the session model turns out not to accept
    /// one. Paired with `image_fallback_model`; empty means an image rejection surfaces as an
    /// error instead of a description.
    #[serde(default)]
    pub image_fallback_provider: Option<String>,
    #[serde(default)]
    pub image_fallback_model: Option<String>,
}

/// Who writes durable memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryMode {
    /// The session's agent writes memories with its own tool calls (default).
    #[default]
    Session,
    /// An independent saver distils the conversation after the turn.
    Background,
}

impl MemoryMode {
    /// Every accepted spelling, for error messages and the setup flow.
    pub const VALUES: [&'static str; 2] = ["session", "background"];

    pub fn as_str(self) -> &'static str {
        match self {
            MemoryMode::Session => "session",
            MemoryMode::Background => "background",
        }
    }

    /// Whether an independent saver should be attached to the session.
    pub fn is_background(self) -> bool {
        matches!(self, MemoryMode::Background)
    }
}

impl std::fmt::Display for MemoryMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for MemoryMode {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "session" | "agent" | "main" | "inline" => Ok(MemoryMode::Session),
            "background" | "saver" | "independent" | "auto" => Ok(MemoryMode::Background),
            other => Err(format!(
                "unknown memory mode '{other}': expected one of {}",
                Self::VALUES.join(", ")
            )),
        }
    }
}

/// Memory and note persistence: who writes it, and with what budget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemorySettings {
    pub mode: MemoryMode,
    pub background_notes: bool,
    pub background_every_turns: usize,
    pub background_tail_messages: usize,
    pub background_model: Option<String>,
    pub background_provider: Option<String>,
    pub background_two_pass: bool,
    pub background_min_confidence: f32,
    pub background_max_memory_writes: usize,
    pub background_max_note_writes: usize,
    pub background_max_operations: usize,
    pub background_idle_secs: u64,
    /// Maximum number of memory cards passed to the model in the per-turn
    /// "Active Memories" block. Clamped to 1 by callers; validated to 1..=50.
    pub cards_per_turn: usize,
    pub store: MemoryStoreSettings,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            mode: MemoryMode::Session,
            background_notes: true,
            background_every_turns: 3,
            background_tail_messages: 24,
            background_model: None,
            background_provider: None,
            background_two_pass: true,
            background_min_confidence: 0.65,
            background_max_memory_writes: 3,
            background_max_note_writes: 2,
            background_max_operations: 6,
            background_idle_secs: 15,
            cards_per_turn: 12,
            store: MemoryStoreSettings::default(),
        }
    }
}

/// Markdown memory store settings. See `docs/MEMORY_STORE.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryStoreSettings {
    pub enabled: bool,
    pub embedder: String,
    pub chunk_chars: usize,
    pub index_chars: usize,
    pub index_scan_chars: usize,
    pub hybrid_vector_weight: f32,
    pub hybrid_bm25_weight: f32,
    pub index_boost: f32,
    pub rerank: String,
    pub auto_mine: bool,
    pub hooks_auto_save: bool,
    pub hooks_save_interval: usize,
    pub write_routing: String,
    pub shard_after: usize,
}

impl Default for MemoryStoreSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            embedder: "hash".to_string(),
            chunk_chars: 800,
            index_chars: 1_500,
            index_scan_chars: 5_000,
            hybrid_vector_weight: 0.6,
            hybrid_bm25_weight: 0.4,
            index_boost: 0.1,
            rerank: "off".to_string(),
            auto_mine: false,
            hooks_auto_save: true,
            hooks_save_interval: 10,
            write_routing: "direct".to_string(),
            shard_after: 5_000,
        }
    }
}

/// Runtime state locations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PathsSettings {
    pub memory_db: PathBuf,
    pub memory_dir: PathBuf,
    pub notes_db: PathBuf,
    pub notes_dir: PathBuf,
    pub sessions_db: PathBuf,
    pub credentials: PathBuf,
    pub models_cache: PathBuf,
    pub workspace_root: PathBuf,
    pub jobs_dir: PathBuf,
    pub skills_dir: PathBuf,
    pub profiles_dir: PathBuf,
    pub checkpoints_dir: PathBuf,
    pub usage_db: PathBuf,
    pub todos_dir: PathBuf,
    pub extra_roots: Vec<PathBuf>,
}

impl Default for PathsSettings {
    fn default() -> Self {
        let luna = home_dir().join(".luna");
        Self {
            memory_db: luna.join("memory.db"),
            memory_dir: luna.join("memory"),
            notes_db: luna.join("notes.db"),
            notes_dir: luna.join("notes"),
            sessions_db: luna.join("sessions.db"),
            credentials: luna.join("credentials.json"),
            models_cache: luna.join("models_cache.json"),
            workspace_root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            jobs_dir: luna.join("jobs"),
            skills_dir: luna.join("skills"),
            profiles_dir: luna.join("profiles"),
            checkpoints_dir: luna.join("checkpoints"),
            usage_db: luna.join("usage.db"),
            todos_dir: luna.join("todos"),
            extra_roots: Vec::new(),
        }
    }
}

impl PathsSettings {
    /// Directory for transient runtime state files (web server state, session orchestrators,
    /// clipboard screenshots): the folder that holds `sessions_db`. Falls back to the home
    /// directory when `sessions_db` is a bare relative file name with no parent.
    pub fn runtime_dir(&self) -> PathBuf {
        self.sessions_db
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(home_dir)
    }
}

/// Per-provider override of the built-in provider catalog (`harness_providers::catalog`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderOverride {
    pub base_url: Option<String>,
    pub models_endpoint: Option<String>,
    pub timeout_secs: Option<u64>,
    pub context_window: Option<u32>,
}

/// Language-server command override for `tools.lsp.servers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LspServerConfig {
    /// Executable to spawn (e.g. `rust-analyzer`, `pyright-langserver`, `typescript-language-server`).
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional language id override (defaults to extension-derived id).
    #[serde(default)]
    pub language_id: Option<String>,
}

/// LSP and semantic navigation settings (`tools.lsp`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LspSettings {
    /// Master switch for LSP client startup and semantic navigation.
    pub enabled: bool,
    /// Automatically report diagnostics after `write_file`, `patch`, and `multi_patch`.
    pub diagnostics_after_edit: bool,
    /// Timeout in seconds when waiting for LSP diagnostics after an edit or explicit query.
    pub diagnostic_timeout_secs: u64,
    /// Timeout in seconds for LSP requests (`definition`, `references`, `symbols`, `hover`).
    pub request_timeout_secs: u64,
    /// Map from lowercase file extension (without dot, e.g. `"rs"`, `"py"`) to LSP server command.
    pub servers: BTreeMap<String, LspServerConfig>,
}

impl Default for LspSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            diagnostics_after_edit: true,
            diagnostic_timeout_secs: 3,
            request_timeout_secs: 15,
            servers: BTreeMap::new(),
        }
    }
}

/// Tool-run settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolsSettings {
    pub approval: ApprovalMode,
    pub approval_timeout_secs: u64,
    pub approval_provider: Option<String>,
    pub approval_model: Option<String>,
    pub approval_reasoning_effort: Option<ReasoningEffort>,
    pub mutating_overrides: Vec<String>,
    pub network: crate::tools::netguard::NetworkPolicy,
    pub read_max_chars: usize,
    pub terminal_timeout_secs: u64,
    pub terminal_output_max_bytes: usize,
    pub terminal_prefix: Option<String>,
    pub terminal_allowlist: Option<Vec<String>>,
    pub rtk_rewrite: bool,
    pub enabled: Vec<String>,
    pub permissions: Vec<crate::permission::PermissionRule>,
    pub web: WebSettings,
    pub lsp: LspSettings,
}

impl ToolsSettings {
    /// The explicitly chosen decision (approval) model pair, when both halves are set and
    /// non-blank. This is the `auto` decider's identity: unlike the settings badge, it does NOT
    /// fall back to the session/default model — `auto` configured means the user picked one.
    pub fn explicit_approval_model(&self) -> Option<(String, String)> {
        let provider = self
            .approval_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let model = self
            .approval_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        Some((provider.to_string(), model.to_string()))
    }

    /// Whether `auto` can judge mutating calls without a human: an explicit decision model is
    /// chosen AND at least one priority instruction is given to judge against. Both halves are
    /// required — a decider with no instruction judges nothing, and instructions with no model
    /// cannot be enforced.
    pub fn auto_decider_configured(&self, active_instructions: usize) -> bool {
        self.explicit_approval_model().is_some() && active_instructions > 0
    }
}

impl Default for ToolsSettings {
    fn default() -> Self {
        Self {
            approval: ApprovalMode::Ask,
            approval_timeout_secs: DEFAULT_APPROVAL_TIMEOUT_SECS,
            approval_provider: None,
            approval_model: None,
            approval_reasoning_effort: None,
            mutating_overrides: Vec::new(),
            network: crate::tools::netguard::NetworkPolicy::Allow,
            read_max_chars: 100_000,
            terminal_timeout_secs: 800,
            terminal_output_max_bytes: 50_000,
            terminal_prefix: None,
            terminal_allowlist: None,
            rtk_rewrite: true,
            permissions: Vec::new(),
            web: WebSettings::default(),
            lsp: LspSettings::default(),
            enabled: vec![
                "read_file".to_string(),
                "view_image".to_string(),
                "write_file".to_string(),
                "patch".to_string(),
                "multi_patch".to_string(),
                "search_files".to_string(),
                "list_files".to_string(),
                "lsp".to_string(),
                "todo_list".to_string(),
                "terminal".to_string(),
                "sleep".to_string(),
                "send_message".to_string(),
                "web_search".to_string(),
                "web_fetch".to_string(),
            ],
        }
    }
}

/// Legacy tracing/telemetry settings, kept only so existing config files that still carry a
/// `telemetry:` section keep parsing (`Config` denies unknown fields). Nothing reads these
/// values anymore: no tracing subscriber is installed and no log file is written. Remove the
/// section from your config at leisure; it has no effect either way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TelemetrySettings {
    pub json: bool,
    pub level: String,
}

impl Default for TelemetrySettings {
    fn default() -> Self {
        Self {
            json: false,
            level: "harness=info,harness_cli=info".to_string(),
        }
    }
}

/// Turn accounting settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UsageSettings {
    pub enabled: bool,
    pub prices: BTreeMap<String, crate::usage::ModelPrice>,
    /// Zen free-limit IP recovery (`/opencode-free-bypass`): when armed, a free-limit hit
    /// toggles mobile data on `device_serial` to mint a fresh IP, then continues the turn.
    pub ip_reset: IpResetSettings,
}

impl Default for UsageSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            prices: BTreeMap::new(),
            ip_reset: IpResetSettings::default(),
        }
    }
}

/// Settings for the free-limit IP-reset recovery. The toggle talks to the phone over adb
/// (`svc data disable`, 0.5s, `svc data enable`), so a device must be named before the
/// bypass can do anything; without one the command arms but the cycle reports why it
/// cannot run. Default off: arming `/opencode-free-bypass` is the user's explicit opt-in
/// per session, and the serial is machine-specific config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IpResetSettings {
    /// Whether `/opencode-free-bypass` is armed (persisted so bypass survives restarts).
    pub armed: bool,
    /// adb serial of the phone whose mobile data is toggled (e.g. a local LAN `IP:port`
    /// or USB serial). Empty lets Luna discover a reachable device dynamically.
    pub device_serial: String,
    /// Path to the adb binary (PATH lookup when empty).
    pub adb_path: String,
    /// Seconds to leave mobile data off during the toggle (0.5 as specified).
    pub off_seconds: f64,
    /// Seconds to wait after a post-IP-reset `/continue` for real model output
    /// (text/reasoning delta or tool call) before stopping and retrying `/continue`.
    pub post_reset_timeout_secs: u64,
}

impl Default for IpResetSettings {
    fn default() -> Self {
        Self {
            armed: false,
            device_serial: String::new(),
            adb_path: String::new(),
            off_seconds: 0.5,
            post_reset_timeout_secs: crate::quota_recovery::DEFAULT_POST_RESET_TIMEOUT_SECS,
        }
    }
}

impl UsageSettings {
    pub fn price_table(&self) -> crate::usage::PriceTable {
        crate::usage::PriceTable::with_overrides(&self.prices)
    }
}

/// The launch-time build check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateSettings {
    pub check: bool,
    pub check_interval_hours: u64,
    pub repo: String,
    pub branch: String,
    pub workflow: String,
    pub artifact: String,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check: true,
            check_interval_hours: 6,
            repo: "daryllvelonio2-bit/luna-".to_string(),
            branch: "main".to_string(),
            workflow: "release-build.yml".to_string(),
            artifact: if cfg!(windows) {
                "luna-binary-windows".to_string()
            } else {
                "luna-binary-linux".to_string()
            },
        }
    }
}

/// Session replay bounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionSettings {
    pub resume_max_messages: usize,
}

impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            resume_max_messages: 1000,
        }
    }
}

/// Color theme for the full-screen TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    /// Dark accents with no painted background, so the terminal's own background shows through.
    Transparent,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Transparent => "transparent",
        }
    }

    /// Menu wording for the settings surfaces.
    pub fn description(self) -> &'static str {
        match self {
            Self::Dark => "Dark mode (default)",
            Self::Light => "Light mode",
            Self::Transparent => "Transparent (terminal background)",
        }
    }

    /// Position in the theme list, and back — the order the menus present.
    pub fn index(self) -> usize {
        match self {
            Self::Dark => 0,
            Self::Light => 1,
            Self::Transparent => 2,
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::Transparent,
            _ => Self::Dark,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Transparent,
            Self::Transparent => Self::Dark,
        }
    }
}

impl std::fmt::Display for ThemeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

impl std::str::FromStr for ThemeMode {
    type Err = HarnessError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            "transparent" => Ok(Self::Transparent),
            other => Err(HarnessError::ConfigurationError(format!(
                "theme must be 'dark', 'light' or 'transparent', got '{other}'"
            ))),
        }
    }
}

/// Colour variant orthogonal to [`ThemeMode`]: `Default` is the shipped
/// restrained look; `Colourful` paints semantic accents (responses, thinking,
/// tool categories, todos, markdown structure, picker highlights) through the
/// active palette's extra slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeVariant {
    #[default]
    Default,
    Colourful,
}

impl ThemeVariant {
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Colourful => "colourful",
        }
    }

    /// Menu wording for the settings surfaces.
    pub fn description(self) -> &'static str {
        match self {
            Self::Default => "Default (current look)",
            Self::Colourful => "Colourful (rich accents everywhere)",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Default => 0,
            Self::Colourful => 1,
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Colourful,
            _ => Self::Default,
        }
    }

    pub fn all() -> [Self; 2] {
        [Self::Default, Self::Colourful]
    }
}

impl std::fmt::Display for ThemeVariant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

impl std::str::FromStr for ThemeVariant {
    type Err = HarnessError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "colourful" | "colorful" => Ok(Self::Colourful),
            other => Err(HarnessError::ConfigurationError(format!(
                "theme_variant must be 'default' or 'colourful', got '{other}'"
            ))),
        }
    }
}

/// Display preferences for the interactive CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DisplaySettings {
    pub block_limit: Option<usize>,
    pub auto_collapse: bool,
    pub auto_hide_thinking: bool,
    pub theme: ThemeMode,
    pub theme_variant: ThemeVariant,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            block_limit: None,
            auto_collapse: true,
            auto_hide_thinking: true,
            theme: ThemeMode::Dark,
            theme_variant: ThemeVariant::Default,
        }
    }
}

/// Autonomous `/goal` and `luna goal` loop defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoalSettings {
    pub max_iterations: usize,
}

impl Default for GoalSettings {
    fn default() -> Self {
        Self {
            max_iterations: crate::goal::DEFAULT_GOAL_MAX_ITERATIONS,
        }
    }
}

/// Autonomous Work-mode loop defaults (`work:` in config).
///
/// Work mode is the 24/7 principle: one persistent turn runs until the
/// objective completes, blocks, or yields on a bound (deadline, token
/// budget, stall cap, approval cap). A yielded turn relaunches fresh only
/// after an error/backoff cooldown — never on a bare "continue". These
/// knobs bound it: the cooldown after a yielded/failed turn, caps on
/// consecutive turn failures and approval denials, a cap on rounds with no
/// tool calls (stall), and an optional wall-clock deadline per turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkSettings {
    /// Seconds to sleep between Work turns. `0` relaunches immediately.
    pub cooldown_secs: u64,
    /// Consecutive turn failures before the run blocks for a human.
    pub max_consecutive_failures: usize,
    /// Consecutive approval denials/timeouts before the run pauses.
    pub max_consecutive_approval_denials: usize,
    /// Consecutive rounds with no tool calls before the persistent turn
    /// yields as stalled (the model is answering without doing).
    pub max_stalled_rounds: u64,
    /// Wall-clock deadline for one persistent turn, in seconds. `0` = no
    /// deadline (the turn runs until complete/blocked/budget/stall).
    pub deadline_secs: u64,
    /// Optional working-time window, same syntax as scheduler automations
    /// (e.g. `"Mon-Fri 09:00-17:00"`). Reserved for parity; `None` = always.
    pub active_window: Option<String>,
}

impl Default for WorkSettings {
    fn default() -> Self {
        Self {
            cooldown_secs: 30,
            max_consecutive_failures: 5,
            max_consecutive_approval_denials: 3,
            max_stalled_rounds: 3,
            deadline_secs: 0,
            active_window: None,
        }
    }
}

/// Persistent timed-disable schedules for optional features.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeatureSettings {
    pub mcp_disabled_until: Option<u64>,
    pub skills_disabled_until: Option<u64>,
    pub memory_disabled_until: Option<u64>,
    pub notes_disabled_until: Option<u64>,
}

/// Which layer produced a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Default,
    File,
    Env,
    Flag,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Default => "default",
            Source::File => "file",
            Source::Env => "env",
            Source::Flag => "flag",
        }
    }
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Expand `~` at the start of a path to the user's home directory.
pub fn expand_tilde(value: &str) -> String {
    if value == "~" {
        return home_dir().to_string_lossy().into_owned();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home_dir().join(rest).to_string_lossy().into_owned();
    }
    value.to_string()
}

/// User's home directory.
pub fn home_dir() -> PathBuf {
    #[cfg(windows)]
    const CANDIDATES: [&str; 2] = ["USERPROFILE", "HOME"];
    #[cfg(not(windows))]
    const CANDIDATES: [&str; 2] = ["HOME", "USERPROFILE"];

    for key in CANDIDATES {
        if let Ok(home) = std::env::var(key) {
            if !home.trim().is_empty() {
                #[cfg(windows)]
                if key == "HOME" && home.starts_with('/') {
                    continue;
                }
                return PathBuf::from(home);
            }
        }
    }

    #[cfg(windows)]
    if let (Ok(drive), Ok(path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH")) {
        if !drive.is_empty() && !path.is_empty() {
            return PathBuf::from(format!("{drive}{path}"));
        }
    }

    PathBuf::from(".")
}

/// Expand `~` in every configured path.
pub(crate) fn expand_paths(paths: &mut PathsSettings) {
    let expand = |p: &PathBuf| -> PathBuf { PathBuf::from(expand_tilde(&p.to_string_lossy())) };
    paths.memory_db = expand(&paths.memory_db);
    paths.memory_dir = expand(&paths.memory_dir);
    paths.notes_db = expand(&paths.notes_db);
    paths.notes_dir = expand(&paths.notes_dir);
    paths.sessions_db = expand(&paths.sessions_db);
    paths.credentials = expand(&paths.credentials);
    paths.models_cache = expand(&paths.models_cache);
    paths.workspace_root = expand(&paths.workspace_root);
    paths.jobs_dir = expand(&paths.jobs_dir);
    paths.skills_dir = expand(&paths.skills_dir);
    paths.profiles_dir = expand(&paths.profiles_dir);
    paths.checkpoints_dir = expand(&paths.checkpoints_dir);
    paths.usage_db = expand(&paths.usage_db);
    paths.todos_dir = expand(&paths.todos_dir);
    paths.extra_roots = paths.extra_roots.iter().map(expand).collect();
}
