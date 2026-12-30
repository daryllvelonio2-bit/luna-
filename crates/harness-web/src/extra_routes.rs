use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use harness_app::events::AppEvent;
use harness_app::memory_writer::build_saver_for;
use harness_core::config::{
    config_file_path, validate_worker_name, MemoryMode, ProviderOverride, ThemeMode, WorkerProfile,
};
use harness_core::profiles::{
    catalog as profile_catalog, default_profile, load as load_profile, paths_for, profile_dir,
    resolve_custom_profile_dir, validate_name as validate_profile_name, DEFAULT_PROFILE,
    PROFILE_FILE,
};
use harness_core::tools::todo::{read_snapshot as read_todo_snapshot, TodoListTool};
use harness_core::usage::{GroupBy, UsageFilter, UsageLedger};
use harness_core::PriorityInstruction;
use harness_core::{
    CompactionSetup, GoalRunState, GoalVerdict, MemoryEngine, ModelProvider, NotesEngine,
    ReasoningEffort, SessionStore, Tool,
};
use harness_providers::{
    build_http_client, detect_antigravity_credentials, detect_codex_credentials,
    detect_opencode_credentials_detailed, fetch_tokenharbor_pool_usage, get_provider_catalog,
    resolve_descriptor, store_antigravity_credentials, GenericProviderClient, RotationStrategy,
};

use crate::state::{ActiveGoalHandle, WebGoalStatus, WebState};

mod heartbeat;
use heartbeat::get_heartbeat;
mod skills_update;
use skills_update::{apply_update, get_pinned_skills, get_update_status, pin_skills, unpin_skill};

pub fn extra_router() -> Router<Arc<WebState>> {
    Router::new()
        // Credentials & accounts
        .route("/api/credentials", get(list_credentials))
        .route(
            "/api/credentials/{provider}/{credential_id}",
            delete(remove_credential),
        )
        .route(
            "/api/credentials/{provider}/priority",
            post(set_priority_credential).delete(clear_priority_credential),
        )
        .route(
            "/api/credentials/{provider}/strategy",
            post(set_rotation_strategy),
        )
        .route("/api/credentials/reset-cooldowns", post(reset_cooldowns))
        .route("/api/credentials/import", post(import_credentials))
        .route("/api/providers/custom", post(add_custom_provider))
        .route(
            "/api/providers/custom/{provider_id}",
            delete(remove_custom_provider),
        )
        // Session controls, state, mode, reasoning, compaction, summarize, memory scope
        .route("/api/sessions/{session_id}/state", get(get_session_state))
        .route("/api/sessions/{session_id}/mode", post(set_session_mode))
        .route(
            "/api/sessions/{session_id}/approvals",
            post(set_session_approvals),
        )
        .route(
            "/api/sessions/{session_id}/reasoning",
            post(set_session_reasoning),
        )
        .route(
            "/api/sessions/{session_id}/config",
            post(set_session_config),
        )
        .route(
            "/api/sessions/{session_id}/tui-output",
            post(set_session_tui_output),
        )
        .route("/api/sessions/{session_id}/compact", post(compact_session))
        .route(
            "/api/sessions/{session_id}/compaction-model",
            post(set_session_compaction_model),
        )
        .route(
            "/api/sessions/{session_id}/summarize",
            post(summarize_session),
        )
        .route(
            "/api/sessions/{session_id}/remember",
            post(remember_session),
        )
        .route(
            "/api/sessions/{session_id}/memory-scope",
            post(set_memory_scope),
        )
        // Session todos
        .route(
            "/api/sessions/{session_id}/todos",
            get(get_todos).post(mutate_todo),
        )
        // Checkpoints: diff & rewind
        .route(
            "/api/sessions/{session_id}/checkpoints",
            get(list_checkpoints),
        )
        .route("/api/sessions/{session_id}/rewind", post(rewind_checkpoint))
        .route("/api/sessions/{session_id}/file", get(read_session_file))
        // Goal loop, subagents, background jobs, workers
        .route("/api/sessions/{session_id}/goal", post(manage_goal))
        .route("/api/sessions/{session_id}/tasks", get(list_tasks))
        .route(
            "/api/sessions/{session_id}/tasks/{task_id}/kill",
            post(kill_task),
        )
        .route(
            "/api/sessions/{session_id}/tasks/{task_id}/control",
            post(control_task),
        )
        .route("/api/sessions/{session_id}/jobs", get(list_jobs))
        .route(
            "/api/sessions/{session_id}/jobs/{job_id}/poll",
            get(poll_job),
        )
        .route(
            "/api/sessions/{session_id}/jobs/{job_id}/kill",
            post(kill_job),
        )
        .route(
            "/api/sessions/{session_id}/jobs/detach",
            post(detach_running_job),
        )
        .route(
            "/api/sessions/{session_id}/jobs/{job_id}/input",
            post(send_job_input),
        )
        .route("/api/sessions/{session_id}/worker", post(run_worker))
        // Usage, settings, profiles, heartbeat
        .route("/api/usage", get(get_usage))
        .route(
            "/api/opencode-free/bypass",
            get(get_bypass_state).post(toggle_bypass),
        )
        .route("/api/opencode-free/bypass/set", post(set_bypass))
        .route(
            "/api/opencode-free/bypass/timeout",
            post(set_bypass_timeout),
        )
        .route(
            "/api/opencode-free/bypass/inspect",
            post(inspect_bypass_device),
        )
        .route(
            "/api/opencode-free/bypass/connect",
            post(connect_bypass_device),
        )
        .route(
            "/api/opencode-free/bypass/enable-tcpip",
            post(enable_bypass_tcpip),
        )
        .route(
            "/api/opencode-free/bypass/mobile-data",
            get(get_bypass_mobile_data),
        )
        .route(
            "/api/opencode-free/bypass/devices",
            get(list_bypass_devices),
        )
        .route(
            "/api/providers/tokenharbor/usage",
            get(get_tokenharbor_usage),
        )
        .route("/api/settings", get(get_settings).post(update_settings))
        .route(
            "/api/instructions",
            get(list_instructions).post(upsert_instruction),
        )
        .route(
            "/api/instructions/{id}",
            put(update_instruction_handler).delete(delete_instruction_handler),
        )
        .route("/api/workers", post(upsert_worker))
        .route("/api/workers/{name}", delete(delete_worker))
        .route("/api/profiles", get(list_profiles).post(create_profile))
        .route(
            "/api/profiles/{name}",
            put(update_profile).delete(delete_profile),
        )
        .route("/api/heartbeat", get(get_heartbeat))
        // Pinned skills
        .route("/api/skills/pinned", get(get_pinned_skills))
        .route("/api/skills/pin", post(pin_skills))
        .route("/api/skills/unpin", post(unpin_skill))
        // Updates
        .route("/api/update", get(get_update_status).post(apply_update))
}

// --- Priority instructions (web Settings editor; same store as TUI /instructions) ---

#[derive(Serialize)]
struct InstructionDto {
    id: String,
    body: String,
    active: bool,
}

#[derive(Deserialize)]
struct InstructionReq {
    body: String,
    active: Option<bool>,
}

async fn list_instructions(
    State(state): State<Arc<WebState>>,
) -> Result<Json<Vec<InstructionDto>>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let items = harness_core::load_instructions(&cfg)
        .into_iter()
        .map(|i| InstructionDto {
            id: i.id,
            body: i.body,
            active: i.active,
        })
        .collect();
    Ok(Json(items))
}

async fn upsert_instruction(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<InstructionReq>,
) -> Result<Json<InstructionDto>, (StatusCode, String)> {
    let body = payload.body.trim().to_string();
    if body.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "instruction body is empty".into()));
    }
    let cfg = state.config.read().await;
    let mut items = harness_core::load_instructions(&cfg);
    let item = PriorityInstruction {
        id: harness_core::next_instruction_id(),
        body: body.clone(),
        active: payload.active.unwrap_or(true),
    };
    items.push(item.clone());
    harness_core::save_instructions(&cfg, &items)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sync_instructions_live(&state, &cfg).await;
    Ok(Json(InstructionDto {
        id: item.id,
        body: item.body,
        active: item.active,
    }))
}

async fn update_instruction_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    Json(payload): Json<InstructionReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let mut items = harness_core::load_instructions(&cfg);
    let mut found = false;
    for it in items.iter_mut() {
        if it.id == id {
            found = true;
            let trimmed = payload.body.trim();
            if !trimmed.is_empty() {
                it.body = trimmed.to_string();
            }
            if let Some(active) = payload.active {
                it.active = active;
            }
        }
    }
    if !found {
        return Err((StatusCode::NOT_FOUND, "instruction not found".into()));
    }
    harness_core::save_instructions(&cfg, &items)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sync_instructions_live(&state, &cfg).await;
    Ok(StatusCode::OK)
}

async fn delete_instruction_handler(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let mut items = harness_core::load_instructions(&cfg);
    items.retain(|i| i.id != id);
    harness_core::save_instructions(&cfg, &items)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sync_instructions_live(&state, &cfg).await;
    Ok(StatusCode::OK)
}

/// Push the active list into every live session (agent prompt + decider), rebuilding deciders
/// so a first instruction can arm `auto` judging without a reopen.
async fn sync_instructions_live(state: &Arc<WebState>, cfg: &harness_core::Config) {
    let active = harness_core::active_bodies(&harness_core::load_instructions(cfg));
    let sessions: Vec<_> = state.sessions.lock().await.values().cloned().collect();
    for h in sessions {
        let rt = h.runtime.lock().await;
        rt.agent
            .lock()
            .await
            .set_priority_instructions(active.clone());
        rt.refresh_decider(cfg);
    }
}

fn persist_config(cfg: &harness_core::Config) -> Result<(), (StatusCode, String)> {
    let yaml = serde_yaml::to_string(cfg)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, yaml).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

fn parse_reasoning_effort(
    raw: Option<&str>,
) -> Result<Option<ReasoningEffort>, (StatusCode, String)> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if matches!(
        s.to_ascii_lowercase().as_str(),
        "off" | "none" | "disabled" | "0" | "false"
    ) {
        return Ok(None);
    }
    ReasoningEffort::from_str_loose(s).map(Some).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            format!("invalid reasoning effort: {s}"),
        )
    })
}

fn parse_rotation_strategy(raw: &str) -> Result<RotationStrategy, (StatusCode, String)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "round_robin" | "round-robin" => Ok(RotationStrategy::RoundRobin),
        "fill_first" | "fill-first" => Ok(RotationStrategy::FillFirst),
        "least_used" | "least-used" => Ok(RotationStrategy::LeastUsed),
        "random" => Ok(RotationStrategy::Random),
        "never" | "none" => Ok(RotationStrategy::Never),
        other => Err((
            StatusCode::BAD_REQUEST,
            format!("unknown rotation strategy: {other}"),
        )),
    }
}

pub fn strategy_to_str(strategy: RotationStrategy) -> &'static str {
    match strategy {
        RotationStrategy::RoundRobin => "round_robin",
        RotationStrategy::FillFirst => "fill_first",
        RotationStrategy::Random => "random",
        RotationStrategy::LeastUsed => "least_used",
        RotationStrategy::Never => "never",
    }
}

