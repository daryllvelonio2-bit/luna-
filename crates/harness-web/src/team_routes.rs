//! Multi-agent team REST API endpoints for the Web Team Visualization UI.
//!
//! - `GET  /api/teams` — list registered teams
//! - `GET  /api/teams/{name}` — manifest, live member states, recent messages, and `BOARD.md`
//! - `POST /api/teams/{name}/orchestrator/send` — send a user message to the orchestrator
//! - `POST /api/teams/{name}/members/{member}/message` — message a member (optionally running a turn)
//! - `GET  /api/teams/{name}/members/{member}/transcript` — load a member's full conversation
//! - `POST /api/teams/{name}/board` — update shared `BOARD.md`

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use harness_app::runtime::{AppRuntime, AppSessionOptions};
use harness_app::session::SessionSelection;
use harness_core::team::{
    list_registered_teams, load_team, member_session_id, normalize_team_slug,
    read_all_member_states, read_board, read_member_state, read_messages_log,
    render_member_profile_md, render_teammates_prompt, send_team_message, write_board,
    write_member_state, TeamManifest, TeamMember, TeamMemberState, TeamMessage,
};
use harness_core::tools::register_team_tools;
use harness_core::{AgentEvent, AgentObserver, ReasoningEffort, Role, SessionStore};

use crate::state::WebState;

pub fn team_router() -> Router<Arc<WebState>> {
    Router::new()
        .route("/api/teams", get(list_teams))
        .route("/api/teams/{name}", get(get_team))
        .route("/api/teams/{name}/board", post(update_board))
        .route(
            "/api/teams/{name}/orchestrator/send",
            post(send_to_orchestrator),
        )
        .route(
            "/api/teams/{name}/members/{member}/message",
            post(send_to_member),
        )
        .route(
            "/api/teams/{name}/members/{member}/transcript",
            get(get_member_transcript),
        )
}

type ApiResult<T> = Result<T, (StatusCode, String)>;

#[derive(Serialize)]
struct TeamDetailResponse {
    team: TeamManifest,
    states: Vec<TeamMemberState>,
    messages: Vec<TeamMessage>,
    board: String,
}

#[derive(Deserialize)]
struct OrchestratorSendRequest {
    prompt: String,
}

#[derive(Deserialize)]
struct MemberMessageRequest {
    body: String,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default = "default_true")]
    run_turn: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct UpdateBoardRequest {
    content: String,
    #[serde(default)]
    append: bool,
}

#[derive(Serialize)]
struct TranscriptMessage {
    role: String,
    content: String,
}

#[derive(Serialize)]
struct TranscriptResponse {
    session_id: String,
    member: String,
    messages: Vec<TranscriptMessage>,
}

async fn list_teams() -> Json<serde_json::Value> {
    let teams = list_registered_teams();
    Json(serde_json::json!({ "teams": teams }))
}

async fn get_team(Path(name): Path<String>) -> ApiResult<Json<TeamDetailResponse>> {
    let team = load_team(&name).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let states = read_all_member_states(&team);
    let messages = read_messages_log(&team.team_dir, 80);
    let board = read_board(&team.team_dir);
    Ok(Json(TeamDetailResponse {
        team,
        states,
        messages,
        board,
    }))
}

async fn update_board(
    Path(name): Path<String>,
    Json(req): Json<UpdateBoardRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let team = load_team(&name).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    write_board(&team.team_dir, &req.content, req.append)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "board": read_board(&team.team_dir),
    })))
}

async fn send_to_orchestrator(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
    Json(req): Json<OrchestratorSendRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let prompt = req.prompt.trim().to_string();
    if prompt.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "prompt must be non-empty".into()));
    }
    let team = load_team(&name).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let orch = team
        .members
        .iter()
        .find(|m| m.is_orchestrator)
        .or_else(|| team.members.first())
        .cloned()
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "team has no members".into()))?;

    let _ = send_team_message(&team, "user", &orch.name, "user", &prompt);
    spawn_web_member_turn(state, team.clone(), orch.clone(), prompt);

    Ok(Json(serde_json::json!({
        "ok": true,
        "member": orch.name,
        "status": "running",
        "session_id": member_session_id(&team.name, &orch.name),
    })))
}

