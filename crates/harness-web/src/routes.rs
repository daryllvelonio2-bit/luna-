use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::header::{HeaderMap, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::Json;
use axum::Router;
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};
use tokio_util::sync::CancellationToken;

use harness_app::events::AppEvent;
use harness_app::memory_writer::build_saver_for;
use harness_app::session::create_session as create_store_session;
use harness_core::session::{
    clean_user_display_text, decode_image_data_url, list_session_artifacts, ArtifactRecord,
};
use harness_core::{
    ApprovalDecision, ClarifyAnswer, ClarifyResponse, CompactionSetup, MemoryEngine, Message,
    ModelProvider, NotesEngine, Role, SessionRecord, SessionStore, ToolDefinition, ToolResult,
};
use harness_plugins::{
    github_skill, plugin_skill, PluginAgentEntry, PluginBuilderSpec, PluginSummary, SkillLoader,
    GITHUB_SKILL_NAME, PLUGIN_SKILL_NAME,
};
use harness_providers::{get_provider_catalog, GenericProviderClient};
use harness_scheduler::{automation_skill, AUTOMATION_SKILL_NAME};

use crate::extra_routes::{accounts_for_provider, AccountDto};
use crate::state::WebState;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct WebAssets;

#[derive(Serialize)]
pub struct GuiSessionItem {
    pub record: SessionRecord,
    pub plugin_agent_id: Option<String>,
    /// A session is active while it owns a running turn, compaction, or background work.
    pub is_active: bool,
}

#[derive(Serialize)]
pub struct GuiProviderInfo {
    pub id: String,
    pub display_name: String,
    pub configured: bool,
    pub models: Vec<String>,
    pub accounts: Vec<AccountDto>,
    pub rotation_strategy: String,
    pub is_custom: bool,
    pub base_url: Option<String>,
    /// Aggregate credential usage (sum over accounts), for most-used-first ordering.
    pub usage_count: u64,
    /// Most recent account `last_used`, for recency tie-breaks.
    pub last_used: Option<String>,
    /// True for local headless CLI providers (`agy-cli`, `claude-cli`, `codex-cli`).
    pub is_cli: bool,
    pub cli_installed: bool,
    pub cli_status: Option<String>,
    pub protocol_label: Option<String>,
    pub install_hint: Option<String>,
}

#[derive(Serialize)]
pub struct GuiBootstrapPayload {
    pub workspace_root: String,
    pub launch_workspace_root: String,
    pub default_provider: String,
    pub default_model: String,
    pub compact_provider: Option<String>,
    pub compact_model: Option<String>,
    pub background_provider: Option<String>,
    pub background_model: Option<String>,
    pub approval_provider: Option<String>,
    pub approval_model: Option<String>,
    pub sessions: Vec<GuiSessionItem>,
    pub sidebar_agents: Vec<PluginAgentEntry>,
    pub providers: Vec<GuiProviderInfo>,
    pub theme: String,
    pub approval_mode: String,
    pub display: serde_json::Value,
    pub auto_compact: serde_json::Value,
    pub features: serde_json::Value,
    pub workers: serde_json::Value,
    pub skills: Vec<serde_json::Value>,
    pub mcp_servers: Vec<serde_json::Value>,
    pub pinned_skills: Vec<String>,
    /// Route-availability flags for API clients (mobile app): which parity
    /// surfaces this server build exposes, e.g. `voice: false` always.
    pub capabilities: serde_json::Value,
}

#[derive(Serialize)]
pub struct TranscriptMessageDto {
    /// Stored sequence number: stable identity for React keys and the cursor
    /// for "load earlier" pagination (`before_seq`).
    pub seq: i64,
    pub role: String,
    pub content: Option<String>,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<serde_json::Value>,
    pub tool_call_id: Option<String>,
    /// Tool-result outcome, so the web UI can mark a failed/denied call instead of
    /// rendering every finished call the same way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// Provider-reported usage for this assistant message, when stored.
    /// Lets the web UI show the same token footer as the TUI/REPL without
    /// inventing numbers for messages the provider never measured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<harness_core::TokenUsage>,
    /// A synthetic compaction-summary row: render as a marker card, not a turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_summary: bool,
    /// Folded into a summary for the model context; still part of the full
    /// conversation record shown to the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_compacted: bool,
}

pub fn create_router(state: Arc<WebState>) -> Router {
    let router = Router::new()
        .route("/api/remote.mux", get(ws_handler))
        .route("/api/ws", get(ws_handler))
        // API routes
        .route("/api/auth/status", get(auth_status))
        .route("/api/bootstrap", get(bootstrap))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route(
            "/api/sessions/{session_id}/transcript",
            get(get_session_transcript),
        )
        .route(
            "/api/sessions/{session_id}/active",
            get(get_session_active_turn),
        )
        .route(
            "/api/sessions/{session_id}/bans",
            get(get_session_command_bans),
        )
        .route(
            "/api/sessions/{session_id}/bans/ban",
            post(ban_session_command),
        )
        .route(
            "/api/sessions/{session_id}/bans/unban",
            post(unban_session_command),
        )
        .route("/api/sessions/{session_id}/send", post(send_message))
        .route(
            "/api/sessions/{session_id}/voice-companion",
            post(voice_companion_turn),
        )
        .route("/api/voice/tts", post(voice_tts_handler))
        .route("/api/voice/stt", post(voice_stt_handler))
        .route("/api/sessions/{session_id}/interrupt", post(interrupt_turn))
        .route("/api/sessions/{session_id}/rename", post(rename_session))
        .route("/api/sessions/{session_id}/fork", post(fork_session))
        .route("/api/sessions/{session_id}", delete(delete_session))
        .route("/api/sessions/{session_id}/artifacts", get(list_artifacts))
        .route(
            "/api/sessions/{session_id}/artifacts/{artifact_id}/content",
            get(artifact_content),
        )
        .route(
            "/api/sessions/{session_id}/artifacts/{artifact_id}",
            delete(delete_artifact),
        )
        .route(
            "/api/sessions/{session_id}/approval",
            post(resolve_approval),
        )
        .route("/api/sessions/{session_id}/clarify", post(resolve_clarify))
        .route("/api/sessions/{session_id}/sudo", post(resolve_sudo))
        .route("/api/approval/question", post(ask_approval_question))
        .route("/api/providers", get(get_providers))
        .route(
            "/api/providers/{provider_id}/refresh",
            post(refresh_provider_models),
        )
        .route("/api/providers/{provider_id}/warm", post(warm_provider))
        .route("/api/models/default", post(set_default_model))
        .route("/api/workspace/browse", get(browse_workspace))
        .route("/api/workspace", post(set_workspace))
        .route("/api/credentials", post(save_credential))
        .route("/api/plugins", get(list_plugins))
        .route("/api/plugins/build", post(create_plugin_from_spec))
        .route("/api/plugins/{plugin_id}/toggle", post(toggle_plugin))
        .route("/api/plugins/{plugin_id}", delete(delete_plugin))
        .merge(crate::knowledge_routes::knowledge_router())
        .merge(crate::plugin_routes::plugin_router())
        .merge(crate::extra_routes::extra_router())
        .merge(crate::schedule_routes::schedule_router())
        .merge(crate::parity_routes::parity_router())
        .merge(crate::memory_routes::memory_router())
        .merge(crate::team_routes::team_router())
        .merge(crate::browser::routes::browser_router());
    router
        // Authenticate every privileged API call (HTTP and WebSocket) before the
        // handler runs. Only the launch-token exchange, static assets, and the
        // honest auth-status probe stay public.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_api_auth,
        ))
        // Static assets fallback
        .fallback(static_handler)
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Static file & Auth middleware
// ---------------------------------------------------------------------------

const SESSION_COOKIE: &str = "luna_session";

/// Extract the session cookie value from request headers.
fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    for value in headers.get_all("cookie") {
        let Ok(raw) = value.to_str() else { continue };
        for part in raw.split(';') {
            if let Some((name, token)) = part.trim().split_once('=') {
                if name.trim() == SESSION_COOKIE {
                    let token = token.trim();
                    if !token.is_empty() {
                        return Some(token);
                    }
                }
            }
        }
    }
    None
}

async fn require_api_auth(
    State(state): State<Arc<WebState>>,
    req: Request,
    next: Next,
) -> Response {
    if !state.auth.verify_trust_fence(req.headers()) {
        return (StatusCode::FORBIDDEN, "Trust fence violation").into_response();
    }

    let path = req.uri().path();
    let public = !path.starts_with("/api/") || path == "/api/auth/status";
    if public {
        return next.run(req).await;
    }

    if let Some(local_tok) = req
        .headers()
        .get("x-luna-local-token")
        .and_then(|v| v.to_str().ok())
    {
        if state.auth.is_local_token_authorized(local_tok) {
            return next.run(req).await;
        }
    }

    match session_cookie(req.headers()) {
        Some(token) if state.auth.is_session_authorized(token) => next.run(req).await,
        _ => (StatusCode::UNAUTHORIZED, "Unauthorized").into_response(),
    }
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

async fn static_handler(
    State(state): State<Arc<WebState>>,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
) -> Response {
    // 1. Host/Origin trust fence
    if !state.auth.verify_trust_fence(&headers) {
        return (
            StatusCode::FORBIDDEN,
            "403 Forbidden: Host or Origin rejected by Luna trust fence",
        )
            .into_response();
    }

    // 2. Launch token exchange
    if let Some(token) = query.token {
        if let Some(session_token) = state.auth.exchange_launch_token(&token) {
            // `Secure` when the advertised URL is HTTPS (proxy-terminated): without it a
            // browser may also send this cookie over plain HTTP to the same host.
            let secure_attr = if state.cookie_secure { "; Secure" } else { "" };
            let cookie_val = format!(
                "luna_session={}; HttpOnly; SameSite=Lax; Path=/; Max-Age=86400{}",
                session_token, secure_attr
            );
            let mut redirect_headers = HeaderMap::new();
            // The session token is base64 text, but parse defensively rather than panic:
            // a malformed token degrades to a failed exchange instead of a 500 panic.
            match cookie_val.parse::<HeaderValue>() {
                Ok(cookie_header) => {
                    redirect_headers.insert(SET_COOKIE, cookie_header);
                }
                Err(_) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "invalid session token")
                        .into_response()
                }
            }
            redirect_headers.insert("Location", HeaderValue::from_static("/"));
            return (StatusCode::FOUND, redirect_headers, "").into_response();
        }
    }

    // 3. Check session authorization for assets
    let path = uri.path().trim_start_matches('/');
    let target = if path.is_empty() { "index.html" } else { path };

    if let Some(content) = WebAssets::get(target) {
        let mime = mime_guess::from_path(target).first_or_octet_stream();
        return (
            StatusCode::OK,
            [("Content-Type", mime.as_ref())],
            content.data.into_owned(),
        )
            .into_response();
    }

    // SPA fallback to index.html
    if let Some(index) = WebAssets::get("index.html") {
        return Html(index.data.into_owned()).into_response();
    }

    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

