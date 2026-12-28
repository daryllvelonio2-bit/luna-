//! Multi-agent team REST API endpoints for the Web Team Visualization UI.
//!
//! - `GET  /api/teams` — list registered teams
//! - `GET  /api/teams/{name}` — manifest, live member states, recent messages, and `BOARD.md`
//! - `POST /api/teams/{name}/orchestrator/send` — send a user message to the orchestrator
//! - `POST /api/teams/{name}/members/{member}/message` — message a member (optionally running a turn)
//! - `GET  /api/teams/{name}/members/{member}/transcript` — load a member's full conversation
//! - `POST /api/teams/{name}/board` — update shared `BOARD.md`

use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use harness_core::team::{
    list_registered_teams, load_team, member_session_id, normalize_team_slug,
    read_all_member_states, read_board, read_messages_log, send_team_message, write_board,
    TeamManifest, TeamMemberState, TeamMessage,
};
use harness_core::{Role, SessionStore};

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
    let sid = member_session_id(&team.name, &orch.name);
    tokio::spawn(async move { wake_member_session(state, sid, prompt).await });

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
        let sid = member_session_id(&team.name, &member.name);
        let prompt = format!(
            "[Team message from {} · {} · {}]\n\n{}",
            from, kind, msg.ts, body
        );
        tokio::spawn(async move { wake_member_session(state, sid, prompt).await });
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

/// Deliver a prompt to a member session through the normal session send
/// semantics (idle start / busy steer), exactly like the TUI composer.
/// Team binding (persona/tools/model) already happened on session open.
async fn wake_member_session(state: Arc<WebState>, session_id: String, prompt: String) {
    let handle = match state.get_or_open_session(&session_id, None).await {
        Ok(h) => h,
        Err(err) => {
            tracing::warn!("team wake: could not open {session_id}: {err}");
            return;
        }
    };
    {
        let rt = handle.runtime.lock().await;
        if rt.approval_level() == harness_core::ApprovalLevel::Auto && !rt.auto_decider_ready() {
            return;
        }
    }
    let pending = prompt.clone();
    if handle
        .turn_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        let steered = {
            if let Ok(mut q) = handle.steer_handle.lock() {
                q.push_back(prompt);
                true
            } else {
                false
            }
        };
        if !steered {
            handle.queued_messages.lock().await.push_back(pending);
        }
        if handle
            .turn_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            if let Some(next) = crate::state::pop_next_turn_prompt(&handle).await {
                crate::routes::spawn_session_turn(
                    state,
                    session_id,
                    handle,
                    crate::routes::SessionTurnInput::Prompt(next),
                );
            } else {
                handle.turn_running.store(false, Ordering::SeqCst);
            }
        }
        return;
    }
    crate::routes::spawn_session_turn(
        state,
        session_id,
        handle,
        crate::routes::SessionTurnInput::Prompt(prompt),
    );
}