// ---------------------------------------------------------------------------
// Credentials & Accounts (/connect + Account Picker)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct AccountDto {
    pub id: String,
    pub label: String,
    pub is_priority: bool,
    pub is_session_priority: bool,
    pub usage_count: u64,
    pub last_used: Option<String>,
    pub is_temporarily_disabled: bool,
}

#[derive(Deserialize)]
struct CredentialsQuery {
    session_id: Option<String>,
}

#[derive(Serialize)]
struct ProviderCredentialsDto {
    provider_id: String,
    display_name: String,
    rotation_strategy: String,
    accounts: Vec<AccountDto>,
}

pub async fn accounts_for_provider(
    state: &WebState,
    provider_id: &str,
    session_id: Option<&str>,
) -> (String, Vec<AccountDto>) {
    let entries = state.cred_manager.get_credentials(provider_id).await;
    let strategy = state.cred_manager.get_rotation_strategy(provider_id).await;
    let session_prio = match session_id {
        Some(sid) => {
            if let Some(prio) = state
                .cred_manager
                .get_session_priority_credential(sid, provider_id)
            {
                Some(prio)
            } else if let Ok(record) = state.store.get(sid).await {
                if let Some(prio) = record.credential_priorities.get(provider_id) {
                    state
                        .cred_manager
                        .set_session_priority_credential(sid, provider_id, prio);
                    Some(prio.clone())
                } else {
                    None
                }
            } else {
                None
            }
        }
        None => None,
    };

    let accounts = entries
        .into_iter()
        .map(|c| {
            let is_session_priority = session_prio
                .as_deref()
                .is_some_and(|p| p == c.id || p == c.label);
            AccountDto {
                id: c.id,
                label: c.label,
                is_priority: c.is_priority,
                is_session_priority,
                usage_count: c.usage_count,
                last_used: c.last_used.map(|d| d.to_rfc3339()),
                is_temporarily_disabled: c.is_temporarily_disabled,
            }
        })
        .collect();

    (strategy_to_str(strategy).to_string(), accounts)
}

async fn list_credentials(
    State(state): State<Arc<WebState>>,
    Query(query): Query<CredentialsQuery>,
) -> Result<Json<Vec<ProviderCredentialsDto>>, (StatusCode, String)> {
    let mut ids: Vec<(String, String)> = get_provider_catalog()
        .into_iter()
        .map(|p| (p.id, p.display_name))
        .collect();
    // Canonical dedupe: an alias pool (`opencode-zen`) must not list beside `opencode`
    // here. This is the credentials-management list, so a genuinely unknown pool still
    // appears (once, canonically) so its accounts can be removed.
    let seen = |ids: &Vec<(String, String)>, id: &str| {
        let key = harness_providers::catalog::canonical_provider_key(id);
        ids.iter().any(|(existing, _)| {
            harness_providers::catalog::canonical_provider_key(existing) == key
        })
    };
    {
        let cfg = state.config.read().await;
        for id in cfg.providers.keys() {
            if !seen(&ids, id) {
                ids.push((id.clone(), format!("Custom ({id})")));
            }
        }
    }
    for id in state.cred_manager.get_loaded_providers().await {
        if !seen(&ids, &id) {
            ids.push((id.clone(), format!("Custom ({id})")));
        }
    }

    let mut out = Vec::with_capacity(ids.len());
    for (id, display_name) in ids {
        let (rotation_strategy, accounts) =
            accounts_for_provider(&state, &id, query.session_id.as_deref()).await;
        out.push(ProviderCredentialsDto {
            provider_id: id,
            display_name,
            rotation_strategy,
            accounts,
        });
    }
    Ok(Json(out))
}

async fn remove_credential(
    State(state): State<Arc<WebState>>,
    Path((provider, credential_id)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    state
        .cred_manager
        .remove_credential(&provider, &credential_id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct PriorityReq {
    credential_id: Option<String>,
    scope: Option<String>,
    session_id: Option<String>,
}

async fn set_priority_credential(
    State(state): State<Arc<WebState>>,
    Path(provider): Path<String>,
    Json(payload): Json<PriorityReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let cred_id = payload
        .credential_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "credential_id is required".into()))?;

    let scope = payload.scope.as_deref().unwrap_or("session");
    if scope == "global" {
        let found = state
            .cred_manager
            .set_priority_credential(&provider, cred_id)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if !found {
            return Err((StatusCode::NOT_FOUND, "Credential not found".into()));
        }
    } else if let Some(sid) = payload.session_id.as_deref() {
        // Persist first: a pin that only lives in memory disappears on restart and the UI
        // would otherwise show a success the store never accepted.
        state
            .store
            .set_credential_priority(sid, &provider, cred_id)
            .await
            .map_err(|e| {
                let status = if e.to_string().contains("not found") {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                };
                (status, e.to_string())
            })?;
        state
            .cred_manager
            .set_session_priority_credential(sid, &provider, cred_id);
    } else {
        return Err((
            StatusCode::BAD_REQUEST,
            "session_id is required for session-scoped priority".into(),
        ));
    }

    Ok(StatusCode::OK)
}

async fn clear_priority_credential(
    State(state): State<Arc<WebState>>,
    Path(provider): Path<String>,
    Json(payload): Json<PriorityReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let scope = payload.scope.as_deref().unwrap_or("session");
    if scope == "global" {
        if let Some(cred_id) = payload.credential_id.as_deref() {
            state
                .cred_manager
                .clear_priority_credential(&provider, cred_id)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
    } else if let Some(sid) = payload.session_id.as_deref() {
        state
            .store
            .clear_credential_priority(sid, &provider)
            .await
            .map_err(|e| {
                let status = if e.to_string().contains("not found") {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                };
                (status, e.to_string())
            })?;
        state
            .cred_manager
            .clear_session_priority_credential(sid, &provider);
    }
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct StrategyReq {
    strategy: String,
}

async fn set_rotation_strategy(
    State(state): State<Arc<WebState>>,
    Path(provider): Path<String>,
    Json(payload): Json<StrategyReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let strategy = parse_rotation_strategy(&payload.strategy)?;
    state
        .cred_manager
        .set_rotation_strategy(&provider, strategy)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct ResetCooldownsReq {
    provider: Option<String>,
}

async fn reset_cooldowns(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<ResetCooldownsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let count = state
        .cred_manager
        .reset_cooldowns(payload.provider.as_deref())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "reset_count": count })))
}

#[derive(Deserialize)]
struct ImportCredentialsReq {
    kind: String,
}

async fn import_credentials(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<ImportCredentialsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut imported = Vec::new();
    let mut skipped_oauth: Vec<String> = Vec::new();
    match payload.kind.trim().to_ascii_lowercase().as_str() {
        "antigravity" => {
            let detected = detect_antigravity_credentials()
                .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
            let http = build_http_client(10)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let (id, label) = store_antigravity_credentials(&state.cred_manager, &http, detected)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            imported.push(format!("antigravity ({label} · {id})"));
        }
        "opencode" => {
            let detected = detect_opencode_credentials_detailed()
                .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
            skipped_oauth = detected.skipped_oauth_providers.clone();
            for cred in detected.credentials {
                state
                    .cred_manager
                    .add_credential(&cred.provider, &cred.label, &cred.api_key, cred.is_priority)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                imported.push(format!("{} ({})", cred.provider, cred.label));
            }
        }
        "codex" => {
            let creds =
                detect_codex_credentials().map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
            let label = creds.label();
            state
                .cred_manager
                .add_credential("codex", &label, &creds.to_secret(), true)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let _ = state
                .cred_manager
                .set_rotation_strategy("codex", RotationStrategy::FillFirst)
                .await;
            imported.push(format!("codex ({label})"));
        }
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("unknown import kind '{other}'"),
            ));
        }
    }

    Ok(Json(serde_json::json!({
        "imported": imported,
        "skipped_oauth": skipped_oauth,
    })))
}

#[derive(Deserialize)]
struct CustomProviderReq {
    id: String,
    base_url: String,
    api_key: Option<String>,
    label: Option<String>,
    context_window: Option<u32>,
}

async fn add_custom_provider(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<CustomProviderReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let id = payload.id.trim().to_ascii_lowercase();
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Provider id must be non-empty alphanumeric, '-' or '_'".into(),
        ));
    }
    let base_url = payload.base_url.trim().to_string();
    if base_url.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Base URL is required".into()));
    }

    {
        let mut cfg = state.config.write().await;
        cfg.providers.insert(
            id.clone(),
            ProviderOverride {
                base_url: Some(base_url.clone()),
                models_endpoint: None,
                timeout_secs: None,
                context_window: payload.context_window,
            },
        );
        persist_config(&cfg)?;
    }

    let api_key = payload
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    let label = payload
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{id}-primary"));

    state
        .cred_manager
        .add_credential(&id, &label, api_key, true)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    state.invalidate_idle_sessions().await;

    Ok(Json(serde_json::json!({
        "id": id,
        "base_url": base_url,
    })))
}

/// Delete a custom provider: remove its `providers.<id>` override from config
/// and its whole credential pool, so stale entries stop listing anywhere.
async fn remove_custom_provider(
    State(state): State<Arc<WebState>>,
    Path(provider_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let id = provider_id.trim().to_ascii_lowercase();
    if id.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Provider id is required".into()));
    }
    // Refuse to delete built-in catalog providers via this custom-only route.
    let is_catalog = get_provider_catalog().iter().any(|p| p.id == id);
    if is_catalog {
        return Err((
            StatusCode::BAD_REQUEST,
            "Built-in providers cannot be removed here; remove their accounts instead.".into(),
        ));
    }
    {
        let mut cfg = state.config.write().await;
        if cfg.providers.remove(&id).is_none() {
            // Also try the raw id spelling stored in config.
            cfg.providers.remove(&provider_id);
        }
        persist_config(&cfg)?;
    }
    let _ = state.cred_manager.remove_provider_pool(&id).await;
    state.invalidate_idle_sessions().await;
    Ok(Json(serde_json::json!({ "ok": true, "id": id })))
}

// ---------------------------------------------------------------------------
// Session State, Mode, Reasoning, Compaction, Summarize, Memory Scope
// ---------------------------------------------------------------------------