// ---------------------------------------------------------------------------
// WebSocket handler
// ---------------------------------------------------------------------------

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
) -> Response {
    if !state.auth.verify_trust_fence(&headers) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }

    ws.on_upgrade(|socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: Arc<WebState>) {
    let mut rx = state.event_tx.subscribe();

    loop {
        tokio::select! {
            event = rx.recv() => {
                match event {
                    Ok(evt) => {
                        if let Ok(json) = serde_json::to_string(&evt) {
                            // Bounded send: a half-dead client must not pin this handler
                            // (and its broadcast slot) forever.
                            let sent = tokio::time::timeout(
                                std::time::Duration::from_secs(5),
                                socket.send(WsMessage::Text(json.into())),
                            )
                            .await;
                            if !matches!(sent, Ok(Ok(()))) {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Events were dropped (including approval/completion ones): tell
                        // the client to resync from the REST transcript instead of
                        // silently continuing out of sync.
                        let resync = serde_json::json!({ "kind": "resync" }).to_string();
                        if socket.send(WsMessage::Text(resync.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// API Handlers
// ---------------------------------------------------------------------------

async fn auth_status(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !state.auth.verify_trust_fence(&headers) {
        return Err((StatusCode::FORBIDDEN, "Trust fence violation".into()));
    }
    let authenticated =
        session_cookie(&headers).is_some_and(|token| state.auth.is_session_authorized(token));
    Ok(Json(serde_json::json!({
        "authenticated": authenticated,
        "user": "local"
    })))
}

async fn build_providers_snapshot(
    state: &WebState,
    session_id: Option<&str>,
) -> Vec<GuiProviderInfo> {
    let configured_set = state.cred_manager.configured_providers_snapshot().await;
    let cached_models = state.discovery.cached_models_snapshot();
    let catalog = get_provider_catalog();
    let cfg_guard = state.config.read().await;
    let cfg_providers = &cfg_guard.providers;

    let mut providers = Vec::with_capacity(catalog.len() + cfg_providers.len());
    let mut seen_ids = std::collections::HashSet::new();

    let pool = harness_providers::WarmPool::global();
    for p in catalog {
        let lower = harness_providers::catalog::canonical_provider_key(&p.id);
        seen_ids.insert(lower.clone());
        if let Some(driver) = harness_providers::HeadlessDriver::from_provider_id(&p.id) {
            let det = harness_providers::detect_driver(driver);
            let status = pool.status(driver);
            let models: Vec<String> = pool
                .discovered_models(driver)
                .or_else(|| cached_models.get(driver.provider_id()).cloned())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| {
                    driver
                        .default_models()
                        .iter()
                        .map(|m| m.to_string())
                        .collect()
                });
            if det.installed
                && pool.discovered_models(driver).is_none()
                && driver == harness_providers::HeadlessDriver::Agy
            {
                tokio::spawn(async move {
                    let _ = harness_providers::fetch_driver_models(driver).await;
                });
            }
            providers.push(GuiProviderInfo {
                id: p.id,
                display_name: p.display_name,
                configured: det.installed,
                models,
                accounts: Vec::new(),
                rotation_strategy: "never".to_string(),
                is_custom: false,
                base_url: Some(p.default_base_url),
                usage_count: 0,
                last_used: None,
                is_cli: true,
                cli_installed: det.installed,
                cli_status: Some(status.badge().to_string()),
                protocol_label: Some(driver.protocol_label().to_string()),
                install_hint: Some(driver.install_hint().to_string()),
            });
            continue;
        }
        let configured = configured_set.contains(&lower);
        let mut models = cached_models.get(&p.id).cloned().unwrap_or_default();
        if models.is_empty() && !p.context_windows.is_empty() {
            models = p.context_windows.keys().cloned().collect();
            models.sort();
        }
        let (rotation_strategy, accounts) = accounts_for_provider(state, &p.id, session_id).await;
        let base_url = cfg_providers.get(&p.id).and_then(|o| o.base_url.clone());
        let usage_count = accounts.iter().map(|a| a.usage_count).sum();
        let last_used = accounts
            .iter()
            .filter_map(|a| a.last_used.as_ref())
            .max()
            .cloned();
        providers.push(GuiProviderInfo {
            id: p.id,
            display_name: p.display_name,
            configured: configured || !accounts.is_empty(),
            models,
            accounts,
            rotation_strategy,
            is_custom: false,
            base_url,
            usage_count,
            last_used,
            is_cli: false,
            cli_installed: false,
            cli_status: None,
            protocol_label: None,
            install_hint: None,
        });
    }

    // A `Custom (...)` row is only for a provider declared in `providers.<id>` with a base
    // URL. Credential pools alone no longer invent one at any alias spelling: an unknown
    // pool has no endpoint to resolve against (its accounts stay reachable, and deletable,
    // through the credentials list).
    for (id, ovr) in cfg_providers.iter() {
        if harness_providers::is_removed_legacy_provider(id, ovr.base_url.as_deref()) {
            continue;
        }
        let lower = harness_providers::catalog::canonical_provider_key(id);
        let has_endpoint = ovr
            .base_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
        if has_endpoint && seen_ids.insert(lower.clone()) {
            let models = cached_models.get(id).cloned().unwrap_or_default();
            let (rotation_strategy, accounts) = accounts_for_provider(state, id, session_id).await;
            let usage_count = accounts.iter().map(|a| a.usage_count).sum();
            let last_used = accounts
                .iter()
                .filter_map(|a| a.last_used.as_ref())
                .max()
                .cloned();
            providers.push(GuiProviderInfo {
                id: id.clone(),
                display_name: format!("Custom ({id})"),
                configured: configured_set.contains(&lower) || !accounts.is_empty(),
                models,
                accounts,
                rotation_strategy,
                is_custom: true,
                base_url: ovr.base_url.clone(),
                usage_count,
                last_used,
                is_cli: false,
                cli_installed: false,
                cli_status: None,
                protocol_label: None,
                install_hint: None,
            });
        }
    }
    drop(cfg_guard);

    providers
}

#[derive(Deserialize)]
struct BootstrapQuery {
    session_id: Option<String>,
}

fn has_internal_title_prefix(title: &str) -> bool {
    title.starts_with("[PLAN MODE ACTIVE:")
        || title.starts_with("[VOICE MODE ACTIVE:")
        || title.starts_with("[OUT-OF-BAND USER MESSAGE")
        || title.starts_with("Autonomous Goal Mode (iteration 1/")
        || title.starts_with("[background job finished]")
}

async fn sanitize_session_record(state: &WebState, mut r: SessionRecord) -> SessionRecord {
    if has_internal_title_prefix(&r.title) {
        let cleaned = clean_user_display_text(&r.title);
        if !cleaned.is_empty() && !has_internal_title_prefix(&cleaned) {
            r.title = cleaned.chars().take(80).collect();
        } else if let Ok(outcome) = state.store.replay(&r.id, 20).await {
            let first_user = outcome
                .history
                .into_iter()
                .filter(|sm| sm.message.role == Role::User)
                .filter_map(|sm| sm.message.content)
                .map(|c| clean_user_display_text(&c))
                .find(|c| !c.is_empty());
            r.title = first_user
                .map(|c| c.chars().take(80).collect())
                .unwrap_or_else(|| "New conversation".to_string());
        } else {
            r.title = "New conversation".to_string();
        }
    }
    r
}

async fn bootstrap(
    State(state): State<Arc<WebState>>,
    Query(query): Query<BootstrapQuery>,
) -> Result<Json<GuiBootstrapPayload>, (StatusCode, String)> {
    let records = state
        .store
        .list()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let agent_map = state.session_agents.read().await.clone();
    let active_ids: std::collections::HashSet<String> = {
        let active_sessions = state.sessions.lock().await;
        active_sessions
            .iter()
            .filter(|(_, handle)| handle.is_busy())
            .map(|(id, _)| id.clone())
            .collect()
    };

    for r in &records {
        for (prov, cred_id) in &r.credential_priorities {
            state
                .cred_manager
                .set_session_priority_credential(&r.id, prov, cred_id);
        }
    }

    let mut sessions = Vec::new();
    for r in records {
        if !(r.message_count > 0
            || active_ids.contains(&r.id)
            || query.session_id.as_deref() == Some(&r.id))
        {
            continue;
        }
        let pid = agent_map.get(&r.id).cloned();
        let is_active = active_ids.contains(&r.id);
        let record = sanitize_session_record(&state, r).await;
        sessions.push(GuiSessionItem {
            record,
            plugin_agent_id: pid,
            is_active,
        });
        if sessions.len() >= 120 {
            break;
        }
    }

    let first_sid = query
        .session_id
        .or_else(|| sessions.first().map(|s| s.record.id.clone()));
    let sidebar_agents = state.plugin_manager.sidebar_agents();
    let providers = build_providers_snapshot(&state, first_sid.as_deref()).await;
    let cfg = state.config.read().await;

    let mut skills = Vec::new();
    if let Ok(loaded) = SkillLoader::load_skills_from_dir(&cfg.paths.skills_dir) {
        for s in loaded {
            skills.push(serde_json::json!({
                "name": s.name,
                "description": s.description,
                "source": "global",
            }));
        }
    }
    let ws_skills = cfg.paths.workspace_root.join(".harness/skills");
    if ws_skills.exists() {
        if let Ok(loaded) = SkillLoader::load_skills_from_dir(&ws_skills) {
            for s in loaded {
                skills.push(serde_json::json!({
                    "name": s.name,
                    "description": s.description,
                    "source": "workspace",
                }));
            }
        }
    }
    let has_skill = |list: &[serde_json::Value], target: &str| {
        list.iter().any(|item| {
            item.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| harness_plugins::names_match(n, target))
        })
    };
    if !has_skill(&skills, AUTOMATION_SKILL_NAME) {
        let s = automation_skill();
        skills.push(serde_json::json!({
            "name": s.name,
            "description": s.description,
            "source": "builtin",
        }));
    }
    if !has_skill(&skills, PLUGIN_SKILL_NAME) {
        let s = plugin_skill();
        skills.push(serde_json::json!({
            "name": s.name,
            "description": s.description,
            "source": "builtin",
        }));
    }
    if !has_skill(&skills, GITHUB_SKILL_NAME) {
        let s = github_skill();
        skills.push(serde_json::json!({
            "name": s.name,
            "description": s.description,
            "source": "builtin",
        }));
    }

    let mcp_servers: Vec<serde_json::Value> = cfg
        .mcp
        .servers
        .iter()
        .map(|srv| {
            serde_json::json!({
                "name": srv.name,
                "command": srv.command,
                "enabled": srv.enabled,
            })
        })
        .collect();

    let effective_ws = state.effective_workspace_root(first_sid.as_deref()).await;
    Ok(Json(GuiBootstrapPayload {
        workspace_root: effective_ws.display().to_string(),
        launch_workspace_root: state.launch_workspace_root.display().to_string(),
        default_provider: cfg.model.provider.clone(),
        default_model: cfg.model.default.clone(),
        compact_provider: cfg.agent.compaction_provider.clone(),
        compact_model: cfg.agent.compaction_model.clone(),
        background_provider: cfg.memory.background_provider.clone(),
        background_model: cfg.memory.background_model.clone(),
        approval_provider: cfg.tools.approval_provider.clone(),
        approval_model: cfg.tools.approval_model.clone(),
        sessions,
        sidebar_agents,
        providers,
        theme: cfg.display.theme.label().to_string(),
        approval_mode: format!("{:?}", cfg.tools.approval).to_lowercase(),
        display: serde_json::json!({
            "theme": cfg.display.theme.label(),
            "auto_collapse": cfg.display.auto_collapse,
            "auto_hide_thinking": cfg.display.auto_hide_thinking,
            "block_limit": cfg.display.block_limit,
        }),
        auto_compact: serde_json::json!({
            "enabled": cfg.agent.auto_compact_enabled,
            "threshold": cfg.agent.auto_compact_threshold,
            "percent": cfg.agent.auto_compact_percent.unwrap_or(50),
        }),
        features: serde_json::json!({
            "memory": cfg.memory_effective_enabled(),
            "notes": cfg.notes_effective_enabled(),
            "skills": cfg.skills_effective_enabled(),
            "mcp": cfg.mcp_effective_enabled(),
            "memory_mode": cfg.memory.mode.as_str(),
        }),
        workers: serde_json::to_value(&cfg.workers).unwrap_or(serde_json::json!({})),
        skills,
        mcp_servers,
        pinned_skills: cfg.agent.pinned_skills.clone(),
        capabilities: crate::parity_routes::mobile_capabilities(),
    }))
}

#[derive(Deserialize)]
struct ListSessionsQuery {
    limit: Option<usize>,
}

async fn list_sessions(
    State(state): State<Arc<WebState>>,
    Query(query): Query<ListSessionsQuery>,
) -> Result<Json<Vec<GuiSessionItem>>, (StatusCode, String)> {
    let records = state
        .store
        .list()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let agent_map = state.session_agents.read().await.clone();
    let (live_ids, active_ids): (
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
    ) = {
        let active_sessions = state.sessions.lock().await;
        let live_ids = active_sessions.keys().cloned().collect();
        let active_ids = active_sessions
            .iter()
            .filter(|(_, handle)| handle.is_busy())
            .map(|(id, _)| id.clone())
            .collect();
        (live_ids, active_ids)
    };
    let limit = query.limit.unwrap_or(150);

    let mut items = Vec::new();
    let max_items = if limit > 0 { limit } else { usize::MAX };
    for r in records {
        if !(r.is_user_visible() && (r.message_count > 0 || live_ids.contains(&r.id))) {
            continue;
        }
        let pid = agent_map.get(&r.id).cloned();
        let is_active = active_ids.contains(&r.id);
        let record = sanitize_session_record(&state, r).await;
        items.push(GuiSessionItem {
            record,
            plugin_agent_id: pid,
            is_active,
        });
        if items.len() >= max_items {
            break;
        }
    }
    Ok(Json(items))
}

#[derive(Deserialize)]
struct CreateSessionReq {
    plugin_agent_id: Option<String>,
}

async fn create_session(
    State(state): State<Arc<WebState>>,
    payload: Option<Json<CreateSessionReq>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let sid = create_store_session(&state.store)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if let Some(Json(req)) = payload {
        if let Some(agent_id) = req.plugin_agent_id {
            state
                .session_agents
                .write()
                .await
                .insert(sid.clone(), agent_id);
        }
    }

    Ok(Json(serde_json::json!({ "session_id": sid })))
}

#[derive(Deserialize)]
struct TranscriptQuery {
    limit: Option<usize>,
    /// Page backwards: only rows with `seq < before_seq` (omit for the newest page).
    before_seq: Option<i64>,
}

async fn get_session_active_turn(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Json<crate::state::ActiveTurnSnapshot> {
    Json(state.active_turn_snapshot(&session_id))
}

#[derive(Deserialize)]
struct CommandBanRequest {
    command: String,
}

#[derive(Serialize)]
struct CommandBansDto {
    bans: Vec<String>,
}

async fn get_session_command_bans(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Json<CommandBansDto> {
    Json(CommandBansDto {
        bans: state.session_command_bans(&session_id).patterns(),
    })
}

async fn ban_session_command(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<CommandBanRequest>,
) -> Result<Json<CommandBansDto>, (StatusCode, String)> {
    let command = req.command.trim();
    if command.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "command must not be empty".to_string(),
        ));
    }
    let bans = state.session_command_bans(&session_id);
    bans.ban(command);
    Ok(Json(CommandBansDto {
        bans: bans.patterns(),
    }))
}

async fn unban_session_command(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<CommandBanRequest>,
) -> Json<CommandBansDto> {
    let bans = state.session_command_bans(&session_id);
    bans.unban(req.command.trim());
    Json(CommandBansDto {
        bans: bans.patterns(),
    })
}

async fn get_session_transcript(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Query(query): Query<TranscriptQuery>,
) -> Result<Json<Vec<TranscriptMessageDto>>, (StatusCode, String)> {
    let limit = query.limit.unwrap_or(150).clamp(1, 1000);
    // Display read, not the model replay: the full conversation record, folded
    // turns included, with each compaction summary interleaved at its fold point.
    let outcome = state
        .store
        .replay_display(&session_id, limit, query.before_seq)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let messages = outcome
        .history
        .into_iter()
        .filter_map(|sm| {
            let mut msg = sm.message;
            if msg.role == Role::User && !sm.is_summary {
                if let Some(raw) = msg.content.as_deref() {
                    let cleaned = clean_user_display_text(raw);
                    if cleaned.is_empty() {
                        return None;
                    }
                    msg.content = Some(cleaned);
                }
            }
            Some(message_to_dto(sm.seq, sm.is_summary, sm.is_compacted, msg))
        })
        .collect();
    Ok(Json(messages))
}

/// Every screenshot/image artifact recorded for a session, oldest first.
///
/// The first call for a session backfills the registry from its stored transcript
/// (pre-registry screenshots included); after that it is a plain indexed read.
/// Records carry metadata only — pixels stay behind the content route, so listing a
/// session with dozens of screenshots costs kilobytes, not megabytes.
async fn list_artifacts(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<Vec<ArtifactRecord>>, (StatusCode, String)> {
    let artifacts = list_session_artifacts(&*state.store, &session_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(artifacts))
}

/// One artifact's bytes: decoded inline pixels, or the file on disk.
///
/// Served same-origin under the session cookie (the auth middleware covers it), with
/// immutable caching — an artifact id is content-derived, so its bytes never change.
async fn artifact_content(
    State(state): State<Arc<WebState>>,
    Path((session_id, artifact_id)): Path<(String, String)>,
) -> Result<Response, (StatusCode, String)> {
    let record = state
        .store
        .get_artifact(&session_id, &artifact_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "artifact not found".to_string()))?;

    let (mime, bytes) = match &record.data_url {
        Some(data_url) => decode_image_data_url(data_url).ok_or_else(|| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "artifact bytes no longer decode".to_string(),
            )
        })?,
        None => {
            let path = record.path.clone().ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    "artifact has no inline bytes and no file path".to_string(),
                )
            })?;
            // Screenshots are a few MB; refuse to buffer anything absurd whole.
            const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;
            let len = tokio::fs::metadata(&path)
                .await
                .map(|meta| meta.len())
                .map_err(|e| (StatusCode::NOT_FOUND, format!("artifact file is gone: {e}")))?;
            if len > MAX_ARTIFACT_BYTES {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "artifact file too large".into(),
                ));
            }
            let bytes = tokio::fs::read(&path)
                .await
                .map_err(|e| (StatusCode::NOT_FOUND, format!("artifact file is gone: {e}")))?;
            (record.mime.clone(), bytes)
        }
    };

    let safe_name = record.label.replace('"', "");
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        mime.parse()
            .unwrap_or_else(|_| HeaderValue::from_static("image/png")),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    // The label is quote-stripped, but a label with stray control bytes still parses
    // defensively: the header degrades to a plain `inline` instead of panicking.
    headers.insert(
        CONTENT_DISPOSITION,
        format!("inline; filename=\"{safe_name}\"")
            .parse()
            .unwrap_or_else(|_| HeaderValue::from_static("inline")),
    );
    Ok((headers, axum::body::Body::from(bytes)).into_response())
}