async fn send_to_member(
    State(state): State<Arc<WebState>>,
    Path((name, member_name)): Path<(String, String)>,
    Json(req): Json<MemberMessageRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let body = req.body.trim().to_string();
    if body.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "body must be non-empty".into()));
    }
    let team = load_team(&name).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let slug = normalize_team_slug(&member_name);
    let member = team
        .members
        .iter()
        .find(|m| normalize_team_slug(&m.name) == slug)
        .cloned()
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("member '{member_name}' not found in team '{name}'"),
            )
        })?;

    let from = req.from.as_deref().unwrap_or("user");
    let kind = req.kind.as_deref().unwrap_or("message");
    let msg = send_team_message(&team, from, &member.name, kind, &body)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if req.run_turn {
        spawn_web_member_turn(state, team.clone(), member.clone(), body);
    }

    Ok(Json(serde_json::json!({
        "ok": true,
        "message": msg,
        "run_turn": req.run_turn,
        "session_id": member_session_id(&team.name, &member.name),
    })))
}

async fn get_member_transcript(
    State(state): State<Arc<WebState>>,
    Path((name, member_name)): Path<(String, String)>,
) -> ApiResult<Json<TranscriptResponse>> {
    let team = load_team(&name).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    let slug = normalize_team_slug(&member_name);
    let member = team
        .members
        .iter()
        .find(|m| normalize_team_slug(&m.name) == slug)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("member '{member_name}' not found in team '{name}'"),
            )
        })?;

    let sid = member_session_id(&team.name, &member.name);
    let _ = state.store.ensure_session(&sid).await;
    let outcome = state
        .store
        .replay_display(&sid, 200, None)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut messages = Vec::new();
    for row in outcome.history {
        if row.is_summary {
            continue;
        }
        let role = match row.message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
            Role::System => "system",
        };
        if let Some(content) = row.message.content.as_deref() {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                messages.push(TranscriptMessage {
                    role: role.to_string(),
                    content: trimmed.to_string(),
                });
            }
        }
    }

    Ok(Json(TranscriptResponse {
        session_id: sid,
        member: member.name.clone(),
        messages,
    }))
}

fn load_profile_sections(team: &TeamManifest, member: &TeamMember) -> (String, String) {
    let path = team
        .team_dir
        .join("profiles")
        .join(normalize_team_slug(&member.name))
        .join("profile.md");
    let raw = std::fs::read_to_string(path).unwrap_or_else(|_| render_member_profile_md(member));
    let mut persona = String::new();
    let mut behavior = String::new();
    let mut section = "";
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("## Persona") {
            section = "persona";
            continue;
        }
        if trimmed.eq_ignore_ascii_case("## Behavior") {
            section = "behavior";
            continue;
        }
        match section {
            "persona" => {
                persona.push_str(line);
                persona.push('\n');
            }
            "behavior" => {
                behavior.push_str(line);
                behavior.push('\n');
            }
            _ => {}
        }
    }
    if persona.trim().is_empty() {
        persona = format!(
            "You are {}, a {}. Job: {}.",
            member.name, member.role, member.job
        );
    }
    if behavior.trim().is_empty() {
        behavior = render_member_profile_md(member);
    }
    (persona.trim().to_string(), behavior.trim().to_string())
}