async fn get_session_state(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let map = state.sessions.lock().await;
    if let Some(handle) = map.get(&session_id).cloned() {
        drop(map);
        let queued_messages: Vec<String> = handle
            .queued_messages
            .lock()
            .await
            .iter()
            .cloned()
            .collect();
        let goal = handle
            .active_goal
            .lock()
            .await
            .as_ref()
            .map(|g| g.status.clone());
        let rt = handle.runtime.lock().await;
        // Working mode and approvals are independent axes: report each from
        // its own state, never derive one from the other.
        let mode = rt.working_mode().as_str();
        let approvals_enabled = rt.approvals_enabled();
        let approval_level = rt.approval_level().as_str();
        let todo_snap = read_todo_snapshot(&rt.todo_scope.path());
        let (
            reasoning_effort,
            memory_project_filter,
            auto_project_focus,
            context_tokens,
            context_window,
            auto_compact_threshold,
            auto_compact_percent,
        ) = {
            if let Ok(ag) = rt.agent.try_lock() {
                let effort = ag.reasoning_effort().map(|e| e.to_string());
                let filter = ag.memory_project_filter().map(str::to_string);
                let auto_focus = ag.auto_project_focus();
                let tokens = ag.estimate_session_tokens().await.unwrap_or(0);
                let window = harness_app::context_window::context_window(
                    &rt.config,
                    &rt.discovery,
                    &rt.current_provider,
                    &rt.current_model,
                );
                let (_, ac_threshold, ac_percent) = ag.auto_compact_settings();
                (
                    effort,
                    filter,
                    auto_focus,
                    tokens,
                    window,
                    ac_threshold,
                    ac_percent,
                )
            } else {
                let window = harness_app::context_window::context_window(
                    &rt.config,
                    &rt.discovery,
                    &rt.current_provider,
                    &rt.current_model,
                );
                (
                    rt.config.model.reasoning_effort.map(|e| e.to_string()),
                    None,
                    None,
                    0,
                    window,
                    rt.config.agent.auto_compact_threshold,
                    rt.config.agent.auto_compact_percent.unwrap_or(50),
                )
            }
        };

        return Ok(Json(serde_json::json!({
            "mode": mode,
            "working_mode": mode,
            "approvals_enabled": approvals_enabled,
            "approval_level": approval_level,
            "reasoning_effort": reasoning_effort,
            "context_tokens": context_tokens,
            "context_window": context_window,
            "memory_project_filter": memory_project_filter,
            "auto_project_focus": auto_project_focus,
            "auto_compact_threshold": auto_compact_threshold,
            "auto_compact_percent": auto_compact_percent,
            "goal": goal,
            "queued_messages": queued_messages,
            "todos": todo_snap.items,
            "turn_running": handle.turn_running.load(Ordering::SeqCst),
        })));
    }
    drop(map);

    let cfg = state.config.read().await;
    let todos_path =
        harness_core::tools::TodoScope::new(cfg.paths.todos_dir.clone(), &session_id).path();
    let todo_snap = read_todo_snapshot(&todos_path);
    // No live handle: report persisted working_mode, approval_policy,
    // reasoning_effort, and model from the session row so reopening or
    // switching sessions never resets back to defaults.
    let record = state.store.get(&session_id).await.ok();
    let mode = record
        .as_ref()
        .map(|r| r.working_mode.as_str())
        .unwrap_or("default");
    let reasoning_effort = cfg.model.reasoning_effort.map(|e| e.as_str().to_string());
    let persisted_policy = record
        .as_ref()
        .map(|r| r.approval_policy)
        .unwrap_or_default();
    let approvals_enabled = persisted_policy.approvals_enabled(cfg.tools.approval);
    let approval_level = persisted_policy
        .effective_level(cfg.tools.approval)
        .as_str()
        .to_string();
    let (prov, modl) = match record.and_then(|r| r.model) {
        Some(pair) => pair,
        None => (cfg.model.provider.clone(), cfg.model.default.clone()),
    };
    let window = harness_app::context_window::context_window(&cfg, &state.discovery, &prov, &modl);

    Ok(Json(serde_json::json!({
        "mode": mode,
        "working_mode": mode,
        "approvals_enabled": approvals_enabled,
        "approval_level": approval_level,
        "reasoning_effort": reasoning_effort,
        "context_tokens": 0,
        "context_window": window,
        "memory_project_filter": null,
        "goal": null,
        "queued_messages": [],
        "todos": todo_snap.items,
        "turn_running": false,
    })))
}

#[derive(Deserialize)]
struct ModeReq {
    mode: String,
}

/// Working-mode endpoint. Approvals are a separate axis (see
/// `set_session_approvals`): switching mode never touches the approval
/// policy. Legacy values from the old combined endpoint map for one cycle:
/// `auto|yolo|allow` -> approvals off (mode unchanged),
/// `build|ask|normal` -> Default mode + approvals on, `plan` -> Plan mode
/// (approvals preserved — intentional change from the old coupling).
async fn set_session_mode(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<ModeReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    let raw = payload.mode.trim().to_ascii_lowercase();
    let mut approvals_changed = false;
    let mode = match raw.as_str() {
        "plan" => {
            rt.set_working_mode(harness_core::WorkingMode::Plan);
            "plan"
        }
        "work" | "continuous" => {
            rt.set_working_mode(harness_core::WorkingMode::Work);
            "work"
        }
        "default" | "normal" => {
            rt.set_working_mode(harness_core::WorkingMode::Default);
            "default"
        }
        // Legacy combined-endpoint values (deprecated): approvals axis only.
        "auto" | "yolo" | "allow" => {
            rt.set_approvals_enabled(false);
            approvals_changed = true;
            rt.working_mode().as_str()
        }
        "build" | "ask" => {
            rt.set_working_mode(harness_core::WorkingMode::Default);
            rt.set_approvals_enabled(true);
            approvals_changed = true;
            "default"
        }
        other => {
            return Err((StatusCode::BAD_REQUEST, format!("unknown mode: {other}")));
        }
    };
    if let Err(err) = rt
        .store
        .set_working_mode(&session_id, rt.working_mode())
        .await
    {
        tracing::warn!("could not persist working mode for {session_id}: {err}");
    }
    if approvals_changed {
        persist_approval_policy(&rt, &session_id).await?;
    }
    Ok(Json(serde_json::json!({
        "mode": mode,
        "working_mode": mode,
        "approvals_enabled": rt.approvals_enabled(),
        "approval_level": rt.approval_level().as_str(),
    })))
}

#[derive(Deserialize)]
struct ApprovalsReq {
    /// Preferred shape: `{"level": "auto"}` sets the approval level.
    level: Option<String>,
    /// Legacy shape: `{"enabled": true}` turns the gate on (ask).
    enabled: Option<bool>,
    /// Accepted alias: `{"approvals_enabled": false}`.
    approvals_enabled: Option<bool>,
    /// Accepted alias: `{"action": "on"|"off"|"toggle"|"status"|"ask"|"auto"|"yolo"}`.
    action: Option<String>,
}

/// Persist the live session approval policy onto the session row, so an
/// explicit `/approvals off` (yolo) survives a daemon restart or a session
/// reopen instead of resetting to the config default — the mobile/web
/// clients otherwise had to re-toggle approvals off on every reconnect.
async fn persist_approval_policy(
    rt: &harness_app::AppRuntime,
    session_id: &str,
) -> Result<(), (StatusCode, String)> {
    rt.store
        .set_approval_policy(
            session_id,
            harness_core::approval_policy_of(&rt.approval_policy),
        )
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Approvals endpoint (`/approvals` on the web): turn the mutating-call
/// gate on/off for this session. Independent of the working mode. A hard
/// `tools.approval=deny` config keeps the gate effectively on.
async fn set_session_approvals(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<ApprovalsReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    if let Some(level_raw) = payload.level.as_deref() {
        let level = harness_core::ApprovalLevel::parse_lossy(level_raw)
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        rt.set_approval_level(level);
    } else {
        let enabled = match (payload.enabled, payload.approvals_enabled) {
            (Some(v), _) => Some(v),
            (None, Some(v)) => Some(v),
            (None, None) => match payload.action.as_deref().map(str::trim) {
                Some("on" | "enable" | "enabled" | "ask") => Some(true),
                Some("off" | "disable" | "disabled" | "allow" | "yolo") => Some(false),
                Some("auto" | "default" | "guarded") => {
                    rt.set_approval_level(harness_core::ApprovalLevel::Auto);
                    None
                }
                Some("deny") => {
                    rt.set_approval_level(harness_core::ApprovalLevel::Deny);
                    None
                }
                Some("toggle") => Some(!rt.approvals_enabled()),
                Some("status") | None => None,
                Some(other) => {
                    return Err((StatusCode::BAD_REQUEST, format!("unknown action: {other}")));
                }
            },
        };
        if let Some(enabled) = enabled {
            rt.set_approvals_enabled(enabled);
        }
    }
    persist_approval_policy(&rt, &session_id).await?;
    Ok(Json(serde_json::json!({
        "working_mode": rt.working_mode().as_str(),
        "mode": rt.working_mode().as_str(),
        "approvals_enabled": rt.approvals_enabled(),
        "approval_level": rt.approval_level().as_str(),
        "policy": harness_core::approval_policy_of(&rt.approval_policy).as_str(),
    })))
}

#[derive(Deserialize)]
struct ReasoningReq {
    effort: Option<String>,
}

async fn set_session_reasoning(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<ReasoningReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let parsed = parse_reasoning_effort(payload.effort.as_deref())?;
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    {
        let mut ag = rt.agent.lock().await;
        ag.set_reasoning_effort(parsed);
    }
    // Persist globally as the user's sticky preference so new sessions, switches,
    // and restarts default to this level until changed again.
    {
        let mut cfg = state.config.write().await;
        cfg.model.reasoning_effort = parsed;
        let _ = persist_config(&cfg);
    }
    // Mirror onto the session row for parity (best-effort).
    let _ = rt.store.set_reasoning_effort(&session_id, parsed).await;
    Ok(Json(serde_json::json!({
        "reasoning_effort": parsed.map(|e| e.to_string()),
    })))
}

async fn compact_session(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if handle.turn_running.load(Ordering::SeqCst) {
        return Err((
            StatusCode::CONFLICT,
            "Cannot compact while a turn is running".into(),
        ));
    }
    // Claim the fold before spawning: a second compact conflicts here instead of
    // queueing a duplicate fold behind the agent lock in the background task.
    if handle
        .compacting
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err((
            StatusCode::CONFLICT,
            "Cannot compact while compaction is in progress".into(),
        ));
    }
    let agent = {
        let rt = handle.runtime.lock().await;
        rt.agent.clone()
    };
    let compacting = handle.compacting.clone();
    // The fold itself is an LLM summarization that routinely outlasts a client's
    // request timeout (the TUI bridge allows 15s), so it cannot run inside this
    // request. Run it in the background and answer immediately; the agent already
    // announces CompactionStarted/CompactionFinished (success and failure alike)
    // on the event stream, which is how the TUI and web UI learn the outcome.
    tokio::spawn(async move {
        let ag = agent.lock().await;
        if let Err(error) = ag.compact_current_session().await {
            tracing::warn!(
                error = %error,
                "session compaction failed; outcome already announced to clients"
            );
        }
        compacting.store(false, Ordering::SeqCst);
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "accepted": true,
            "session_id": session_id,
            "compacting": true,
        })),
    ))
}

#[derive(Deserialize)]
struct CompactionModelReq {
    provider: Option<String>,
    model: Option<String>,
    /// `global` also updates this server's in-memory `agent.compaction_provider` /
    /// `agent.compaction_model`, so sessions prepared later agree with the config file the
    /// caller already wrote.
    scope: Option<String>,
}