/// Remove one artifact record. The backing file (if any) is left on disk: deleting a
/// registry entry must never delete the user's screenshot out from under them.
async fn delete_artifact(
    State(state): State<Arc<WebState>>,
    Path((session_id, artifact_id)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    let removed = state
        .store
        .delete_artifact(&session_id, &artifact_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if removed {
        Ok(StatusCode::OK)
    } else {
        Err((StatusCode::NOT_FOUND, "artifact not found".into()))
    }
}

fn message_to_dto(
    seq: i64,
    is_summary: bool,
    is_compacted: bool,
    m: Message,
) -> TranscriptMessageDto {
    let role = format!("{:?}", m.role).to_lowercase();
    let tool_calls = m
        .tool_calls
        .into_iter()
        .map(|tc| {
            serde_json::json!({
                "id": tc.id,
                "name": tc.name,
                "arguments": tc.arguments,
            })
        })
        .collect();
    TranscriptMessageDto {
        seq,
        role,
        content: m.content,
        reasoning: m.reasoning,
        tool_calls,
        tool_call_id: m.tool_result.as_ref().map(|tr| tr.call_id.clone()),
        is_error: m.tool_result.as_ref().map(|tr| tr.is_error),
        usage: m.usage,
        is_summary,
        is_compacted,
    }
}

#[derive(Deserialize)]
struct SendMessageReq {
    message: String,
    images: Option<Vec<String>>,
    mode: Option<String>,
    plugin_agent_id: Option<String>,
}

/// One turn for `spawn_session_turn`: either a fresh user prompt, or a
/// `/continue` wake that replays the stored transcript without writing a new
/// user row.
#[derive(Clone)]
pub(crate) enum SessionTurnInput {
    Prompt(String),
    /// Headless `luna exec`/`goal` turn: usage records under the `exec`
    /// source (not `chat`) so `luna usage` attribution matches the old
    /// local driver exactly.
    ExecPrompt(String),
    Continue,
}

impl SessionTurnInput {
    fn query(&self) -> &str {
        match self {
            SessionTurnInput::Prompt(text) | SessionTurnInput::ExecPrompt(text) => text,
            SessionTurnInput::Continue => "/continue",
        }
    }
}

/// Caller must already have claimed `handle.turn_running` via `compare_exchange(false, true, ...)`.
pub(crate) fn spawn_session_turn(
    state: Arc<WebState>,
    session_id: String,
    handle: Arc<crate::state::ActiveSessionHandle>,
    initial_msg: SessionTurnInput,
) {
    tokio::spawn(async move {
        let mut next_msg = Some(initial_msg);
        while let Some(msg_input) = next_msg.take() {
            let is_continue = matches!(msg_input, SessionTurnInput::Continue);
            let msg = msg_input.query().to_string();
            let cancel = CancellationToken::new();
            *handle
                .active_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(cancel.clone());

            let full_msg = if is_continue {
                // No new prompt is written for `/continue`; the core replays
                // the stored transcript as-is (plan decoration belongs to the
                // prompt that was already stored when it was sent).
                String::new()
            } else {
                let rt = handle.runtime.lock().await;
                if rt.plan_mode.load(Ordering::SeqCst) {
                    format!(
                        "[PLAN MODE ACTIVE: Formulate a detailed, step-by-step plan/blueprint. Do not attempt to modify files or execute mutating commands until the plan is approved.]\n\n{}",
                        msg
                    )
                } else {
                    msg.clone()
                }
            };

            state.emit_event(AppEvent::TurnStarted {
                session_id: session_id.clone(),
                query: msg.clone(),
            });
            {
                let pm = state.plugin_manager.clone();
                let s = session_id.clone();
                let q = msg.clone();
                tokio::spawn(async move {
                    pm.dispatch_event(
                        "turn_started",
                        serde_json::json!({ "sessionId": s, "query": q }),
                    )
                    .await;
                });
            }
            let started = std::time::Instant::now();
            let plugin_gen_before = state.plugin_manager.generation();

            let (result, provider, model, agent) = {
                // Clone the agent handle out and drop the runtime guard before the turn:
                // holding it across `run_turn` stalled status/settings/interrupt for this
                // session until the turn ended.
                let (agent, provider, model) = {
                    let rt = handle.runtime.lock().await;
                    (
                        rt.agent.clone(),
                        rt.current_provider.clone(),
                        rt.current_model.clone(),
                    )
                };
                let res = {
                    let ag = agent.lock().await;
                    if is_continue {
                        ag.continue_turn(cancel.clone()).await
                    } else {
                        ag.run_turn(&full_msg, cancel.clone()).await
                    }
                };
                (res, provider, model, agent)
            };

            let plugin_changed = state.plugin_manager.generation() != plugin_gen_before;
            let elapsed = started.elapsed().as_millis() as u64;

            match result {
                Ok(turn_outcome) => {
                    {
                        let rt = handle.runtime.lock().await;
                        if matches!(msg_input, SessionTurnInput::ExecPrompt(_)) {
                            rt.usage
                                .record(
                                    &provider,
                                    &model,
                                    Some(&session_id),
                                    &turn_outcome,
                                    harness_core::usage::SOURCE_EXEC,
                                )
                                .await;
                        } else {
                            rt.usage
                                .record_chat(&provider, &model, Some(&session_id), &turn_outcome)
                                .await;
                        }
                    }
                    let usage = turn_outcome.usage;
                    {
                        let pm = state.plugin_manager.clone();
                        let s = session_id.clone();
                        let r = turn_outcome.reply.clone();
                        tokio::spawn(async move {
                            pm.dispatch_event(
                                "turn_finished",
                                serde_json::json!({
                                    "sessionId": s,
                                    "reply": r,
                                    "durationMs": elapsed,
                                }),
                            )
                            .await;
                        });
                    }
                    let replayed_count = turn_outcome.replayed.as_ref().map(|r| r.replayed as u64);
                    state.emit_event(AppEvent::TurnFinished {
                        session_id: session_id.clone(),
                        replayed: replayed_count,
                        reply: turn_outcome.reply,
                        duration_ms: elapsed,
                        prompt_tokens: usage.as_ref().map(|u| u.prompt_tokens).unwrap_or(0),
                        completion_tokens: usage.as_ref().map(|u| u.completion_tokens).unwrap_or(0),
                        cached_tokens: usage.as_ref().map(|u| u.cached_tokens).unwrap_or(0),
                        model_calls: turn_outcome.model_calls,
                        model_retries: turn_outcome.model_retries,
                    });
                }
                Err(err) => {
                    let cancelled = cancel.is_cancelled();
                    let resume = if cancelled {
                        let ag = agent.lock().await;
                        ag.take_resume_after_stop()
                    } else {
                        false
                    };
                    state.emit_event(AppEvent::TurnFailed {
                        session_id: session_id.clone(),
                        error: err.to_string(),
                    });
                    if cancelled {
                        // A hard cancel must not swallow what was still waiting: held
                        // redirect lines, queued messages and steers move to the
                        // follow-up queue and the first one relaunches below, exactly
                        // as the local TUI's `cancel_running_turn` requeues held lines
                        // on the same cancel.
                        crate::state::preserve_pending_for_cancel(&handle).await;
                    } else {
                        handle.queued_messages.lock().await.clear();
                        handle
                            .steer_handle
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clear();
                    }
                    if plugin_changed {
                        state.sync_plugins_after_change().await;
                    }
                    if cancelled && resume {
                        // Legacy host respawn for turns cancelled before the in-turn
                        // resend existed: keep `turn_running` held continuously across
                        // the stop -> `/continue` handoff with no forced sleep so
                        // nothing can steal the slot or add unnecessary waiting time.
                        // Re-arm the post-reset watchdog for this agent so the next
                        // send verifies real model output arrives.
                        {
                            let ag = agent.lock().await;
                            ag.arm_post_reset_watch();
                        }
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_millis(1500),
                            harness_providers::opencode::get_or_start_zen_transport(),
                        )
                        .await;
                        harness_core::quota_recovery::set_recovery_stage(
                            harness_core::quota_recovery::STAGE_RESUMED,
                        );
                        next_msg = Some(SessionTurnInput::Continue);
                        continue;
                    }
                    if cancelled {
                        let ag = agent.lock().await;
                        ag.clear_post_reset_watch();
                    }
                    handle.turn_running.store(false, Ordering::SeqCst);
                    if cancelled {
                        if let Some(next) = crate::state::pop_next_turn_prompt(&handle).await {
                            if handle
                                .turn_running
                                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                                .is_ok()
                            {
                                next_msg = Some(SessionTurnInput::Prompt(next));
                                continue;
                            }
                            // Another runner claimed the turn and will drain it.
                            handle.queued_messages.lock().await.push_front(next);
                        }
                    }
                    break;
                }
            }

            if !cancel.is_cancelled() {
                next_msg = crate::state::pop_next_turn_prompt(&handle)
                    .await
                    .map(SessionTurnInput::Prompt);
            } else {
                // Cancelled just as the turn ended: keep whatever was still waiting
                // and let the late-arrival drain below relaunch it, exactly as the
                // Err path does on a hard cancel.
                crate::state::preserve_pending_for_cancel(&handle).await;
            }
            if next_msg.is_none() {
                handle.turn_running.store(false, Ordering::SeqCst);
                if let Some(late) = crate::state::pop_next_turn_prompt(&handle).await {
                    if handle
                        .turn_running
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        next_msg = Some(SessionTurnInput::Prompt(late));
                    } else {
                        handle.queued_messages.lock().await.push_front(late);
                    }
                }
                // A wake deferred while this turn ran: take it up now that
                // the slot is free, unless a queued prompt already claimed
                // it above (that turn replays the same stored rows).
                if next_msg.is_none() && handle.pending_continue.swap(false, Ordering::SeqCst) {
                    if handle
                        .turn_running
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        next_msg = Some(SessionTurnInput::Continue);
                    } else {
                        handle.pending_continue.store(true, Ordering::SeqCst);
                    }
                }
                if next_msg.is_none() && plugin_changed {
                    state.sync_plugins_after_change().await;
                }
            }
        }
    });
}

