//! Schedule (automation) REST endpoints for the web GUI.
//!
//! Split out of `routes.rs` to keep that file under the 2,000-line limit; the router in
//! `routes.rs` mounts these handlers under `/api/schedules*`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use harness_scheduler::{
    DeliveryTarget, ExecutionMode, ScheduleCreateOptions, ScheduleTask, ScheduleUpdateOptions,
};

use crate::state::WebState;

/// The schedule endpoints as a standalone router, merged into the main router by `routes.rs`.
pub fn schedule_router() -> Router<Arc<WebState>> {
    Router::new()
        .route(
            "/api/schedules",
            get(list_schedules).post(create_schedule_task),
        )
        .route(
            "/api/schedules/{task_id}/toggle",
            post(toggle_schedule_task),
        )
        .route("/api/schedules/{task_id}/run", post(run_schedule_task))
        .route(
            "/api/schedules/{task_id}",
            get(get_schedule_task)
                .put(update_schedule_task)
                .patch(update_schedule_task)
                .delete(delete_schedule_task),
        )
}

async fn list_schedules(
    State(state): State<Arc<WebState>>,
) -> Result<Json<Vec<ScheduleTask>>, (StatusCode, String)> {
    let tasks = state
        .scheduler
        .store()
        .list()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(tasks))
}

async fn get_schedule_task(
    State(state): State<Arc<WebState>>,
    Path(task_id): Path<String>,
) -> Result<Json<ScheduleTask>, (StatusCode, String)> {
    let task = state
        .scheduler
        .store()
        .get(&task_id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(task))
}

fn parse_delivery_target(target: Option<&str>, session_id: Option<&str>) -> DeliveryTarget {
    match target.unwrap_or("new_session_each_run") {
        "existing_session" => DeliveryTarget::ExistingSession {
            session_id: session_id.unwrap_or_default().to_string(),
        },
        "single_new_session" => DeliveryTarget::SingleNewSession {
            session_id: session_id.filter(|s| !s.is_empty()).map(str::to_string),
        },
        _ => DeliveryTarget::NewSessionEachRun,
    }
}

#[derive(Deserialize)]
struct CreateScheduleReq {
    name: Option<String>,
    title: Option<String>,
    instruction: Option<String>,
    prompt: Option<String>,
    rule: Option<String>,
    schedule_type: Option<String>,
    cron_expr: Option<String>,
    interval_secs: Option<u64>,
    target: Option<String>,
    session_id: Option<String>,
    require_approval: Option<bool>,
    profile: Option<String>,
    execution_mode: Option<String>,
    active_window: Option<String>,
    trigger_command: Option<String>,
    trigger_logic: Option<String>,
}

async fn create_schedule_task(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<CreateScheduleReq>,
) -> Result<Json<ScheduleTask>, (StatusCode, String)> {
    let name = payload
        .name
        .or(payload.title)
        .unwrap_or_default()
        .trim()
        .to_string();
    let instruction = payload
        .instruction
        .or(payload.prompt)
        .unwrap_or_default()
        .trim()
        .to_string();
    if name.is_empty() || instruction.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "name and instruction are required".to_string(),
        ));
    }

    let execution_mode = match payload.execution_mode.as_deref() {
        Some(raw) => {
            ExecutionMode::from_str_lossy(raw).map_err(|e| (StatusCode::BAD_REQUEST, e))?
        }
        None => ExecutionMode::Scheduled,
    };

    let rule = if let Some(r) = payload.rule.filter(|s| !s.trim().is_empty()) {
        r.trim().to_string()
    } else if execution_mode == ExecutionMode::Continuous {
        "continuous".to_string()
    } else if payload.schedule_type.as_deref() == Some("interval") {
        format!("every:{}", payload.interval_secs.unwrap_or(3600))
    } else {
        payload
            .cron_expr
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "0 9 * * 1-5".to_string())
    };

    let target = parse_delivery_target(payload.target.as_deref(), payload.session_id.as_deref());
    let require_approval = payload.require_approval.unwrap_or(false);

    let task = state
        .scheduler
        .store()
        .create_with_options(ScheduleCreateOptions {
            id: None,
            name,
            instruction,
            rule,
            delivery_target: target,
            plugin_id: None,
            require_approval,
            profile: payload.profile,
            execution_mode,
            active_window: payload.active_window,
            trigger_command: payload.trigger_command,
            trigger_logic: payload.trigger_logic,
        })
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    Ok(Json(task))
}