/// Rebind one live session's compaction to a provider/model pair.
///
/// The picker lives in the TUI, but the fold does not run there: the TUI starts (or attaches
/// to) the `luna web` daemon, and `/compact` is served by *this* runtime. Its compaction client
/// is bound when the session runtime is prepared, so a picker that only rebound the TUI's own
/// agent left `/compact` summarising with the model the runtime started on — the choice looked
/// like it never applied. The caller owns persistence (session row or config); this route only
/// makes the running runtime agree with it.
async fn set_session_compaction_model(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<CompactionModelReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let provider = payload.provider.unwrap_or_default().trim().to_string();
    let model = payload.model.unwrap_or_default().trim().to_string();
    if provider.is_empty() || model.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "provider and model are both required".into(),
        ));
    }
    let is_global = payload
        .scope
        .as_deref()
        .is_some_and(|scope| scope.eq_ignore_ascii_case("global"));

    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let providers = state.config.read().await.providers.clone();
    let client = GenericProviderClient::new(
        provider.clone(),
        model.clone(),
        state.cred_manager.clone(),
        state.discovery.clone(),
        providers.get(&provider),
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if is_global {
        let mut cfg = state.config.write().await;
        cfg.agent.compaction_provider = Some(provider.clone());
        cfg.agent.compaction_model = Some(model.clone());
    }

    let mut rt = handle.runtime.lock().await;
    // The agent lock is held for a whole turn (and for the fold itself), so waiting here would
    // park the request behind it for minutes. Refuse instead: the choice is harmless to apply
    // between turns, and the caller persists it either way.
    let agent_handle = rt.agent.clone();
    let Ok(mut agent) = agent_handle.try_lock() else {
        return Err((
            StatusCode::CONFLICT,
            "a turn is running in this session; set the background model once it finishes".into(),
        ));
    };
    rt.compact_provider = Some(provider.clone());
    rt.compact_model = Some(model.clone());
    agent.set_compaction(Some(CompactionSetup {
        provider: Arc::new(client.with_session_id(&session_id)) as Arc<dyn ModelProvider>,
        model: model.clone(),
    }));
    Ok(Json(serde_json::json!({
        "provider": provider,
        "model": model,
        "scope": if is_global { "global" } else { "session" },
    })))
}

async fn summarize_session(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if handle.turn_running.load(Ordering::SeqCst) {
        return Err((
            StatusCode::CONFLICT,
            "Cannot summarize while a turn is running".into(),
        ));
    }
    let summary = {
        let rt = handle.runtime.lock().await;
        let ag = rt.agent.lock().await;
        ag.summarize_current_session(&rt.current_model)
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    };

    let new_id = harness_app::session::create_session(&state.store)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let intro = format!("Summary of previous conversation ({session_id}):\n\n{summary}");
    let _ = state
        .store
        .append(&new_id, &harness_core::Message::system(intro), true)
        .await;
    let _ = state
        .store
        .set_name(&new_id, &format!("Summary of {session_id}"))
        .await;

    Ok(Json(serde_json::json!({
        "session_id": new_id,
        "summary": summary,
    })))
}

async fn remember_session(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    let ag = rt.agent.lock().await;
    let report = ag
        .run_memory_pass_now()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "memories": report.memories,
        "notes": report.notes,
        "summary": report.summary(),
    })))
}

/// Live per-session agent settings the terminal fronts used to mutate on a local
/// agent copy. In web-only mode every front end sends here and the daemon owns
/// the single agent instance.
#[derive(Deserialize, Default)]
struct SessionConfigReq {
    voice_mode: Option<bool>,
    memory_enabled: Option<bool>,
    notes_enabled: Option<bool>,
    skills_enabled: Option<bool>,
    mcp_enabled: Option<bool>,
    memory_project_filter: Option<String>,
    memory_project_filter_clear: Option<bool>,
    memory_cards_per_turn: Option<usize>,
    auto_compact_enabled: Option<bool>,
    auto_compact_threshold: Option<usize>,
    auto_compact_percent: Option<usize>,
    pinned_skills: Option<Vec<String>>,
    persistent_objective: Option<String>,
    persistent_deadline_secs: Option<u64>,
    persistent_max_stalled_rounds: Option<usize>,
    persistent_max_denials: Option<u64>,
    persistent_clear: Option<bool>,
    persistent_disarm: Option<bool>,
    orchestrator_prompt: Option<String>,
    orchestrator_plain_prompt: Option<String>,
    orchestrator_clear: Option<bool>,
    orchestrator_tools: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    tools_hidden: Option<Vec<String>>,
    tools_banned: Option<Vec<String>>,
    tools_shown: Option<Vec<String>>,
    tools_unbanned: Option<Vec<String>>,
    subagent_pool: Option<Vec<SubagentPoolReq>>,
    subagent_fallbacks: Option<Vec<SubagentPoolReq>>,
    background_saver: Option<String>,
}

#[derive(Deserialize)]
struct SubagentPoolReq {
    provider: String,
    model: String,
    reasoning_effort: Option<String>,
}

async fn set_session_config(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<SessionConfigReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let cfg_snap = state.config.read().await;
    let mut rt = handle.runtime.lock().await;
    let agent = rt.agent.clone();
    let mut ag = agent.lock().await;

    fn build_pool_entries(
        pool: Vec<SubagentPoolReq>,
        rt: &harness_app::AppRuntime,
        cfg_snap: &harness_core::Config,
        session_id: &str,
    ) -> Result<Vec<harness_core::tools::delegate::SubagentPoolEntry>, (StatusCode, String)> {
        let mut entries = Vec::with_capacity(pool.len());
        for item in pool {
            let (_, sub_quota_hook) =
                harness_app::runtime::build_zen_free_recovery(cfg_snap, &rt.usage, &item.provider);
            let client = GenericProviderClient::new(
                item.provider.clone(),
                item.model.clone(),
                rt.cred_manager.clone(),
                rt.discovery.clone(),
                cfg_snap.providers.get(&item.provider),
            )
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .with_session_id(session_id)
            .with_ip_segment_store(rt.usage.ip_segment_store())
            .with_quota_hit_callback(sub_quota_hook);
            let effort = parse_reasoning_effort(item.reasoning_effort.as_deref())?;
            entries.push(harness_core::tools::delegate::SubagentPoolEntry {
                client: Arc::new(client),
                effort,
                provider_id: item.provider,
                model: item.model,
            });
        }
        Ok(entries)
    }

    if let Some(v) = payload.voice_mode {
        ag.set_voice_mode(v);
    }
    if let Some(v) = payload.memory_enabled {
        ag.set_memory_enabled(v);
        rt.feature_toggles
            .set(harness_app::features::Feature::Memory, v);
    }
    if let Some(v) = payload.notes_enabled {
        ag.set_notes_enabled(v);
        rt.feature_toggles
            .set(harness_app::features::Feature::Notes, v);
    }
    if let Some(v) = payload.skills_enabled {
        ag.set_skills_enabled(v);
        rt.feature_toggles
            .set(harness_app::features::Feature::Skills, v);
    }
    if let Some(v) = payload.mcp_enabled {
        ag.set_mcp_enabled(v);
        rt.feature_toggles
            .set(harness_app::features::Feature::Mcp, v);
        if v {
            let registry = ag.registry().clone();
            harness_app::ensure_mcp_servers_registered(&registry, &cfg_snap)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
    }
    if payload.memory_project_filter_clear.unwrap_or(false) {
        ag.set_memory_project_filter(None);
    } else if let Some(filter) = payload.memory_project_filter.as_deref() {
        ag.set_memory_project_filter(Some(filter.to_string()));
    }
    if let Some(n) = payload.memory_cards_per_turn {
        ag.set_memory_cards_per_turn(n);
    }
    if let Some(v) = payload.auto_compact_enabled {
        ag.set_auto_compact_enabled(v);
    }
    if let Some(v) = payload.auto_compact_threshold {
        ag.set_auto_compact_threshold(v);
    }
    if let Some(v) = payload.auto_compact_percent {
        ag.set_auto_compact_percent(v);
    }
    if let Some(names) = payload.pinned_skills.clone() {
        let skills = harness_plugins::SkillLoader::load_skills_from_dir(&cfg_snap.paths.skills_dir)
            .unwrap_or_default();
        let resolved = harness_plugins::resolve_pinned_instructions(
            &names,
            &skills,
            Some(&cfg_snap.paths.skills_dir),
        );
        ag.set_pinned_skills(names.clone());
        ag.set_pinned_skill_instructions(resolved);
    }
    if payload.persistent_disarm.unwrap_or(false) {
        ag.disarm_persistent();
    }
    if payload.persistent_clear.unwrap_or(false) {
        ag.set_persistent(None);
    } else if let Some(objective) = payload
        .persistent_objective
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let ws = &cfg_snap.work;
        let controls = harness_core::PersistentControls::new(
            objective,
            None,
            payload.persistent_deadline_secs.unwrap_or(ws.deadline_secs),
            payload
                .persistent_max_stalled_rounds
                .map(|v| v as u64)
                .unwrap_or_else(|| ws.max_stalled_rounds.max(1)),
            payload
                .persistent_max_denials
                .unwrap_or_else(|| ws.max_consecutive_approval_denials.max(1) as u64),
        );
        ag.set_persistent(Some(controls));
    }
    if payload.orchestrator_clear.unwrap_or(false) {
        ag.set_orchestrator_prompt(None);
    } else if let Some(prompt) = payload.orchestrator_prompt.clone() {
        ag.set_orchestrator_prompt(Some(prompt));
    }
    if let Some(prompt) = payload.orchestrator_plain_prompt.clone() {
        ag.set_orchestrator_plain_prompt(Some(prompt));
    }
    if let (Some(provider), Some(model)) = (payload.provider.as_deref(), payload.model.as_deref()) {
        let (quota_recovery, quota_hit_callback) =
            harness_app::runtime::build_zen_free_recovery(&cfg_snap, &rt.usage, provider);
        let client = GenericProviderClient::new(
            provider.to_string(),
            model.to_string(),
            rt.cred_manager.clone(),
            rt.discovery.clone(),
            cfg_snap.providers.get(provider),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .with_session_id(&session_id)
        .with_ip_segment_store(rt.usage.ip_segment_store())
        .with_quota_hit_callback(quota_hit_callback);
        ag.set_provider(Arc::new(client));
        rt.quota_recovery = quota_recovery;
        if let Some(effort_str) = payload.reasoning_effort.as_deref() {
            ag.set_reasoning_effort(parse_reasoning_effort(Some(effort_str))?);
        }
    }
    if let Some(mode) = payload.orchestrator_tools.as_deref() {
        let registry = ag.registry().clone();
        match mode {
            "planner" => {
                registry
                    .set_tools_hidden(&["patch", "write_file", "delegate_task", "hand_back"], true)
                    .await;
                registry
                    .set_tools_banned(&["patch", "write_file", "delegate_task", "hand_back"], true)
                    .await;
                registry.set_tools_hidden(&["implement"], false).await;
                registry.set_tools_banned(&["implement"], false).await;
            }
            "executor" => {
                registry
                    .set_tools_hidden(&["patch", "write_file", "hand_back"], false)
                    .await;
                registry
                    .set_tools_banned(&["patch", "write_file", "hand_back"], false)
                    .await;
                registry
                    .set_tools_hidden(&["implement", "delegate_task"], true)
                    .await;
                registry
                    .set_tools_banned(&["implement", "delegate_task"], true)
                    .await;
            }
            "off" => {
                registry
                    .set_tools_hidden(&["patch", "write_file", "delegate_task"], false)
                    .await;
                registry
                    .set_tools_banned(&["patch", "write_file", "delegate_task"], false)
                    .await;
                registry
                    .set_tools_hidden(&["implement", "hand_back"], true)
                    .await;
                registry
                    .set_tools_banned(&["implement", "hand_back"], true)
                    .await;
            }
            other => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("unknown orchestrator_tools mode: {other}"),
                ));
            }
        }
    }
    if let Some(names) = payload.tools_hidden.as_deref() {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        ag.registry().set_tools_hidden(&refs, true).await;
    }
    if let Some(names) = payload.tools_shown.as_deref() {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        ag.registry().set_tools_hidden(&refs, false).await;
    }
    if let Some(names) = payload.tools_banned.as_deref() {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        ag.registry().set_tools_banned(&refs, true).await;
    }
    if let Some(names) = payload.tools_unbanned.as_deref() {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        ag.registry().set_tools_banned(&refs, false).await;
    }
    if let Some(saver_mode) = payload.background_saver.as_deref() {
        match saver_mode {
            "off" => ag.set_background_saver(None),
            "on" => {
                let prov = cfg_snap
                    .memory
                    .background_provider
                    .clone()
                    .unwrap_or_else(|| rt.current_provider.clone());
                let modl = cfg_snap
                    .memory
                    .background_model
                    .clone()
                    .unwrap_or_else(|| rt.current_model.clone());
                let mem_dyn: Arc<dyn MemoryEngine> = rt.memory.clone();
                let notes_dyn: Arc<dyn NotesEngine> = rt.notes.clone();
                let saver = build_saver_for(
                    &cfg_snap,
                    &mem_dyn,
                    notes_dyn,
                    &prov,
                    &modl,
                    &session_id,
                    rt.cred_manager.clone(),
                    rt.discovery.clone(),
                )
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                ag.set_background_saver(Some(Arc::new(saver)));
            }
            other => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("unknown background_saver mode: {other}"),
                ))
            }
        }
    }
    drop(ag);
    if let Some(pool) = payload.subagent_pool {
        rt.delegate_tool
            .set_subagent_pool(build_pool_entries(pool, &rt, &cfg_snap, &session_id)?);
    }
    if let Some(pool) = payload.subagent_fallbacks {
        rt.delegate_tool.set_subagent_fallbacks(build_pool_entries(
            pool,
            &rt,
            &cfg_snap,
            &session_id,
        )?);
    }
    let (_, _, auto_compact_percent) = {
        let ag = rt.agent.lock().await;
        ag.auto_compact_settings()
    };
    Ok(Json(serde_json::json!({
        "auto_compact_percent": auto_compact_percent,
        "applied": true,
    })))
}