async fn send_message(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<SendMessageReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, payload.plugin_agent_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // A decider picked in another Luna surface (TUI `/models` → Approval, `/connect`, a
    // `/instructions` edit) lands in the config file, not in this daemon's memory. Re-read it
    // first so a configured pair is never reported missing.
    state.sync_config_from_disk().await;

    // `auto` without a decision model: never start (or queue/steer into) a turn — the
    // frontend holds the text, walks the user through /connect or the approval picker,
    // then auto-sends. Checked before any state is claimed.
    {
        let rt = handle.runtime.lock().await;
        if rt.approval_level() == harness_core::ApprovalLevel::Auto && rt.decider().is_none() {
            let pair = rt.config.tools.explicit_approval_model();
            let (code, message) = match &pair {
                Some((provider, model)) => (
                    "decision_model_unavailable",
                    format!("Decision model {provider}/{model} could not be initialized."),
                ),
                None => (
                    "decision_model_not_configured",
                    "Auto mode needs a decision model configured.".to_string(),
                ),
            };
            let body = serde_json::json!({
                "error": code,
                "message": message,
                "needs": {
                    "decision_model": pair.is_none(),
                },
            })
            .to_string();
            return Err((StatusCode::FAILED_DEPENDENCY, body));
        }
    }

    let mut composed = payload.message.clone();
    if let Some(images) = payload.images.as_ref().filter(|v| !v.is_empty()) {
        if composed.trim().is_empty() {
            composed = images.join("\n\n");
        } else {
            composed = format!("{}\n\n{}", composed, images.join("\n\n"));
        }
    }

    if payload.mode.as_deref() == Some("continue") {
        // `/continue`: wake the agent on the stored transcript. The message
        // body is ignored — nothing new is sent or stored as a user row.
        // This must claim the turn slot before the generic claim below,
        // otherwise an idle `/continue` would conflict with itself.
        if handle
            .turn_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            // A turn is already running: defer the wake instead of dropping
            // it. The running turn replays stored rows, so it may already
            // carry the notice that prompted this wake — but not always
            // (it can have started before the notice landed). The flag is
            // drained at turn end: if that turn already answered the notice,
            // the follow-up wake is a harmless extra turn, which beats
            // silently losing the completion.
            handle.pending_continue.store(true, Ordering::SeqCst);
            return Ok(StatusCode::OK);
        }
        handle.pending_continue.store(false, Ordering::SeqCst);
        spawn_session_turn(state, session_id, handle, SessionTurnInput::Continue);
        return Ok(StatusCode::OK);
    }

    if handle
        .turn_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        if payload.mode.as_deref() == Some("queue") {
            let mut queue = handle.queued_messages.lock().await;
            if queue.len() >= 20 {
                return Err((
                    StatusCode::TOO_MANY_REQUESTS,
                    "queued messages full for this session".into(),
                ));
            }
            queue.push_back(composed.clone());
            drop(queue);
        } else if payload.mode.as_deref() == Some("steer") {
            if let Ok(mut q) = handle.steer_handle.lock() {
                q.push_back(composed.clone());
            }
        } else {
            // A redirect is a *soft* interrupt: cut only the streaming model
            // call with `cancel_call`, never cancel the turn's `active_cancel`
            // token. Cancelling the turn token hard-aborts it as
            // `TurnFailed(Cancelled)`, forcing the TUI to settle/collapse the
            // process even though the turn is about to continue with this
            // message. `InterruptHandle::interrupt` already cuts the in-flight
            // call and queues the message for the same turn's next round.
            let rt = handle.runtime.lock().await;
            rt.interrupt_handle.interrupt(&composed);
            rt.interrupt_handle.cancel_call();
        }
        // If the active turn ended right before we queued/steered, claim the idle slot so
        // the message is not stranded.
        if handle
            .turn_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            if let Some(next) = crate::state::pop_next_turn_prompt(&handle).await {
                spawn_session_turn(state, session_id, handle, SessionTurnInput::Prompt(next));
            } else {
                handle.turn_running.store(false, Ordering::SeqCst);
            }
        }
        return Ok(StatusCode::OK);
    }

    let initial = if payload.mode.as_deref() == Some("exec") {
        SessionTurnInput::ExecPrompt(composed)
    } else {
        SessionTurnInput::Prompt(composed)
    };
    spawn_session_turn(state, session_id, handle, initial);
    Ok(StatusCode::OK)
}