#[derive(Deserialize)]
struct UpdateScheduleReq {
    name: Option<String>,
    instruction: Option<String>,
    rule: Option<String>,
    paused: Option<bool>,
    target: Option<String>,
    session_id: Option<String>,
    require_approval: Option<bool>,
    profile: Option<String>,
    execution_mode: Option<String>,
    active_window: Option<String>,
    trigger_command: Option<String>,
    trigger_logic: Option<String>,
}

async fn update_schedule_task(
    State(state): State<Arc<WebState>>,
    Path(task_id): Path<String>,
    Json(payload): Json<UpdateScheduleReq>,
) -> Result<Json<ScheduleTask>, (StatusCode, String)> {
    let delivery_target = payload
        .target
        .as_deref()
        .map(|t| parse_delivery_target(Some(t), payload.session_id.as_deref()));

    let execution_mode = match payload.execution_mode.as_deref() {
        Some(raw) => {
            Some(ExecutionMode::from_str_lossy(raw).map_err(|e| (StatusCode::BAD_REQUEST, e))?)
        }
        None => None,
    };

    if payload.paused == Some(true) {
        state.scheduler.cancel_task(&task_id);
    }

    let updated = state
        .scheduler
        .store()
        .update_with_options(
            &task_id,
            ScheduleUpdateOptions {
                name: payload.name,
                instruction: payload.instruction,
                rule: payload.rule,
                delivery_target,
                paused: payload.paused,
                require_approval: payload.require_approval,
                profile: payload.profile.map(Some),
                execution_mode,
                active_window: payload.active_window.map(Some),
                trigger_command: payload.trigger_command.map(Some),
                trigger_logic: payload.trigger_logic.map(Some),
            },
        )
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    Ok(Json(updated))
}

async fn run_schedule_task(
    State(state): State<Arc<WebState>>,
    Path(task_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let task = state
        .scheduler
        .store()
        .get(&task_id)
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;

    // The in-flight mark is what keeps a double click — or a due tick racing this call — from
    // running the same automation twice and overwriting each other's delivery receipt.
    if state.scheduler.is_running(&task_id) {
        return Err((
            StatusCode::CONFLICT,
            format!("automation '{}' is already running", task.name),
        ));
    }

    // A session the target already names is echoed back; one that still has to be created is left
    // to the delivery handler, so a refused run leaves no stray empty session behind.
    let session_id = match &task.delivery_target {
        DeliveryTarget::ExistingSession { session_id } if !session_id.trim().is_empty() => {
            Some(session_id.clone())
        }
        DeliveryTarget::SingleNewSession {
            session_id: Some(sid),
        } if !sid.trim().is_empty() => Some(sid.clone()),
        _ => None,
    };

    let bg_state = Arc::clone(&state);
    let bg_task_id = task_id.clone();
    tokio::spawn(async move {
        // The scheduler's own path marks the task in flight, records exactly one receipt, and
        // registers the cancellation token the pause and delete routes need to wake a sleep.
        let handler = bg_state.cancellable_schedule_delivery_handler();
        if let Err(err) = bg_state
            .scheduler
            .run_now_cancellable(&bg_task_id, &handler)
            .await
        {
            tracing::warn!(
                "manual schedule run '{}' did not complete: {}",
                bg_task_id,
                err
            );
        }
    });

    Ok(Json(serde_json::json!({
        "task_id": task_id,
        "session_id": session_id,
        "status": "running"
    })))
}

async fn toggle_schedule_task(
    State(state): State<Arc<WebState>>,
    Path(task_id): Path<String>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Json<ScheduleTask>, (StatusCode, String)> {
    let paused = if let Some(p) = payload.get("paused").and_then(|v| v.as_bool()) {
        p
    } else {
        !payload
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    };
    if paused {
        state.scheduler.cancel_task(&task_id);
    }
    let updated = state
        .scheduler
        .store()
        .update(&task_id, None, None, None, None, Some(paused))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(updated))
}

async fn delete_schedule_task(
    State(state): State<Arc<WebState>>,
    Path(task_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    state.scheduler.cancel_task(&task_id);
    state
        .scheduler
        .store()
        .delete(&task_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::OK)
}