#[derive(Deserialize)]
struct TuiOutputReq {
    enabled: bool,
}

async fn set_session_tui_output(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<TuiOutputReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    rt.agent.lock().await.set_tui_output(payload.enabled);
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct MemoryScopeReq {
    project: Option<String>,
}

async fn set_memory_scope(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<MemoryScopeReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    let mut ag = rt.agent.lock().await;
    ag.set_memory_project_filter(payload.project.clone());
    Ok(Json(serde_json::json!({
        "memory_project_filter": ag.memory_project_filter(),
    })))
}

// ---------------------------------------------------------------------------
// Todos
// ---------------------------------------------------------------------------

async fn get_todos(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let todos_dir = state.config.read().await.paths.todos_dir.clone();
    let scope = harness_core::tools::TodoScope::new(todos_dir, &session_id);
    let snap = read_todo_snapshot(&scope.path());
    Ok(Json(serde_json::json!({ "items": snap.items })))
}

#[derive(Deserialize)]
struct MutateTodoReq {
    action: String,
    id: Option<u64>,
    text: Option<String>,
    status: Option<String>,
}

async fn mutate_todo(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<MutateTodoReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let todos_dir = state.config.read().await.paths.todos_dir.clone();
    let scope = harness_core::tools::TodoScope::new(todos_dir, &session_id);
    let tool = TodoListTool::new(scope.clone());
    let mut args = serde_json::Map::new();
    args.insert("action".into(), serde_json::json!(payload.action));
    if let Some(id) = payload.id {
        args.insert("id".into(), serde_json::json!(id));
    }
    if let Some(text) = payload.text {
        args.insert("text".into(), serde_json::json!(text));
    }
    if let Some(status) = payload.status {
        args.insert("status".into(), serde_json::json!(status));
    }
    let cancel = CancellationToken::new();
    let res = tool
        .execute("web-todo", &serde_json::Value::Object(args), &cancel)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if res.is_error {
        return Err((StatusCode::BAD_REQUEST, res.content));
    }
    let snap = read_todo_snapshot(&scope.path());
    Ok(Json(serde_json::json!({ "items": snap.items })))
}

// ---------------------------------------------------------------------------
// Checkpoints: Diff & Rewind
// ---------------------------------------------------------------------------

async fn list_checkpoints(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let store = harness_core::checkpoint::CheckpointStore::new(
        cfg.paths.checkpoints_dir.clone(),
        cfg.paths.workspace_root.clone(),
    );
    let diffs = store
        .diff_all(&session_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "turns": diffs })))
}

#[derive(Deserialize)]
struct RewindReq {
    seq: u32,
}

async fn rewind_checkpoint(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<RewindReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let store = harness_core::checkpoint::CheckpointStore::new(
        cfg.paths.checkpoints_dir.clone(),
        cfg.paths.workspace_root.clone(),
    );
    let report = store
        .restore(&session_id, payload.seq)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "restored": report.restored,
        "deleted": report.deleted,
        "skipped": report.skipped,
    })))
}

// ---------------------------------------------------------------------------
// Goal Loop, Subagents, Background Jobs, Workers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct GoalReq {
    action: String,
    objective: Option<String>,
    max_iterations: Option<usize>,
}

async fn manage_goal(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<GoalReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if payload.action.eq_ignore_ascii_case("stop") {
        let mut guard = handle.active_goal.lock().await;
        if let Some(goal) = guard.take() {
            goal.cancel.cancel();
        }
        return Ok(Json(serde_json::json!({ "stopped": true })));
    }

    if handle.turn_running.load(Ordering::SeqCst) {
        return Err((
            StatusCode::CONFLICT,
            "Wait for the current turn to finish before starting a goal loop".into(),
        ));
    }

    {
        let guard = handle.active_goal.lock().await;
        if guard.is_some() {
            return Err((
                StatusCode::CONFLICT,
                "A goal loop is already active for this session".into(),
            ));
        }
    }

    {
        let rt = handle.runtime.lock().await;
        if rt.plan_mode.load(Ordering::SeqCst) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Disable Plan mode before starting an autonomous goal loop".into(),
            ));
        }
    }

    let default_max = state.config.read().await.goal.max_iterations;
    let max_iter = payload.max_iterations.unwrap_or(default_max);
    let objective = payload.objective.unwrap_or_default();
    let mut goal_state = GoalRunState::new(objective, max_iter)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let goal_cancel = CancellationToken::new();
    let initial_status = WebGoalStatus {
        objective: goal_state.objective.clone(),
        iteration: goal_state.iteration,
        max_iterations: goal_state.max_iterations,
        running: true,
    };
    *handle.active_goal.lock().await = Some(ActiveGoalHandle {
        status: initial_status.clone(),
        cancel: goal_cancel.clone(),
    });

    let st = state.clone();
    let sid = session_id.clone();
    let h = handle.clone();
    tokio::spawn(async move {
        loop {
            if goal_cancel.is_cancelled() {
                break;
            }
            {
                let mut g = h.active_goal.lock().await;
                if let Some(active) = g.as_mut() {
                    active.status.iteration = goal_state.iteration;
                }
            }
            let Ok(prompt) = goal_state.prompt_for_current_iteration() else {
                break;
            };
            let turn_cancel = goal_cancel.child_token();
            *h.active_cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(turn_cancel.clone());
            h.turn_running.store(true, Ordering::SeqCst);

            let display_query = if goal_state.iteration == 1 {
                format!("/goal {}", goal_state.objective)
            } else {
                format!(
                    "[goal iteration {}/{}]",
                    goal_state.iteration, goal_state.max_iterations
                )
            };

            st.emit_event(AppEvent::TurnStarted {
                session_id: sid.clone(),
                query: display_query,
            });
            let started = std::time::Instant::now();
            let result = {
                let rt = h.runtime.lock().await;
                let ag = rt.agent.lock().await;
                ag.run_turn(&prompt, turn_cancel).await
            };
            h.turn_running.store(false, Ordering::SeqCst);
            let elapsed = started.elapsed().as_millis() as u64;

            match result {
                Ok(outcome) => {
                    {
                        let rt = h.runtime.lock().await;
                        rt.usage
                            .record_chat(
                                &rt.current_provider,
                                &rt.current_model,
                                Some(&sid),
                                &outcome,
                            )
                            .await;
                    }
                    let usage = outcome.usage.clone();
                    let reply = outcome.reply.clone();
                    st.emit_event(AppEvent::TurnFinished {
                        session_id: sid.clone(),
                        reply: reply.clone(),
                        duration_ms: elapsed,
                        prompt_tokens: usage.as_ref().map(|u| u.prompt_tokens).unwrap_or(0),
                        completion_tokens: usage.as_ref().map(|u| u.completion_tokens).unwrap_or(0),
                        cached_tokens: usage.as_ref().map(|u| u.cached_tokens).unwrap_or(0),
                        model_calls: outcome.model_calls,
                        model_retries: outcome.model_retries,
                        handoff: outcome.handoff.clone(),
                        replayed: outcome.replayed.as_ref().map(|r| r.replayed as u64),
                    });

                    match GoalRunState::evaluate_reply(&reply) {
                        GoalVerdict::Complete(_) | GoalVerdict::Blocked(_) => break,
                        GoalVerdict::Continue => {
                            if !goal_state.advance() {
                                break;
                            }
                        }
                    }
                }
                Err(err) => {
                    st.emit_event(AppEvent::TurnFailed {
                        session_id: sid.clone(),
                        error: err.to_string(),
                    });
                    break;
                }
            }
        }
        *h.active_goal.lock().await = None;
    });

    Ok(Json(serde_json::json!({ "goal": initial_status })))
}

async fn list_tasks(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let map = state.sessions.lock().await;
    if let Some(handle) = map.get(&session_id).cloned() {
        drop(map);
        let goal = handle
            .active_goal
            .lock()
            .await
            .as_ref()
            .map(|g| g.status.clone());
        let rt = handle.runtime.lock().await;
        let subagents = rt.delegate_tool.list_tasks().await;
        let jobs = rt.bg_queue.list();
        return Ok(Json(serde_json::json!({
            "subagents": subagents,
            "jobs": jobs,
            "goal": goal,
        })));
    }
    let shared_reg = state
        .session_subagents
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&session_id)
        .cloned();
    let subagents = if let Some(reg) = shared_reg {
        let mut list: Vec<_> = reg.tasks_state.read().await.values().cloned().collect();
        list.sort_by_key(|r| r.started_at);
        list
    } else {
        Vec::new()
    };
    Ok(Json(serde_json::json!({
        "subagents": subagents,
        "jobs": [],
        "goal": null,
    })))
}

#[derive(Deserialize)]
struct KillTaskReq {
    kind: String,
}