async fn interrupt_turn(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    // Clone the handle out, then drop the sessions map before touching the runtime lock:
    // holding the map while waiting on a runtime whose turn is in progress stalls every
    // session open behind the very turn being interrupted.
    let handle = {
        let map = state.sessions.lock().await;
        map.get(&session_id).cloned()
    };
    if let Some(handle) = handle {
        if let Some(c) = handle
            .active_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            c.cancel();
        }
        // Drop any pending approval/clarify/sudo prompts so a tool blocked waiting
        // on user input unwinds immediately instead of hanging the stop.
        handle.pending_approvals.lock().await.clear();
        handle.pending_clarifies.lock().await.clear();
        handle.pending_sudos.lock().await.clear();
        // Cut any streaming model call without stalling the HTTP response behind
        // the runtime mutex: fire immediately on try_lock, otherwise spawn it.
        if let Ok(rt) = handle.runtime.try_lock() {
            rt.interrupt_handle.cancel_call();
        } else {
            let runtime = handle.runtime.clone();
            tokio::spawn(async move {
                let rt = runtime.lock().await;
                rt.interrupt_handle.cancel_call();
            });
        }
    }
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct RenameReq {
    name: String,
}

async fn rename_session(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<RenameReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    state
        .store
        .set_name(&session_id, &payload.name)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::OK)
}

async fn fork_session(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let new_id = state
        .store
        .fork_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let agent_id = state.session_agents.read().await.get(&session_id).cloned();
    if let Some(aid) = agent_id {
        state
            .session_agents
            .write()
            .await
            .insert(new_id.clone(), aid);
    }

    Ok(Json(serde_json::json!({ "session_id": new_id })))
}

async fn delete_session(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    state
        .store
        .delete_session(&session_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    state.sessions.lock().await.remove(&session_id);
    state.session_agents.write().await.remove(&session_id);
    state.session_profiles.write().await.remove(&session_id);
    state
        .session_subagents
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&session_id);
    crate::browser::close_session(&state.browser, &session_id).await;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct ApprovalReq {
    request_id: Option<String>,
    decision: String,
    arguments: Option<serde_json::Value>,
    feedback: Option<String>,
}

async fn resolve_approval(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<ApprovalReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let map = state.sessions.lock().await;
    let handle = map
        .get(&session_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "session not active".into()))?;

    let dec = match payload.decision.as_str() {
        "run" => ApprovalDecision::Run,
        "run_with_args" => {
            ApprovalDecision::RunWithArguments(payload.arguments.unwrap_or_default())
        }
        "deny_with_feedback" => {
            ApprovalDecision::DenyWithFeedback(payload.feedback.unwrap_or_default())
        }
        _ => ApprovalDecision::Deny,
    };

    let (resolved_id, sender) = {
        let mut pending = handle.pending_approvals.lock().await;
        match payload.request_id {
            Some(req_id) => {
                let tx = pending.remove(&req_id);
                (tx.as_ref().map(|_| req_id), tx)
            }
            None => {
                let first_key = pending.keys().next().cloned();
                let tx = first_key.as_ref().and_then(|k| pending.remove(k));
                (tx.as_ref().and(first_key), tx)
            }
        }
    };
    drop(map);

    if let Some(tx) = sender {
        let _ = tx.send(dec);
    }
    if let Some(request_id) = resolved_id {
        state.emit_event(AppEvent::ApprovalResolved {
            request_id,
            session_id,
        });
    }

    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct ClarifyReq {
    request_id: Option<String>,
    answers: Vec<serde_json::Value>,
}

async fn resolve_clarify(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<ClarifyReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let map = state.sessions.lock().await;
    let handle = map
        .get(&session_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "session not active".into()))?;

    let answers: Vec<ClarifyAnswer> = payload
        .answers
        .into_iter()
        .map(|v| match v {
            serde_json::Value::String(s) => ClarifyAnswer {
                question: String::new(),
                answer: s,
                choice_index: None,
            },
            serde_json::Value::Array(arr) => ClarifyAnswer {
                question: String::new(),
                answer: arr
                    .into_iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
                    .join(", "),
                choice_index: None,
            },
            other => ClarifyAnswer {
                question: String::new(),
                answer: other.to_string(),
                choice_index: None,
            },
        })
        .collect();

    let resp = ClarifyResponse {
        answer: answers.first().map(|a| a.answer.clone()),
        choice_index: None,
        answers,
    };

    let (resolved_id, sender) = {
        let mut pending = handle.pending_clarifies.lock().await;
        match payload.request_id {
            Some(req_id) => {
                let tx = pending.remove(&req_id);
                (tx.as_ref().map(|_| req_id), tx)
            }
            None => {
                let first_key = pending.keys().next().cloned();
                let tx = first_key.as_ref().and_then(|k| pending.remove(k));
                (tx.as_ref().and(first_key), tx)
            }
        }
    };
    drop(map);

    if let Some(tx) = sender {
        let _ = tx.send(resp);
    }
    if let Some(request_id) = resolved_id {
        state.emit_event(AppEvent::ClarifyResolved {
            request_id,
            session_id,
        });
    }

    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct SudoReq {
    request_id: Option<String>,
    /// `Some(password)` answers the prompt; `None` (or a missing field) cancels it,
    /// which the sudo prompter surfaces as "no password" to the shell tool.
    password: Option<String>,
}

/// Pop the pending sudo sender for `request_id`, or the first pending one when the
/// caller did not name one (mirrors the approval/clarify resolvers).
fn take_pending_sudo(
    pending: &mut HashMap<String, oneshot::Sender<Option<String>>>,
    request_id: Option<String>,
) -> Option<oneshot::Sender<Option<String>>> {
    match request_id {
        Some(id) => pending.remove(&id),
        None => pending
            .keys()
            .next()
            .cloned()
            .and_then(|k| pending.remove(&k)),
    }
}

async fn resolve_sudo(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<SudoReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let map = state.sessions.lock().await;
    let handle = map
        .get(&session_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "session not active".into()))?;

    let (resolved_id, sender) = {
        let mut pending = handle.pending_sudos.lock().await;
        let resolved_key = payload
            .request_id
            .clone()
            .or_else(|| pending.keys().next().cloned());
        let tx = take_pending_sudo(&mut pending, payload.request_id);
        (tx.as_ref().and(resolved_key), tx)
    };
    drop(map);

    if let Some(tx) = sender {
        let _ = tx.send(payload.password);
    }
    if let Some(request_id) = resolved_id {
        state.emit_event(AppEvent::SudoResolved {
            request_id,
            session_id,
        });
    }

    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct AskQuestionReq {
    tool_name: Option<String>,
    target: Option<String>,
    question: String,
}

async fn ask_approval_question(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<AskQuestionReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (provider, model, provider_override) = {
        let cfg = state.config.read().await;
        let provider = cfg
            .tools
            .approval_provider
            .clone()
            .unwrap_or_else(|| cfg.model.provider.clone());
        let model = cfg
            .tools
            .approval_model
            .clone()
            .unwrap_or_else(|| cfg.model.default.clone());
        let pov = cfg.providers.get(&provider).cloned();
        (provider, model, pov)
    };

    let client = GenericProviderClient::new(
        provider.clone(),
        model,
        state.cred_manager.clone(),
        state.discovery.clone(),
        provider_override.as_ref(),
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let context = match (&payload.tool_name, &payload.target) {
        (Some(tool), Some(target)) => {
            format!(
                "The agent proposed tool call '{}' on target '{}'.",
                tool, target
            )
        }
        (Some(tool), None) => format!("The agent proposed tool call '{}'.", tool),
        (None, _) => "The agent is asking a clarifying question.".to_string(),
    };

    let prompt = format!(
        "{} User asks: '{}'. Explain concisely.",
        context, payload.question
    );

    let messages = vec![
        Message::system("You are Luna assistant answering questions about a pending tool execution before authorization."),
        Message::user(prompt),
    ];

    let resp = client
        .complete(&messages, &[], &harness_core::CompletionOptions::default())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "reply": resp.content.unwrap_or_default()
    })))
}

#[derive(Deserialize)]
struct ProvidersQuery {
    session_id: Option<String>,
}

async fn get_providers(
    State(state): State<Arc<WebState>>,
    Query(query): Query<ProvidersQuery>,
) -> Result<Json<Vec<GuiProviderInfo>>, (StatusCode, String)> {
    Ok(Json(
        build_providers_snapshot(&state, query.session_id.as_deref()).await,
    ))
}

#[derive(Deserialize)]
struct RefreshProviderQuery {
    credential_id: Option<String>,
    force: Option<bool>,
}

async fn refresh_provider_models(
    State(state): State<Arc<WebState>>,
    Path(provider_id): Path<String>,
    Query(query): Query<RefreshProviderQuery>,
) -> Result<Json<Vec<String>>, (StatusCode, String)> {
    let force = query.force.unwrap_or(true);
    let models = if let Some(cid) = query.credential_id.as_deref().filter(|s| !s.is_empty()) {
        state
            .discovery
            .get_models_for_credential(&provider_id, &state.cred_manager, cid, force)
            .await
    } else {
        state
            .discovery
            .get_models(&provider_id, &state.cred_manager, force)
            .await
    }
    .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(models))
}

#[derive(Deserialize)]
struct WarmProviderReq {
    model: Option<String>,
    session_id: Option<String>,
}