fn spawn_web_member_turn(
    state: Arc<WebState>,
    team: TeamManifest,
    member: TeamMember,
    prompt: String,
) {
    tokio::spawn(async move {
        let mut st = read_member_state(&team, &member);
        st.status = "running".to_string();
        st.updated_at = Utc::now().to_rfc3339();
        let _ = write_member_state(&team.team_dir, &st);

        let mut cfg = state.config.read().await.clone();
        let explicit_model = member.provider.is_some() || member.model.is_some();
        if let Some(ref p) = member.provider {
            if !p.trim().is_empty() {
                cfg.model.provider = p.clone();
            }
        }
        if let Some(ref m) = member.model {
            if !m.trim().is_empty() {
                cfg.model.default = m.clone();
            }
        }
        let effort = ReasoningEffort::from_str_loose(&member.reasoning_effort)
            .unwrap_or(ReasoningEffort::High);

        let (persona, behavior) = load_profile_sections(&team, &member);
        let team_ctx = render_teammates_prompt(&team, &member.name);
        let team_for_tools = team.clone();
        let name_for_tools = member.name.clone();
        let is_orch = member.is_orchestrator;

        let extra_tools: harness_app::runtime::ExtraToolRegistrar = Arc::new(move |registry| {
            let t = team_for_tools.clone();
            let n = name_for_tools.clone();
            Box::pin(async move {
                let reg_dyn: Arc<dyn harness_core::ToolRegistry> = registry;
                register_team_tools(&reg_dyn, t, n, is_orch).await
            })
        });

        let options = AppSessionOptions {
            interactive: false,
            explicit_model,
            system_prompt_prefix: None,
            extra_tools: Some(extra_tools),
            approval_mode_override: None,
            shared_store: Some(state.store.clone()),
            shared_subagent_registry: None,
            command_bans: None,
            is_team_worker: !member.is_orchestrator,
            team_context: Some(team_ctx),
            profile_persona: Some(persona),
            profile_behavior: Some(behavior),
        };

        let team_obs = team.clone();
        let member_obs = member.clone();
        let observer: AgentObserver = Arc::new(move |event| match event {
            AgentEvent::ToolExecuting { name, arguments } => {
                let mut cur = read_member_state(&team_obs, &member_obs);
                cur.status = "running".to_string();
                cur.latest_tool_call =
                    Some(format!("{name}({})", clip_line(&arguments.to_string(), 96)));
                cur.updated_at = Utc::now().to_rfc3339();
                let _ = write_member_state(&team_obs.team_dir, &cur);
            }
            AgentEvent::ToolExecuted {
                name,
                output,
                is_error,
                ..
            } => {
                let mut cur = read_member_state(&team_obs, &member_obs);
                let tag = if is_error { "err" } else { "ok" };
                cur.latest_tool_result =
                    Some(format!("[{tag}] {name}: {}", clip_line(&output, 96)));
                cur.updated_at = Utc::now().to_rfc3339();
                let _ = write_member_state(&team_obs.team_dir, &cur);
            }
            _ => {}
        });

        let sid = member_session_id(&team.name, &member.name);
        let rt_res = AppRuntime::prepare(
            cfg,
            state.cred_manager.clone(),
            state.discovery.clone(),
            SessionSelection::Resume(sid),
            options,
            Some(observer),
        )
        .await;

        let mut final_status = "idle";
        match rt_res {
            Ok(rt) => {
                let mut ag = rt.agent.lock().await;
                ag.set_reasoning_effort(Some(effort));
                if let Err(err) = ag.run_turn(&prompt, CancellationToken::new()).await {
                    final_status = "error";
                    let mut cur = read_member_state(&team, &member);
                    cur.latest_tool_result = Some(format!("[err] {err}"));
                    cur.status = final_status.to_string();
                    cur.updated_at = Utc::now().to_rfc3339();
                    let _ = write_member_state(&team.team_dir, &cur);
                    return;
                }
            }
            Err(err) => {
                final_status = "error";
                let mut cur = read_member_state(&team, &member);
                cur.latest_tool_result = Some(format!("[err] init: {err}"));
                cur.status = final_status.to_string();
                cur.updated_at = Utc::now().to_rfc3339();
                let _ = write_member_state(&team.team_dir, &cur);
                return;
            }
        }

        let mut cur = read_member_state(&team, &member);
        cur.status = final_status.to_string();
        cur.updated_at = Utc::now().to_rfc3339();
        let _ = write_member_state(&team.team_dir, &cur);
    });
}

fn clip_line(text: &str, max: usize) -> String {
    let single = text.replace(['\n', '\r'], " ");
    let t = single.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    let prefix: String = t.chars().take(max.saturating_sub(1)).collect();
    format!("{prefix}…")
}