async fn kill_task(
    State(state): State<Arc<WebState>>,
    Path((session_id, task_id)): Path<(String, String)>,
    Json(payload): Json<KillTaskReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let map = state.sessions.lock().await;
    let handle = map
        .get(&session_id)
        .cloned()
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Session not active".into()))?;
    drop(map);
    let rt = handle.runtime.lock().await;
    let killed = match payload.kind.as_str() {
        "subagent" => rt.delegate_tool.kill(&task_id).await,
        "job" => rt
            .bg_queue
            .kill(&task_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        _ => false,
    };
    Ok(Json(serde_json::json!({ "killed": killed })))
}

#[derive(Deserialize)]
struct TaskControlReq {
    action: String,
    text: Option<String>,
}

async fn control_task(
    State(state): State<Arc<WebState>>,
    Path((session_id, task_id)): Path<(String, String)>,
    Json(payload): Json<TaskControlReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let map = state.sessions.lock().await;
    let handle = map
        .get(&session_id)
        .cloned()
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Session not active".into()))?;
    drop(map);
    let rt = handle.runtime.lock().await;
    let outcome = match payload.action.as_str() {
        "steer" => {
            rt.delegate_tool
                .steer(&task_id, payload.text.as_deref().unwrap_or(""))
                .await
        }
        "queue" => {
            rt.delegate_tool
                .queue_message(&task_id, payload.text.as_deref().unwrap_or(""))
                .await
        }
        "interrupt" => {
            rt.delegate_tool
                .interrupt(&task_id, payload.text.as_deref().unwrap_or(""))
                .await
        }
        "talk" => {
            rt.delegate_tool
                .talk(&task_id, payload.text.as_deref().unwrap_or(""))
                .await
        }
        "pause" => rt.delegate_tool.pause(&task_id).await,
        "resume" => rt.delegate_tool.resume(&task_id).await,
        "resume_full" => {
            rt.delegate_tool
                .resume_full(&task_id, payload.text.as_deref())
                .await
        }
        "progress" => {
            let snap = rt.delegate_tool.progress_snapshot(&task_id).await;
            return Ok(Json(serde_json::json!({ "progress": snap })));
        }
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("unknown task action: {other}"),
            ));
        }
    };
    Ok(Json(serde_json::json!({ "outcome": outcome })))
}

async fn list_jobs(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    Ok(Json(serde_json::json!({ "jobs": rt.bg_queue.list() })))
}

#[derive(Deserialize)]
struct JobPollQuery {
    tail_lines: Option<usize>,
}

async fn poll_job(
    State(state): State<Arc<WebState>>,
    Path((session_id, job_id)): Path<(String, String)>,
    Query(query): Query<JobPollQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    let result = rt
        .bg_queue
        .poll_peek(&job_id, query.tail_lines.unwrap_or(200))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::to_value(result).map_err(|e| {
        (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    })?))
}

async fn kill_job(
    State(state): State<Arc<WebState>>,
    Path((session_id, job_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    let killed = rt
        .bg_queue
        .kill(&job_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "killed": killed })))
}

/// Ctrl+D from the TUI: ask the session's currently-running terminal tool (in
/// this daemon process) to detach its job to the background. The detach signal
/// is process-local, so the TUI-posted keypress must be forwarded here — the
/// TUI process's own queue signal would never reach the daemon's tools.
async fn detach_running_job(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    rt.bg_queue.request_detach();
    Ok(Json(serde_json::json!({ "detaching": true })))
}

#[derive(Deserialize)]
struct JobInputReq {
    input: String,
}

async fn send_job_input(
    State(state): State<Arc<WebState>>,
    Path((session_id, job_id)): Path<(String, String)>,
    Json(payload): Json<JobInputReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let rt = handle.runtime.lock().await;
    rt.bg_queue
        .send_input(&job_id, &payload.input)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct RunWorkerReq {
    worker_name: String,
    task: String,
    images: Option<Vec<String>>,
}

async fn run_worker(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(payload): Json<RunWorkerReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let name = payload.worker_name.trim().to_ascii_lowercase();
    let mut profile = state
        .config
        .read()
        .await
        .workers
        .get(&name)
        .cloned()
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("Worker '{name}' not found")))?;

    let handle = state
        .get_or_open_session(&session_id, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let clean_task = match payload.images {
        Some(imgs) if !imgs.is_empty() => {
            format!("{}\n\n{}", payload.task.trim(), imgs.join("\n\n"))
        }
        _ => payload.task.trim().to_string(),
    };
    if clean_task.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Worker task cannot be empty".into(),
        ));
    }

    let cfg_snap = state.config.read().await;
    let worker_client = GenericProviderClient::new(
        profile.provider.clone(),
        profile.model.clone(),
        state.cred_manager.clone(),
        state.discovery.clone(),
        cfg_snap.providers.get(&profile.provider),
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .with_session_id(&session_id);

    let rt = handle.runtime.lock().await;
    if profile.reasoning_effort.is_none() {
        profile.reasoning_effort = rt
            .agent
            .try_lock()
            .ok()
            .and_then(|ag| ag.reasoning_effort());
    }
    let child_id = rt
        .delegate_tool
        .spawn_worker(
            &name,
            &clean_task,
            None,
            &session_id,
            Arc::new(worker_client) as Arc<dyn ModelProvider>,
            &profile,
        )
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "task_id": child_id,
        "child_session_id": child_id,
        "worker": name,
        "provider": profile.provider,
        "model": profile.model,
    })))
}

// ---------------------------------------------------------------------------
// Usage, Settings, Workers, Profiles, Heartbeat
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct UsageQuery {
    session_id: Option<String>,
}

async fn get_usage(
    State(state): State<Arc<WebState>>,
    Query(query): Query<UsageQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let ledger = UsageLedger::open_shared(&cfg.paths.usage_db)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let global_totals = ledger
        .totals(&UsageFilter::default())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let by_model = ledger
        .summarize(GroupBy::Model, &UsageFilter::default())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let session_totals = if let Some(sid) = query.session_id.as_deref() {
        Some(
            ledger
                .totals(&UsageFilter {
                    session_id: Some(sid.to_string()),
                    ..Default::default()
                })
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        )
    } else {
        None
    };

    Ok(Json(serde_json::json!({
        "enabled": cfg.usage.enabled,
        "session": session_totals,
        "global": global_totals,
        "by_model": by_model,
    })))
}

/// Zen free-limit bypass state in *this* (daemon) process — the process that actually
/// runs turns in web-only mode, so the arm flag must live here, not in the TUI.
async fn get_bypass_state(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    // Global persistent reset total (all sessions/restarts), read from the
    // ledger like /api/usage; an unreadable ledger reports 0 rather than
    // failing the state poll the TUI footer depends on.
    let reset_count = match harness_core::usage::UsageLedger::open_shared(&cfg.paths.usage_db) {
        Ok(ledger) => ledger.bypass_reset_count().await.unwrap_or(0),
        Err(_) => 0,
    };
    let live_serial = harness_core::quota_recovery::active_device_serial();
    let device_serial = if !live_serial.is_empty() {
        live_serial
    } else {
        cfg.usage.ip_reset.device_serial.clone()
    };
    Ok(Json(serde_json::json!({
        "armed": harness_core::quota_recovery::global_bypass().is_armed(),
        "device_serial": device_serial,
        "off_seconds": cfg.usage.ip_reset.off_seconds,
        "post_reset_timeout_secs": cfg.usage.ip_reset.post_reset_timeout_secs,
        "reset_count": reset_count,
        "stage": harness_core::quota_recovery::recovery_stage(),
    })))
}

/// Toggle the bypass in the daemon process (where recovery runs). Persisted so
/// the armed flag survives daemon restarts.
async fn toggle_bypass(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let armed = harness_core::quota_recovery::global_bypass().toggle();
    let mut cfg = state.config.write().await;
    cfg.usage.ip_reset.armed = armed;
    let _ = persist_config(&cfg);
    let device_serial = cfg.usage.ip_reset.device_serial.clone();
    let off_seconds = cfg.usage.ip_reset.off_seconds;
    let post_reset_timeout_secs = cfg.usage.ip_reset.post_reset_timeout_secs;
    drop(cfg);
    tracing::info!(armed, "opencode-free bypass toggled via web API");
    Ok(Json(serde_json::json!({
        "armed": armed,
        "device_serial": device_serial,
        "off_seconds": off_seconds,
        "post_reset_timeout_secs": post_reset_timeout_secs,
    })))
}

#[derive(Deserialize)]
struct BypassSetReq {
    armed: bool,
}

/// Set the bypass arm flag explicitly in the daemon and persist it so restarts
/// keep the bypass armed.
async fn set_bypass(
    State(state): State<Arc<WebState>>,
    Json(req): Json<BypassSetReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let armed = harness_core::quota_recovery::global_bypass().set_armed(req.armed);
    let mut cfg = state.config.write().await;
    cfg.usage.ip_reset.armed = armed;
    let _ = persist_config(&cfg);
    let device_serial = cfg.usage.ip_reset.device_serial.clone();
    let off_seconds = cfg.usage.ip_reset.off_seconds;
    let post_reset_timeout_secs = cfg.usage.ip_reset.post_reset_timeout_secs;
    drop(cfg);
    tracing::info!(armed, "opencode-free bypass set via web API");
    Ok(Json(serde_json::json!({
        "armed": armed,
        "device_serial": device_serial,
        "off_seconds": off_seconds,
        "post_reset_timeout_secs": post_reset_timeout_secs,
    })))
}

#[derive(Deserialize)]
struct BypassTimeoutReq {
    post_reset_timeout_secs: u64,
}

/// Persist and apply the post-IP-reset response-watch timeout (seconds).
async fn set_bypass_timeout(
    State(state): State<Arc<WebState>>,
    Json(req): Json<BypassTimeoutReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let secs =
        harness_core::quota_recovery::set_post_reset_timeout_secs(req.post_reset_timeout_secs);
    let mut cfg = state.config.write().await;
    cfg.usage.ip_reset.post_reset_timeout_secs = secs;
    persist_config(&cfg)?;
    let device_serial = cfg.usage.ip_reset.device_serial.clone();
    let off_seconds = cfg.usage.ip_reset.off_seconds;
    drop(cfg);
    tracing::info!(
        post_reset_timeout_secs = secs,
        "opencode-free bypass timeout updated"
    );
    Ok(Json(serde_json::json!({
        "armed": harness_core::quota_recovery::global_bypass().is_armed(),
        "device_serial": device_serial,
        "off_seconds": off_seconds,
        "post_reset_timeout_secs": secs,
    })))
}

#[derive(Deserialize)]
struct BypassConnectReq {
    serial: Option<String>,
}

/// Read-only device details (name/model, serial, TCP endpoint, adb state,
/// mobile-data) for the setup confirmation popup.
async fn inspect_bypass_device(
    State(state): State<Arc<WebState>>,
    Json(req): Json<BypassConnectReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let serial = req
        .serial
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| cfg.usage.ip_reset.device_serial.clone());
    let info =
        harness_providers::ip_segment::adb_inspect_device(&cfg.usage.ip_reset.adb_path, &serial)
            .await;
    Ok(Json(serde_json::json!({
        "serial": info.serial,
        "state": info.state,
        "tcp": info.tcp,
        "manufacturer": info.manufacturer,
        "model": info.model,
        "mobile_data_on": info.mobile_data_on,
    })))
}