async fn warm_provider(
    State(state): State<Arc<WebState>>,
    Path(provider_id): Path<String>,
    body: Option<Json<WarmProviderReq>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let driver =
        harness_providers::HeadlessDriver::from_provider_id(&provider_id).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("'{provider_id}' is not a headless CLI provider"),
            )
        })?;
    let req = body.map(|Json(r)| r);
    let sid = req
        .as_ref()
        .and_then(|r| r.session_id.clone())
        .unwrap_or_else(|| "default".to_string());
    let model = req.and_then(|r| r.model).filter(|m| !m.trim().is_empty());
    let cwd = state.effective_workspace_root(Some(&sid)).await;
    let pool = harness_providers::WarmPool::global();
    pool.set_session_cwd(&sid, cwd.clone());
    pool.spawn_warm(driver, sid, cwd, model, None);
    Ok(Json(serde_json::json!({
        "provider_id": provider_id,
        "status": pool.status(driver).badge(),
    })))
}

#[derive(Deserialize)]
struct SetDefaultModelReq {
    provider: String,
    model: String,
    session_id: Option<String>,
    scope: Option<String>,
    target: Option<String>,
}

async fn set_default_model(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<SetDefaultModelReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let scope = payload.scope.as_deref().unwrap_or("session");
    let target = payload.target.as_deref().unwrap_or("session");
    let is_global =
        scope == "global" || target == "default" || target == "bgsaver" || target == "approval";

    if is_global || payload.session_id.is_none() {
        let mut cfg = state.config.write().await;
        match target {
            "compact" => {
                cfg.agent.compaction_provider = Some(payload.provider.clone());
                cfg.agent.compaction_model = Some(payload.model.clone());
            }
            "bgsaver" => {
                cfg.memory.background_provider = Some(payload.provider.clone());
                cfg.memory.background_model = Some(payload.model.clone());
            }
            "approval" => {
                cfg.tools.approval_provider = Some(payload.provider.clone());
                cfg.tools.approval_model = Some(payload.model.clone());
            }
            _ => {
                cfg.model.provider = payload.provider.clone();
                cfg.model.default = payload.model.clone();
            }
        }
        let path = harness_core::config::config_file_path();
        let yaml = harness_core::config::serialize_config_for_file(&cfg, &path, false)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        drop(cfg);

        if let Some(parent) = path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        tokio::fs::write(&path, yaml)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    let cfg_snap = state.config.read().await.clone();

    if let Some(sid) = payload.session_id.as_deref() {
        match target {
            "compact" => {
                let _ = state
                    .store
                    .set_compact_model(sid, &payload.provider, &payload.model)
                    .await;
                if let Some(h) = state.sessions.lock().await.get(sid).cloned() {
                    let mut rt = h.runtime.lock().await;
                    rt.compact_provider = Some(payload.provider.clone());
                    rt.compact_model = Some(payload.model.clone());
                    if let Ok(client) = GenericProviderClient::new(
                        payload.provider.clone(),
                        payload.model.clone(),
                        state.cred_manager.clone(),
                        state.discovery.clone(),
                        cfg_snap.providers.get(&payload.provider),
                    ) {
                        let setup = CompactionSetup {
                            provider: Arc::new(client.with_session_id(sid))
                                as Arc<dyn ModelProvider>,
                            model: payload.model.clone(),
                        };
                        rt.agent.lock().await.set_compaction(Some(setup));
                    }
                }
            }
            "bgsaver" => {
                if let Some(h) = state.sessions.lock().await.get(sid).cloned() {
                    let rt = h.runtime.lock().await;
                    if cfg_snap.memory.mode.is_background() {
                        let mem_dyn: Arc<dyn MemoryEngine> = rt.memory.clone();
                        let notes_dyn: Arc<dyn NotesEngine> = rt.notes.clone();
                        if let Ok(saver) = build_saver_for(
                            &cfg_snap,
                            &mem_dyn,
                            notes_dyn,
                            &payload.provider,
                            &payload.model,
                            sid,
                            rt.cred_manager.clone(),
                            rt.discovery.clone(),
                        ) {
                            rt.agent
                                .lock()
                                .await
                                .set_background_saver(Some(Arc::new(saver)));
                        }
                    }
                }
            }
            "approval" => {
                if let Some(h) = state.sessions.lock().await.get(sid).cloned() {
                    // Rebuild the live decider from the just-saved global pair so `auto`
                    // judging starts working without a reopen, then wake anything parked
                    // behind the send gate.
                    let rt_inner = h.runtime.lock().await;
                    rt_inner.refresh_decider(&cfg_snap);
                    drop(rt_inner);
                    if let Some(next) = crate::state::pop_next_turn_prompt(&h).await {
                        if h.turn_running
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            spawn_session_turn(
                                state.clone(),
                                sid.to_string(),
                                h.clone(),
                                SessionTurnInput::Prompt(next),
                            );
                        }
                    }
                }
            }
            _ => {
                let _ = state
                    .store
                    .set_model(sid, &payload.provider, &payload.model)
                    .await;
                if let Some(h) = state.sessions.lock().await.get(sid).cloned() {
                    let mut rt = h.runtime.lock().await;
                    if let Ok(client) = GenericProviderClient::new(
                        payload.provider.clone(),
                        payload.model.clone(),
                        state.cred_manager.clone(),
                        state.discovery.clone(),
                        cfg_snap.providers.get(&payload.provider),
                    ) {
                        let (quota_recovery, quota_hit_callback) =
                            harness_app::runtime::build_zen_free_recovery(
                                &cfg_snap,
                                &rt.usage,
                                &payload.provider,
                            );
                        rt.quota_recovery = quota_recovery;
                        let client = Arc::new(
                            client
                                .with_session_id(sid)
                                .with_ip_segment_store(rt.usage.ip_segment_store())
                                .with_quota_hit_callback(quota_hit_callback),
                        );
                        let window = harness_app::context_window::context_window(
                            &cfg_snap,
                            &state.discovery,
                            &payload.provider,
                            &payload.model,
                        ) as usize;
                        rt.current_provider = payload.provider.clone();
                        rt.current_model = payload.model.clone();
                        let mut ag = rt.agent.lock().await;
                        ag.set_provider(client.clone());
                        ag.set_context_window(Some(window));
                        drop(ag);
                        // Delegated children follow the live model, not the one the tool was
                        // built with.
                        rt.delegate_tool.set_provider(client);
                    }
                }
                state.emit_event(AppEvent::ModelChanged {
                    session_id: sid.to_string(),
                    provider: payload.provider.clone(),
                    model: payload.model.clone(),
                });
            }
        }
    } else if target == "default" {
        state.invalidate_idle_sessions().await;
    }

    Ok(Json(serde_json::json!({
        "provider": payload.provider,
        "model": payload.model,
        "scope": scope,
        "target": target,
    })))
}

#[derive(Deserialize)]
struct BrowseWorkspaceQuery {
    path: Option<String>,
}

#[derive(Serialize)]
struct WorkspaceEntryDto {
    name: String,
    path: String,
}

async fn browse_workspace(
    State(state): State<Arc<WebState>>,
    Query(query): Query<BrowseWorkspaceQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let home = Some(harness_core::config::home_dir());
    let current = match query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if raw == "~" || raw.starts_with("~/") {
                if let Some(ref h) = home {
                    if raw == "~" {
                        h.clone()
                    } else {
                        h.join(raw.trim_start_matches("~/"))
                    }
                } else {
                    std::path::PathBuf::from(raw)
                }
            } else {
                std::path::PathBuf::from(raw)
            }
        }
        None => state.config.read().await.paths.workspace_root.clone(),
    };

    let canonical = current.canonicalize().unwrap_or(current);
    if !canonical.is_dir() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Not a directory: {}", canonical.display()),
        ));
    }

    let mut entries = Vec::new();
    if let Ok(read_dir) = std::fs::read_dir(&canonical) {
        for entry in read_dir.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    if !name.starts_with('.') {
                        entries.push(WorkspaceEntryDto {
                            name: name.to_string(),
                            path: p.display().to_string(),
                        });
                    }
                }
            }
        }
    }
    entries.sort_by_key(|a| a.name.to_lowercase());

    let parent = canonical.parent().map(|p| p.display().to_string());
    Ok(Json(serde_json::json!({
        "current": canonical.display().to_string(),
        "parent": parent,
        "home": home.map(|h| h.display().to_string()),
        "entries": entries,
    })))
}

#[derive(Deserialize)]
struct SetWorkspaceReq {
    path: Option<String>,
    scope: Option<String>,
    reset: Option<bool>,
    session_id: Option<String>,
}

async fn set_workspace(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<SetWorkspaceReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let is_reset = payload.reset.unwrap_or(false);
    let is_global = payload.scope.as_deref() == Some("global");
    let sid_opt = payload
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let canonical = if is_reset {
        if is_global || sid_opt.is_none() {
            state.launch_workspace_root.clone()
        } else {
            state.config.read().await.paths.workspace_root.clone()
        }
    } else {
        let raw = payload.path.as_deref().map(str::trim).unwrap_or("");
        if raw.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "Workspace path cannot be empty".into(),
            ));
        }
        let candidate = if raw == "~" || raw.starts_with("~/") {
            let h = harness_core::config::home_dir();
            if raw == "~" {
                h
            } else {
                h.join(raw.trim_start_matches("~/"))
            }
        } else {
            std::path::PathBuf::from(raw)
        };

        if !candidate.is_dir() {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("Directory does not exist: {}", candidate.display()),
            ));
        }

        harness_core::fsutil::canonicalize(&candidate)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    };

    if is_global {
        let mut cfg = state.config.write().await;
        cfg.paths.workspace_root = canonical.clone();
        let path = harness_core::config::config_file_path();
        if is_reset {
            harness_core::config::clear_workspace_root_in_file(&path).map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("could not clear the workspace root: {e}"),
                )
            })?;
        } else {
            let yaml = harness_core::config::serialize_config_for_file(&cfg, &path, true)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, yaml).map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("could not persist the workspace root: {e}"),
                )
            })?;
        }
        drop(cfg);
        if let Some(sid) = sid_opt {
            state.session_workspaces.write().await.remove(sid);
            harness_providers::WarmPool::global().set_session_cwd(sid, canonical.clone());
        }
        state.invalidate_idle_sessions().await;
    } else if let Some(sid) = sid_opt {
        if is_reset {
            state.session_workspaces.write().await.remove(sid);
        } else {
            state
                .session_workspaces
                .write()
                .await
                .insert(sid.to_string(), canonical.clone());
        }
        harness_providers::WarmPool::global().set_session_cwd(sid, canonical.clone());
        state.invalidate_idle_session(sid).await;
    } else {
        let mut cfg = state.config.write().await;
        cfg.paths.workspace_root = canonical.clone();
        drop(cfg);
        state.invalidate_idle_sessions().await;
    }

    Ok(Json(serde_json::json!({
        "workspace_root": canonical.display().to_string(),
    })))
}

#[derive(Deserialize)]
struct SaveCredentialReq {
    provider: String,
    api_key: String,
    label: Option<String>,
    is_priority: Option<bool>,
}

async fn save_credential(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<SaveCredentialReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let label = payload
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}-web", payload.provider));
    state
        .cred_manager
        .add_credential(
            &payload.provider,
            &label,
            &payload.api_key,
            payload.is_priority.unwrap_or(true),
        )
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::OK)
}

async fn list_plugins(
    State(state): State<Arc<WebState>>,
) -> Result<Json<Vec<PluginSummary>>, (StatusCode, String)> {
    Ok(Json(state.plugin_manager.list_summaries()))
}

async fn create_plugin_from_spec(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<PluginBuilderSpec>,
) -> Result<StatusCode, (StatusCode, String)> {
    state
        .plugin_manager
        .install_from_builder(&payload)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    state.sync_plugins_after_change().await;
    Ok(StatusCode::OK)
}

async fn toggle_plugin(
    State(state): State<Arc<WebState>>,
    Path(plugin_id): Path<String>,
    Json(payload): Json<serde_json::Value>,
) -> Result<StatusCode, (StatusCode, String)> {
    let enabled = payload
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    state
        .plugin_manager
        .set_enabled(&plugin_id, enabled)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    state.sync_plugins_after_change().await;
    Ok(StatusCode::OK)
}

async fn delete_plugin(
    State(state): State<Arc<WebState>>,
    Path(plugin_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    if let Some(summary) = state.plugin_manager.get_summary(&plugin_id) {
        if summary.builtin {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("cannot delete built-in plugin '{plugin_id}'"),
            ));
        }
    }
    state
        .plugin_manager
        .remove(&plugin_id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    state.sync_plugins_after_change().await;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct VoiceCompanionHistoryItem {
    role: String,
    content: String,
}

#[derive(Deserialize)]
struct VoiceCompanionReq {
    message: String,
    #[serde(default)]
    history: Vec<VoiceCompanionHistoryItem>,
    provider: Option<String>,
    model: Option<String>,
}

#[derive(Serialize)]
struct VoiceCompanionResp {
    reply: String,
    dispatched_prompt: Option<String>,
}

fn build_voice_workspace_context(workspace_root: &std::path::Path) -> String {
    let mut parts = Vec::new();
    parts.push(format!("Workspace root: {}", workspace_root.display()));

    if let Ok(entries) = std::fs::read_dir(workspace_root) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    return None;
                }
                let suffix = if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    "/"
                } else {
                    ""
                };
                Some(format!("{name}{suffix}"))
            })
            .collect();
        names.sort();
        names.truncate(40);
        if !names.is_empty() {
            parts.push(format!("Top-level entries: {}", names.join(", ")));
        }
    }

    for doc in ["AGENTS.md", "CLAUDE.md", "README.md"] {
        let p = workspace_root.join(doc);
        if let Ok(text) = std::fs::read_to_string(&p) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                let snippet: String = trimmed.chars().take(1500).collect();
                parts.push(format!("{doc} snippet:\n{snippet}"));
                break;
            }
        }
    }

    parts.join("\n")
}

fn read_workspace_snippet(
    workspace_root: &std::path::Path,
    rel_path: &str,
    start_line: usize,
    end_line: usize,
) -> Result<String, String> {
    let candidate = std::path::Path::new(rel_path);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        workspace_root.join(candidate)
    };
    let canonical_root = workspace_root
        .canonicalize()
        .map_err(|e| format!("workspace error: {e}"))?;
    let canonical_target = joined
        .canonicalize()
        .map_err(|e| format!("cannot open '{rel_path}': {e}"))?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(format!("path '{rel_path}' is outside the workspace"));
    }
    let content =
        std::fs::read_to_string(&canonical_target).map_err(|e| format!("read error: {e}"))?;
    let start = start_line.max(1);
    let end = end_line.max(start).min(start + 119);
    let lines: Vec<String> = content
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let ln = idx + 1;
            if ln >= start && ln <= end {
                Some(format!("{ln}: {line}"))
            } else {
                None
            }
        })
        .collect();
    if lines.is_empty() {
        Ok("(empty range)".to_string())
    } else {
        Ok(lines.join("\n"))
    }
}

async fn voice_companion_turn(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<VoiceCompanionReq>,
) -> Result<Json<VoiceCompanionResp>, (StatusCode, String)> {
    let user_msg = payload.message.trim();
    if user_msg.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty voice message".to_string()));
    }

    let (provider, model, provider_override, workspace_root) = {
        let cfg = state.config.read().await;
        let provider = payload
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| cfg.memory.background_provider.clone())
            .or_else(|| cfg.agent.compaction_provider.clone())
            .unwrap_or_else(|| cfg.model.provider.clone());
        let model = payload
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| cfg.memory.background_model.clone())
            .or_else(|| cfg.agent.compaction_model.clone())
            .unwrap_or_else(|| cfg.model.default.clone());
        let pov = cfg.providers.get(&provider).cloned();
        (provider, model, pov, cfg.paths.workspace_root.clone())
    };

    let client = GenericProviderClient::new(
        provider,
        model,
        state.cred_manager.clone(),
        state.discovery.clone(),
        provider_override.as_ref(),
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Main session digest (status + recent turns) so Luna Voice shares context.
    let main_running = {
        let map = state.sessions.lock().await;
        map.get(&session_id)
            .map(|h| h.turn_running.load(Ordering::SeqCst))
            .unwrap_or(false)
    };
    let mut recent_digest = Vec::new();
    if let Ok(outcome) = state.store.replay(&session_id, 24).await {
        for sm in outcome.history.iter().rev() {
            let msg = &sm.message;
            if recent_digest.len() >= 8 {
                break;
            }
            if !matches!(msg.role, Role::User | Role::Assistant) {
                continue;
            }
            let text = msg.content.as_deref().unwrap_or("").trim();
            if text.is_empty() {
                continue;
            }
            let who = if msg.role == Role::User {
                "User"
            } else {
                "Main Luna"
            };
            let short: String = text.chars().take(350).collect();
            recent_digest.push(format!("{who}: {short}"));
        }
        recent_digest.reverse();
    }

    let ws_context = build_voice_workspace_context(&workspace_root);
    let session_context = if recent_digest.is_empty() {
        format!(
            "Main session status: {}. No prior messages yet.",
            if main_running { "running" } else { "idle" }
        )
    } else {
        format!(
            "Main session status: {}.\nRecent main session turns:\n{}",
            if main_running { "running" } else { "idle" },
            recent_digest.join("\n")
        )
    };

    let system_prompt = format!(
        "You are Luna, an interactive voice companion running alongside the user's main Luna agent.\n\
         Your job is to talk naturally with the user, exchange ideas, brainstorm, inspect project context when helpful, \
         and help shape clear tasks before sending them to the main agent.\n\n\
         Rules for spoken replies:\n\
         - Reply in 1 to 3 concise, conversational sentences suitable for text-to-speech.\n\
         - Do NOT use markdown formatting, bullet lists, or code blocks.\n\
         - Only call `dispatch_to_agent` when the user asks you to send/execute/apply/run the task or clearly agrees to proceed. \
         When dispatching, write a clear, self-contained prompt for the main agent and briefly confirm to the user.\n\n\
         Project Context:\n{ws_context}\n\n\
         Active Main Session:\n{session_context}"
    );

    let mut messages = vec![Message::system(system_prompt)];
    for h in payload.history.iter().rev().take(12).rev() {
        let content = h.content.trim();
        if content.is_empty() {
            continue;
        }
        if h.role.eq_ignore_ascii_case("assistant") {
            messages.push(Message::assistant(content));
        } else {
            messages.push(Message::user(content));
        }
    }
    messages.push(Message::user(user_msg));

    let tools = vec![
        ToolDefinition {
            name: "read_workspace_file".to_string(),
            description: "Read lines from a file in the project workspace (read-only) to answer questions accurately.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative path from workspace root" },
                    "start_line": { "type": "integer", "description": "1-based start line (default 1)" },
                    "end_line": { "type": "integer", "description": "1-based end line (default start_line + 80)" }
                },
                "required": ["path"]
            }),
        },
        ToolDefinition {
            name: "dispatch_to_agent".to_string(),
            description: "Send a clear, well-discussed prompt/command to the main Luna agent session for execution.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "The complete, self-contained prompt for the main Luna agent" }
                },
                "required": ["prompt"]
            }),
        },
    ];

    let mut dispatched_prompt: Option<String> = None;
    let mut final_reply = String::new();
    let opts = harness_core::CompletionOptions::default();

    for _step in 0..4 {
        let resp = client
            .complete(&messages, &tools, &opts)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        if resp.tool_calls.is_empty() {
            final_reply = resp.content.unwrap_or_default().trim().to_string();
            break;
        }

        messages.push(Message::assistant_with_tools(resp.tool_calls.clone()));
        for tc in resp.tool_calls {
            let result = match tc.name.as_str() {
                "read_workspace_file" => {
                    let path = tc
                        .arguments
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let start = tc
                        .arguments
                        .get("start_line")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1) as usize;
                    let end = tc
                        .arguments
                        .get("end_line")
                        .and_then(|v| v.as_u64())
                        .unwrap_or((start + 80) as u64) as usize;
                    match read_workspace_snippet(&workspace_root, path, start, end) {
                        Ok(out) => ToolResult::success(tc.id, out),
                        Err(err) => ToolResult::error(tc.id, err),
                    }
                }
                "dispatch_to_agent" => {
                    let prompt = tc
                        .arguments
                        .get("prompt")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if prompt.is_empty() {
                        ToolResult::error(tc.id, "prompt cannot be empty")
                    } else {
                        match state.get_or_open_session(&session_id, None).await {
                            Ok(handle) => {
                                if handle
                                    .turn_running
                                    .compare_exchange(
                                        false,
                                        true,
                                        Ordering::SeqCst,
                                        Ordering::SeqCst,
                                    )
                                    .is_err()
                                {
                                    let mut q = handle.queued_messages.lock().await;
                                    if q.len() >= 20 {
                                        ToolResult::error(tc.id, "main session queue is full")
                                    } else {
                                        q.push_back(prompt.clone());
                                        drop(q);
                                        if handle
                                            .turn_running
                                            .compare_exchange(
                                                false,
                                                true,
                                                Ordering::SeqCst,
                                                Ordering::SeqCst,
                                            )
                                            .is_ok()
                                        {
                                            if let Some(next) =
                                                crate::state::pop_next_turn_prompt(&handle).await
                                            {
                                                spawn_session_turn(
                                                    state.clone(),
                                                    session_id.clone(),
                                                    handle,
                                                    SessionTurnInput::Prompt(next),
                                                );
                                            } else {
                                                handle.turn_running.store(false, Ordering::SeqCst);
                                            }
                                        }
                                        dispatched_prompt = Some(prompt);
                                        ToolResult::success(
                                            tc.id,
                                            "Queued prompt for the main Luna agent (currently busy).",
                                        )
                                    }
                                } else {
                                    spawn_session_turn(
                                        state.clone(),
                                        session_id.clone(),
                                        handle,
                                        SessionTurnInput::Prompt(prompt.clone()),
                                    );
                                    dispatched_prompt = Some(prompt);
                                    ToolResult::success(
                                        tc.id,
                                        "Dispatched prompt to the main Luna agent.",
                                    )
                                }
                            }
                            Err(err) => ToolResult::error(tc.id, format!("session error: {err}")),
                        }
                    }
                }
                other => ToolResult::error(tc.id, format!("unknown tool '{other}'")),
            };
            messages.push(Message::tool(result));
        }
    }

    if final_reply.is_empty() {
        final_reply = if dispatched_prompt.is_some() {
            "Got it, I've sent that over to Luna to handle.".to_string()
        } else {
            "I'm listening — what are you thinking?".to_string()
        };
    }

    Ok(Json(VoiceCompanionResp {
        reply: final_reply,
        dispatched_prompt,
    }))
}