/// Connect the bypass device over ADB/TCP and verify the shell path. The serial comes
/// from the request (the setup popup's editable field) or falls back to the configured
/// `usage.ip_reset.device_serial`.
async fn connect_bypass_device(
    State(state): State<Arc<WebState>>,
    Json(req): Json<BypassConnectReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let serial = req
        .serial
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| cfg.usage.ip_reset.device_serial.clone());
    let outcome = harness_providers::ip_segment::adb_connect_and_verify(
        &cfg.usage.ip_reset.adb_path,
        &serial,
    )
    .await;
    let final_serial = outcome.tcp_serial.clone().unwrap_or_else(|| serial.clone());
    if outcome.connected {
        harness_core::quota_recovery::set_active_device_serial(&final_serial);
        let mut wcfg = state.config.write().await;
        if wcfg.usage.ip_reset.device_serial != final_serial {
            wcfg.usage.ip_reset.device_serial = final_serial.clone();
            let _ = persist_config(&wcfg);
        }
    }
    Ok(Json(serde_json::json!({
        "connected": outcome.connected,
        "detail": outcome.detail,
        "device_serial": final_serial,
        "manufacturer": outcome.manufacturer,
        "model": outcome.model,
        "mobile_data_on": outcome.mobile_data_on,
    })))
}

/// Enable Wireless debugging over the USB-attached device (`adb tcpip 5555`) and
/// connect to its Wi-Fi address — the setup guide's Done step. Reports the TCP
/// serial on success so the client can persist it as the configured device.
async fn enable_bypass_tcpip(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let outcome = harness_providers::ip_segment::adb_enable_tcpip_and_connect(
        &cfg.usage.ip_reset.adb_path,
        5555,
    )
    .await;
    Ok(Json(serde_json::json!({
        "connected": outcome.connected,
        "detail": outcome.detail,
        "device_serial": outcome.tcp_serial.clone().unwrap_or_default(),
        "manufacturer": outcome.manufacturer,
        "model": outcome.model,
        "mobile_data_on": outcome.mobile_data_on,
    })))
}

/// Whether mobile data is on, read from the configured bypass device. Drives the
/// setup flow's "are you using mobile data?" gate without trusting a manual answer.
async fn get_bypass_mobile_data(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let on = harness_providers::ip_segment::adb_mobile_data_on(
        &cfg.usage.ip_reset.adb_path,
        &cfg.usage.ip_reset.device_serial,
    )
    .await;
    Ok(Json(serde_json::json!({
        "mobile_data_on": on,
        "device_serial": cfg.usage.ip_reset.device_serial,
    })))
}

/// Devices adb currently sees, for the setup flow's picker — so the user chooses the
/// already-connected phone instead of typing an `IP:port` by hand. The configured
/// serial (even when not currently listed) is included first so Enter accepts it.
async fn list_bypass_devices(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let mut devices =
        harness_providers::ip_segment::list_adb_devices(&cfg.usage.ip_reset.adb_path).await;
    let configured = cfg.usage.ip_reset.device_serial.trim().to_string();
    if !configured.is_empty() && !devices.iter().any(|d| d.serial == configured) {
        devices.insert(
            0,
            harness_providers::ip_segment::AdbDevice {
                serial: configured,
                state: "configured".to_string(),
                tcp: true,
            },
        );
    }
    Ok(Json(serde_json::json!({
        "devices": devices.iter().map(|d| serde_json::json!({
            "serial": d.serial,
            "state": d.state,
            "tcp": d.tcp,
        })).collect::<Vec<_>>(),
        "configured": cfg.usage.ip_reset.device_serial,
    })))
}

async fn get_tokenharbor_usage(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let creds = state.cred_manager.get_credentials("tokenharbor").await;
    let provider_override = cfg.providers.get("tokenharbor").cloned();
    let base_url = resolve_descriptor("tokenharbor", provider_override.as_ref())
        .map(|d| d.default_base_url)
        .unwrap_or_else(|_| "https://tokenharbor.ai/v1".to_string());

    if creds.is_empty() {
        let mut pool = fetch_tokenharbor_pool_usage(
            &build_http_client(10)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
            &base_url,
            &[],
        )
        .await;
        pool.error = Some("no tokenharbor credentials configured".to_string());
        let mut value = serde_json::to_value(&pool)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("primaryUsedPct".to_string(), serde_json::Value::Null);
        }
        return Ok(Json(value));
    }

    let client =
        build_http_client(10).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let pool = fetch_tokenharbor_pool_usage(&client, &base_url, &creds).await;
    // Record what the poll just learned: an exhausted account gets a persisted cooldown
    // until its allowance reset, so acquire skips it instead of burning a request (and a
    // failover round) discovering the same 429 again.
    let updates: Vec<(String, Option<chrono::DateTime<chrono::Utc>>)> = pool
        .accounts
        .iter()
        .filter_map(|a| {
            harness_providers::allowance_cooldown(a).map(|until| (a.credential_id.clone(), until))
        })
        .collect();
    if !updates.is_empty() {
        state
            .cred_manager
            .apply_credential_cooldowns("tokenharbor", &updates)
            .await;
    }
    let primary_used_pct = if cfg.model.provider.eq_ignore_ascii_case("tokenharbor") {
        Some(pool.primary_used_pct(&cfg.model.default))
    } else {
        None
    };
    let mut value = serde_json::to_value(&pool)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "primaryUsedPct".to_string(),
            serde_json::to_value(primary_used_pct).unwrap_or(serde_json::Value::Null),
        );
    }
    Ok(Json(value))
}

async fn get_settings(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    Ok(Json(serde_json::json!({
        "display": {
            "theme": cfg.display.theme.label(),
            "auto_collapse": cfg.display.auto_collapse,
            "auto_hide_thinking": cfg.display.auto_hide_thinking,
            "block_limit": cfg.display.block_limit,
        },
        "auto_compact": {
            "enabled": cfg.agent.auto_compact_enabled,
            "threshold": cfg.agent.auto_compact_threshold,
            "percent": cfg.agent.auto_compact_percent.unwrap_or(50),
        },
        "features": {
            "memory": cfg.memory_effective_enabled(),
            "notes": cfg.notes_effective_enabled(),
            "skills": cfg.skills_effective_enabled(),
            "mcp": cfg.mcp_effective_enabled(),
            "memory_mode": cfg.memory.mode.as_str(),
        },
        "models": {
            "default_provider": cfg.model.provider,
            "default_model": cfg.model.default,
            "compact_provider": cfg.agent.compaction_provider,
            "compact_model": cfg.agent.compaction_model,
            "background_provider": cfg.memory.background_provider,
            "background_model": cfg.memory.background_model,
            "approval_provider": cfg.tools.approval_provider,
            "approval_model": cfg.tools.approval_model,
        },
        "workers": cfg.workers,
        "voice": {
            "enabled": cfg.voice.enabled,
            "provider": cfg.voice.provider,
            "voice_name": cfg.voice.voice_name,
            "stt_model": cfg.voice.stt_model,
            "tts_model": cfg.voice.tts_model,
            "enable_barge_in": cfg.voice.enable_barge_in,
            "silence_threshold_ms": cfg.voice.silence_threshold_ms,
        },
    })))
}

#[derive(Deserialize)]
struct UpdateSettingsReq {
    theme: Option<String>,
    auto_collapse: Option<bool>,
    auto_hide_thinking: Option<bool>,
    block_limit: Option<Option<usize>>,
    auto_compact_enabled: Option<bool>,
    auto_compact_threshold: Option<usize>,
    auto_compact_percent: Option<usize>,
    memory_enabled: Option<bool>,
    notes_enabled: Option<bool>,
    skills_enabled: Option<bool>,
    mcp_enabled: Option<bool>,
    memory_mode: Option<String>,
    session_id: Option<String>,
    voice_enabled: Option<bool>,
    voice_provider: Option<String>,
    voice_name: Option<String>,
    voice_stt_model: Option<String>,
    voice_tts_model: Option<String>,
    voice_enable_barge_in: Option<bool>,
}

async fn update_settings(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<UpdateSettingsReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    {
        let mut cfg = state.config.write().await;
        if let Some(ref theme_str) = payload.theme {
            if let Ok(mode) = theme_str.parse::<ThemeMode>() {
                cfg.display.theme = mode;
            }
        }
        if let Some(v) = payload.auto_collapse {
            cfg.display.auto_collapse = v;
        }
        if let Some(v) = payload.auto_hide_thinking {
            cfg.display.auto_hide_thinking = v;
        }
        if let Some(limit_opt) = payload.block_limit {
            cfg.display.block_limit = limit_opt.map(|l| l.clamp(1, 10));
        }
        if let Some(v) = payload.auto_compact_enabled {
            cfg.agent.auto_compact_enabled = v;
        }
        if let Some(v) = payload.auto_compact_threshold {
            cfg.agent.auto_compact_threshold = v.clamp(
                harness_core::config::AUTO_COMPACT_MIN_THRESHOLD,
                harness_core::config::AUTO_COMPACT_MAX_THRESHOLD,
            );
        }
        if let Some(v) = payload.auto_compact_percent {
            cfg.agent.auto_compact_percent = Some(v.clamp(
                harness_core::config::AUTO_COMPACT_MIN_PERCENT,
                harness_core::config::AUTO_COMPACT_MAX_PERCENT,
            ));
        }
        if let Some(v) = payload.memory_enabled {
            cfg.agent.memory_enabled = v;
            cfg.features.memory_disabled_until = None;
        }
        if let Some(v) = payload.notes_enabled {
            cfg.agent.notes_enabled = v;
            cfg.features.notes_disabled_until = None;
        }
        if let Some(v) = payload.skills_enabled {
            cfg.agent.skills_enabled = v;
            cfg.features.skills_disabled_until = None;
        }
        if let Some(v) = payload.mcp_enabled {
            cfg.mcp.enabled = v;
            cfg.features.mcp_disabled_until = None;
        }
        if let Some(ref mode_str) = payload.memory_mode {
            if let Ok(mode) = mode_str.parse::<MemoryMode>() {
                cfg.memory.mode = mode;
            }
        }
        if let Some(v) = payload.voice_enabled {
            cfg.voice.enabled = v;
        }
        if let Some(ref v) = payload.voice_provider {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                cfg.voice.provider = trimmed.to_string();
            }
        }
        if let Some(ref v) = payload.voice_name {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                cfg.voice.voice_name = trimmed.to_string();
            }
        }
        if let Some(ref v) = payload.voice_stt_model {
            cfg.voice.stt_model = v.trim().to_string();
        }
        if let Some(ref v) = payload.voice_tts_model {
            cfg.voice.tts_model = v.trim().to_string();
        }
        if let Some(v) = payload.voice_enable_barge_in {
            cfg.voice.enable_barge_in = v;
        }
        persist_config(&cfg)?;
    }

    // Apply live to active session if present
    let cfg_snap = state.config.read().await;
    if let Some(sid) = payload.session_id.as_deref() {
        let handle = state.sessions.lock().await.get(sid).cloned();
        if let Some(h) = handle {
            let rt = h.runtime.lock().await;
            let mut ag = rt.agent.lock().await;
            if let Some(v) = payload.auto_compact_enabled {
                ag.set_auto_compact_enabled(v);
            }
            if let Some(_v) = payload.auto_compact_threshold {
                ag.set_auto_compact_threshold(cfg_snap.agent.auto_compact_threshold);
            }
            if let Some(v) = payload.auto_compact_percent {
                let _ = v;
                ag.set_auto_compact_percent(cfg_snap.agent.auto_compact_percent.unwrap_or(50));
            }
            if let Some(v) = payload.memory_enabled {
                ag.set_memory_enabled(v);
                rt.feature_toggles
                    .set(harness_app::features::Feature::Memory, v);
            }
            if let Some(v) = payload.notes_enabled {
                ag.set_notes_enabled(v);
                rt.feature_toggles
                    .set(harness_app::features::Feature::Notes, v);
            }
            if let Some(v) = payload.skills_enabled {
                ag.set_skills_enabled(v);
                rt.feature_toggles
                    .set(harness_app::features::Feature::Skills, v);
            }
            if let Some(v) = payload.mcp_enabled {
                ag.set_mcp_enabled(v);
                rt.feature_toggles
                    .set(harness_app::features::Feature::Mcp, v);
            }
            if payload.memory_mode.is_some() {
                if cfg_snap.memory.mode.is_background() {
                    let prov = cfg_snap
                        .memory
                        .background_provider
                        .clone()
                        .unwrap_or_else(|| rt.current_provider.clone());
                    let modl = cfg_snap
                        .memory
                        .background_model
                        .clone()
                        .unwrap_or_else(|| rt.current_model.clone());
                    let mem_dyn: Arc<dyn MemoryEngine> = rt.memory.clone();
                    let notes_dyn: Arc<dyn NotesEngine> = rt.notes.clone();
                    if let Ok(saver) = build_saver_for(
                        &cfg_snap,
                        &mem_dyn,
                        notes_dyn,
                        &prov,
                        &modl,
                        sid,
                        rt.cred_manager.clone(),
                        rt.discovery.clone(),
                    ) {
                        ag.set_background_saver(Some(Arc::new(saver)));
                    }
                } else {
                    ag.set_background_saver(None);
                }
            }
        }
    }

    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct UpsertWorkerReq {
    name: String,
    provider: String,
    model: String,
    reasoning_effort: Option<String>,
}