#[derive(Deserialize)]
struct VoiceTtsReq {
    text: String,
    provider: Option<String>,
    voice_name: Option<String>,
    model: Option<String>,
}

#[derive(Serialize)]
struct VoiceTtsResp {
    audio_base64: String,
    sample_rate: u32,
    channels: u16,
    mime: String,
}

#[derive(Deserialize)]
struct VoiceSttReq {
    audio_base64: String,
    mime: Option<String>,
    provider: Option<String>,
    model: Option<String>,
}

#[derive(Serialize)]
struct VoiceSttResp {
    text: String,
}

async fn resolve_voice_api_key(
    state: &WebState,
    provider: &str,
    env_names: &[&str],
) -> Option<String> {
    let creds = state.cred_manager.get_credentials(provider).await;
    for priority_pass in [true, false] {
        for c in &creds {
            if c.is_priority != priority_pass {
                continue;
            }
            let trimmed = c.api_key.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('{') {
                return Some(trimmed.to_string());
            }
        }
    }
    for env_name in env_names {
        if let Ok(k) = std::env::var(env_name) {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

async fn voice_tts_handler(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<VoiceTtsReq>,
) -> Result<Json<VoiceTtsResp>, (StatusCode, String)> {
    use base64::Engine as _;

    let text = payload.text.trim();
    if text.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty tts text".to_string()));
    }

    let (cfg_provider, cfg_voice, cfg_model) = {
        let cfg = state.config.read().await;
        (
            cfg.voice.provider.clone(),
            cfg.voice.voice_name.clone(),
            cfg.voice.tts_model.clone(),
        )
    };

    let provider = payload
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg_provider)
        .to_lowercase();
    let voice_name = payload
        .voice_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg_voice)
        .to_string();
    let model_override = payload
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(cfg_model);

    let client = &state.http_client;

    if provider == "openai" {
        let key = resolve_voice_api_key(&state, "openai", &["OPENAI_API_KEY"])
            .await
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "No OpenAI API key configured. Add it in Settings -> Voice or Accounts."
                        .to_string(),
                )
            })?;
        let model = if model_override.is_empty() {
            "tts-1".to_string()
        } else {
            model_override
        };
        let voice = match voice_name.to_lowercase().as_str() {
            "alloy" | "ash" | "coral" | "echo" | "fable" | "onyx" | "nova" | "sage" | "shimmer" => {
                voice_name.to_lowercase()
            }
            _ => "nova".to_string(),
        };
        let resp = client
            .post("https://api.openai.com/v1/audio/speech")
            .timeout(std::time::Duration::from_secs(30))
            .bearer_auth(key)
            .json(&serde_json::json!({
                "model": model,
                "input": text,
                "voice": voice,
                "response_format": "pcm"
            }))
            .send()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err((
                StatusCode::BAD_GATEWAY,
                format!("OpenAI TTS {status}: {body}"),
            ));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
        return Ok(Json(VoiceTtsResp {
            audio_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
            sample_rate: 24_000,
            channels: 1,
            mime: "audio/pcm".to_string(),
        }));
    }

    // Default API TTS: Google AI Studio (Gemini)
    let key = resolve_voice_api_key(&state, "gemini", &["GEMINI_API_KEY", "GOOGLE_API_KEY"])
        .await
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "No Google AI Studio (Gemini) API key configured. Add it in Settings -> Voice or Accounts."
                    .to_string(),
            )
        })?;
    let model = if model_override.is_empty() {
        "gemini-2.5-flash-preview-tts".to_string()
    } else {
        model_override
    };
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={key}"
    );
    let body = serde_json::json!({
        "contents": [{
            "role": "user",
            "parts": [{ "text": text }]
        }],
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {
                "voiceConfig": {
                    "prebuiltVoiceConfig": {
                        "voiceName": voice_name
                    }
                }
            }
        }
    });
    let resp = client
        .post(&url)
        .timeout(std::time::Duration::from_secs(30))
        .json(&body)
        .send()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("Gemini TTS {status}: {err_body}"),
        ));
    }
    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let inline = json
        .pointer("/candidates/0/content/parts/0/inlineData")
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "Gemini TTS returned no audio".to_string(),
            )
        })?;
    let data = inline
        .get("data")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mime = inline
        .get("mimeType")
        .and_then(|v| v.as_str())
        .unwrap_or("audio/pcm;rate=24000")
        .to_string();
    let sample_rate = mime
        .split(';')
        .find_map(|part| part.trim().strip_prefix("rate="))
        .and_then(|r| r.parse::<u32>().ok())
        .unwrap_or(24_000);

    Ok(Json(VoiceTtsResp {
        audio_base64: data,
        sample_rate,
        channels: 1,
        mime,
    }))
}

async fn voice_stt_handler(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<VoiceSttReq>,
) -> Result<Json<VoiceSttResp>, (StatusCode, String)> {
    use base64::Engine as _;

    let audio_bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.audio_base64.trim())
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid audio base64: {e}"),
            )
        })?;
    if audio_bytes.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty audio".to_string()));
    }

    let (cfg_provider, cfg_model) = {
        let cfg = state.config.read().await;
        (cfg.voice.provider.clone(), cfg.voice.stt_model.clone())
    };
    let provider = payload
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg_provider)
        .to_lowercase();
    let model_override = payload
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(cfg_model);
    let mime = payload.mime.unwrap_or_else(|| "audio/wav".to_string());

    let client = &state.http_client;

    if provider == "groq" || provider == "openai" {
        let (key, url, default_model) = if provider == "groq" {
            (
                resolve_voice_api_key(&state, "groq", &["GROQ_API_KEY"]).await,
                "https://api.groq.com/openai/v1/audio/transcriptions",
                "whisper-large-v3-turbo",
            )
        } else {
            (
                resolve_voice_api_key(&state, "openai", &["OPENAI_API_KEY"]).await,
                "https://api.openai.com/v1/audio/transcriptions",
                "whisper-1",
            )
        };
        let key = key.ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!(
                    "No {provider} API key configured. Add it in Settings -> Voice or Accounts."
                ),
            )
        })?;
        let model = if model_override.is_empty() {
            default_model.to_string()
        } else {
            model_override
        };
        let part = reqwest::multipart::Part::bytes(audio_bytes)
            .file_name("speech.wav")
            .mime_str(&mime)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .part("file", part)
            .text("model", model);
        let resp = client
            .post(url)
            .timeout(std::time::Duration::from_secs(30))
            .bearer_auth(key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err((
                StatusCode::BAD_GATEWAY,
                format!("{provider} STT {status}: {err_body}"),
            ));
        }
        let json: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
        let text = json
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        return Ok(Json(VoiceSttResp { text }));
    }

    // Default API STT: Google AI Studio (Gemini)
    let key = resolve_voice_api_key(&state, "gemini", &["GEMINI_API_KEY", "GOOGLE_API_KEY"])
        .await
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "No Google AI Studio (Gemini) API key configured. Add it in Settings -> Voice or Accounts."
                    .to_string(),
            )
        })?;
    let model = if model_override.is_empty() {
        "gemini-2.5-flash".to_string()
    } else {
        model_override
    };
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={key}"
    );
    let body = serde_json::json!({
        "contents": [{
            "role": "user",
            "parts": [
                {
                    "inlineData": {
                        "mimeType": mime,
                        "data": base64::engine::general_purpose::STANDARD.encode(&audio_bytes)
                    }
                },
                {
                    "text": "Transcribe the user's speech verbatim. Output only the spoken words with no extra commentary."
                }
            ]
        }]
    });
    let resp = client
        .post(&url)
        .timeout(std::time::Duration::from_secs(30))
        .json(&body)
        .send()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("Gemini STT {status}: {err_body}"),
        ));
    }
    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let text = json
        .pointer("/candidates/0/content/parts/0/text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(Json(VoiceSttResp { text }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_pending_sudo_pops_by_request_id() {
        let (tx1, mut rx1) = oneshot::channel::<Option<String>>();
        let (tx2, _rx2) = oneshot::channel::<Option<String>>();
        let mut pending = HashMap::from([("req-1".to_string(), tx1), ("req-2".to_string(), tx2)]);

        let taken = take_pending_sudo(&mut pending, Some("req-1".to_string()))
            .expect("named request resolves");
        taken.send(Some("hunter2".to_string())).unwrap();
        assert_eq!(rx1.try_recv(), Ok(Some("hunter2".to_string())));
        assert_eq!(pending.len(), 1);

        // Unknown id resolves nothing and leaves the rest untouched.
        assert!(take_pending_sudo(&mut pending, Some("nope".to_string())).is_none());
        assert_eq!(pending.len(), 1);
    }

    #[test]
    fn take_pending_sudo_without_id_pops_first_and_cancel_sends_none() {
        let (tx, mut rx) = oneshot::channel::<Option<String>>();
        let mut pending = HashMap::from([("req-1".to_string(), tx)]);

        let taken = take_pending_sudo(&mut pending, None).expect("sole pending resolves");
        taken.send(None).unwrap();
        assert_eq!(rx.try_recv(), Ok(None));
        assert!(pending.is_empty());
        assert!(take_pending_sudo(&mut pending, None).is_none());
    }

    #[test]
    fn session_turn_input_query_for_continue_is_the_slash_word() {
        assert_eq!(SessionTurnInput::Continue.query(), "/continue");
        assert_eq!(SessionTurnInput::Prompt("hello".into()).query(), "hello");
    }

    #[test]
    fn message_to_dto_carries_seq_summary_and_compacted_flags() {
        use harness_core::{Message, Role};
        let mut folded = Message::user("one");
        folded.role = Role::User;
        let dto = message_to_dto(7, false, true, folded);
        assert_eq!(dto.seq, 7);
        assert!(!dto.is_summary);
        assert!(dto.is_compacted, "folded turns are marked, not hidden");
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["seq"], 7);
        assert_eq!(json["is_compacted"], true);

        let summary = message_to_dto(9, true, false, Message::system("checkpoint"));
        assert!(summary.is_summary);
        assert!(!summary.is_compacted, "the checkpoint itself is not folded");
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["is_summary"], true);
        assert!(json.get("is_compacted").is_none(), "live rows stay lean");
    }
}