async fn upsert_worker(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<UpsertWorkerReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let name = payload.name.trim().to_ascii_lowercase();
    validate_worker_name(&name).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let effort = parse_reasoning_effort(payload.reasoning_effort.as_deref())?;
    let profile = WorkerProfile {
        provider: payload.provider.trim().to_string(),
        model: payload.model.trim().to_string(),
        reasoning_effort: effort,
    };
    if profile.provider.is_empty() || profile.model.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Provider and model are required".into(),
        ));
    }

    let mut cfg = state.config.write().await;
    cfg.workers.insert(name.clone(), profile);
    persist_config(&cfg)?;
    Ok(Json(serde_json::json!({ "workers": cfg.workers })))
}

async fn delete_worker(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut cfg = state.config.write().await;
    cfg.workers.remove(&name.to_ascii_lowercase());
    persist_config(&cfg)?;
    Ok(Json(serde_json::json!({ "workers": cfg.workers })))
}

async fn list_profiles(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let profiles_dir = state.config.read().await.paths.profiles_dir.clone();
    let items: Vec<serde_json::Value> = profile_catalog(&profiles_dir)
        .into_iter()
        .map(|summary| {
            let full = load_profile(&summary.name, &profiles_dir).ok();
            serde_json::json!({
                "name": summary.name,
                "summary": summary.summary,
                "builtin": summary.builtin,
                "persona": full.as_ref().map(|p| p.persona.clone()),
                "behavior": full.as_ref().map(|p| p.behavior.clone()),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "profiles": items })))
}

#[derive(Deserialize)]
struct CreateProfileReq {
    name: String,
    summary: Option<String>,
    persona: Option<String>,
    behavior: Option<String>,
}

async fn create_profile(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<CreateProfileReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    let name = payload.name.trim().to_ascii_lowercase();
    validate_profile_name(&name).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let (profiles_dir, creds_src) = {
        let cfg = state.config.read().await;
        (
            cfg.paths.profiles_dir.clone(),
            cfg.paths.credentials.clone(),
        )
    };
    let dir = profile_dir(&profiles_dir, &name);
    if dir.exists() {
        return Err((
            StatusCode::CONFLICT,
            format!("Profile '{name}' already exists"),
        ));
    }
    let def = default_profile().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let paths = paths_for(&dir);
    paths
        .ensure_dirs()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let summary = payload
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&def.summary);
    let persona = payload
        .persona
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&def.persona);
    let behavior = payload
        .behavior
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&def.behavior);

    let md = format!("# Summary\n{summary}\n\n# Persona\n{persona}\n\n# Behavior\n{behavior}\n");
    std::fs::write(dir.join(PROFILE_FILE), md)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if creds_src.exists() {
        std::fs::copy(&creds_src, &paths.credentials).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not copy credentials into the profile: {e}"),
            )
        })?;
    }
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct UpdateProfileReq {
    summary: Option<String>,
    persona: Option<String>,
    behavior: Option<String>,
}

async fn update_profile(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
    Json(payload): Json<UpdateProfileReq>,
) -> Result<StatusCode, (StatusCode, String)> {
    if name == DEFAULT_PROFILE {
        return Err((
            StatusCode::BAD_REQUEST,
            "Cannot modify the built-in default profile".into(),
        ));
    }
    let profiles_dir = state.config.read().await.paths.profiles_dir.clone();
    let mut prof =
        load_profile(&name, &profiles_dir).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let dir = profile_dir(&profiles_dir, &name);

    if let Some(s) = payload
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        prof.summary = s.to_string();
    }
    if let Some(p) = payload
        .persona
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        prof.persona = p.to_string();
    }
    if let Some(b) = payload
        .behavior
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        prof.behavior = b.to_string();
    }

    let md = format!(
        "# Summary\n{}\n\n# Persona\n{}\n\n# Behavior\n{}\n",
        prof.summary, prof.persona, prof.behavior
    );
    std::fs::write(dir.join(PROFILE_FILE), md)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::OK)
}

async fn delete_profile(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let profiles_dir = state.config.read().await.paths.profiles_dir.clone();
    let dir = resolve_custom_profile_dir(&profiles_dir, &name)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    Ok(StatusCode::OK)
}

const MAX_WORKSPACE_FILE_BYTES: usize = 512 * 1024;

#[derive(Deserialize)]
struct SessionFileQuery {
    path: String,
}

#[derive(Serialize)]
struct SessionFileResponse {
    path: String,
    display_path: String,
    content: String,
    language: String,
    truncated: bool,
    bytes: u64,
}

fn language_for_path(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("rs") => "rust",
        Some("ts") => "ts",
        Some("tsx") => "tsx",
        Some("js" | "mjs" | "cjs") => "js",
        Some("jsx") => "jsx",
        Some("css" | "scss") => "css",
        Some("json") => "json",
        Some("md" | "mdx") => "markdown",
        Some("html" | "htm") => "html",
        Some("py") => "python",
        Some("yaml" | "yml") => "yaml",
        Some("toml") => "toml",
        Some("sh") => "bash",
        Some("ps1") => "powershell",
        Some("go") => "go",
        Some("sql") => "sql",
        _ => "text",
    }
}

async fn read_session_file(
    State(state): State<Arc<WebState>>,
    Path(_session_id): Path<String>,
    Query(query): Query<SessionFileQuery>,
) -> Result<Json<SessionFileResponse>, (StatusCode, String)> {
    let workspace_root = state.config.read().await.paths.workspace_root.clone();
    let resolved = harness_core::tools::fs::resolve_path(&workspace_root, &query.path)
        .map_err(|e| (StatusCode::FORBIDDEN, e))?;
    if !resolved.is_file() {
        return Err((
            StatusCode::NOT_FOUND,
            format!("File not found: {}", query.path),
        ));
    }
    let meta = std::fs::metadata(&resolved)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let total_bytes = meta.len();

    use std::io::Read as _;
    let mut file = std::fs::File::open(&resolved)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut buf = Vec::with_capacity((total_bytes as usize).min(MAX_WORKSPACE_FILE_BYTES + 1));
    file.by_ref()
        .take((MAX_WORKSPACE_FILE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let truncated = buf.len() > MAX_WORKSPACE_FILE_BYTES;
    if truncated {
        buf.truncate(MAX_WORKSPACE_FILE_BYTES);
    }
    // Reject obvious binary files.
    let probe = &buf[..buf.len().min(8192)];
    if probe.contains(&0) {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Binary file cannot be previewed as text.".to_string(),
        ));
    }
    let content = if truncated {
        // Trim any incomplete trailing UTF-8 sequence caused by the byte cap.
        match std::str::from_utf8(&buf) {
            Ok(s) => s.to_string(),
            Err(e) => String::from_utf8_lossy(&buf[..e.valid_up_to()]).into_owned(),
        }
    } else {
        String::from_utf8(buf).map_err(|_| {
            (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "File is not valid UTF-8 text.".to_string(),
            )
        })?
    };

    let display_path = resolved
        .strip_prefix(&workspace_root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| resolved.to_string_lossy().replace('\\', "/"));

    Ok(Json(SessionFileResponse {
        path: resolved.to_string_lossy().into_owned(),
        display_path,
        content,
        language: language_for_path(&resolved).to_string(),
        truncated,
        bytes: total_bytes,
    }))
}

#[cfg(test)]
mod file_route_tests {
    use super::*;

    #[tokio::test]
    async fn session_file_route_reads_text_blocks_escape_and_rejects_binary() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let data_dir = tmp.path().join("luna");
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&data_dir).expect("mkdir data");
        std::fs::create_dir_all(&ws_dir).expect("mkdir ws");
        std::fs::write(ws_dir.join("README.md"), "# Hello\nWorld\n").expect("write md");
        std::fs::write(ws_dir.join("bin.dat"), [0u8, 1, 2, 3]).expect("write bin");
        let big = "a".repeat(MAX_WORKSPACE_FILE_BYTES + 128);
        std::fs::write(ws_dir.join("big.txt"), big).expect("write big");

        let outside = tmp.path().join("secret.txt");
        std::fs::write(&outside, "nope").expect("write outside");

        let mut cfg = harness_core::Config::default();
        cfg.paths.workspace_root = ws_dir.clone();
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
        .expect("state");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = crate::routes::create_router(state.clone());
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base = format!("http://{addr}");

        // Unauthenticated -> 401
        let anon = reqwest::Client::new();
        let unauth = anon
            .get(format!("{base}/api/sessions/s1/file?path=README.md"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let token = state.auth.exchange_launch_token("tok").unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::COOKIE,
            format!("luna_session={token}").parse().unwrap(),
        );
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap();

        // Valid markdown file
        let ok = client
            .get(format!("{base}/api/sessions/s1/file?path=README.md"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = ok.json().await.unwrap();
        assert_eq!(body["language"], "markdown");
        assert_eq!(body["display_path"], "README.md");
        assert_eq!(body["truncated"], false);
        assert!(body["content"].as_str().unwrap().contains("# Hello"));

        // Path traversal blocked
        let esc = client
            .get(format!("{base}/api/sessions/s1/file?path=../secret.txt"))
            .send()
            .await
            .unwrap();
        assert_eq!(esc.status(), reqwest::StatusCode::FORBIDDEN);

        // Binary rejected
        let bin = client
            .get(format!("{base}/api/sessions/s1/file?path=bin.dat"))
            .send()
            .await
            .unwrap();
        assert_eq!(bin.status(), reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE);

        // Large file truncated cleanly
        let trunc = client
            .get(format!("{base}/api/sessions/s1/file?path=big.txt"))
            .send()
            .await
            .unwrap();
        assert_eq!(trunc.status(), reqwest::StatusCode::OK);
        let tbody: serde_json::Value = trunc.json().await.unwrap();
        assert_eq!(tbody["truncated"], true);

        srv.abort();
    }
}
