use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;

use harness_core::ToolRegistry;
use harness_plugins::SkillLoader;

use crate::state::WebState;

#[derive(Deserialize)]
pub(super) struct HeartbeatQuery {
    session_id: Option<String>,
}

/// `git status --porcelain -b` stdout, killed after 2s. Runs on a blocking thread.
fn git_status_text(ws: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let mut child = std::process::Command::new("git")
        .args(["status", "--porcelain", "-b"])
        .current_dir(ws)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                break;
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => return None,
        }
    }
    let mut text = String::new();
    child.stdout.take()?.read_to_string(&mut text).ok()?;
    Some(text)
}

pub(super) async fn get_heartbeat(
    State(state): State<Arc<WebState>>,
    Query(query): Query<HeartbeatQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await.clone();
    let ws = cfg.paths.workspace_root.clone();

    // Off the async worker and time-bounded: a slow/hung `git status` on a large tree
    // must not stall a runtime thread per heartbeat.
    let git_text = {
        let ws = ws.clone();
        tokio::task::spawn_blocking(move || git_status_text(&ws))
            .await
            .ok()
            .flatten()
    };
    let git_status = git_text.map(|text| {
        let mut lines = text.lines();
        let branch = lines
            .next()
            .unwrap_or("## unknown")
            .strip_prefix("## ")
            .and_then(|s| s.split("...").next())
            .unwrap_or("unknown")
            .to_string();
        let dirty = lines.count();
        serde_json::json!({ "branch": branch, "dirty": dirty })
    });

    #[cfg(target_os = "linux")]
    let rss_mb = std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map(|pages| (pages * 4096) as f64 / (1024.0 * 1024.0));
    #[cfg(not(target_os = "linux"))]
    let rss_mb: Option<f64> = None;

    let (active_sessions, busy_sessions, mut busy_session_ids) = {
        let map = state.sessions.lock().await;
        let ids: Vec<String> = map
            .iter()
            .filter(|(_, h)| h.is_busy())
            .map(|(id, _)| id.clone())
            .collect();
        (map.len(), ids.len(), ids)
    };
    {
        let active_turns = state.active_turns.lock().unwrap_or_else(|e| e.into_inner());
        for (sid, snap) in active_turns.iter() {
            if snap.active && !busy_session_ids.contains(sid) {
                busy_session_ids.push(sid.clone());
            }
        }
    }
    let mut skills_count = 0usize;
    if let Ok(skills) = SkillLoader::load_skills_from_dir(&cfg.paths.skills_dir) {
        skills_count += skills.len();
    }
    let ws_skills = ws.join(".harness/skills");
    if ws_skills.exists() {
        if let Ok(skills) = SkillLoader::load_skills_from_dir(&ws_skills) {
            skills_count += skills.len();
        }
    }

    let mut tools_list = Vec::new();
    let mut context_tokens = 0u32;
    let mut session_busy = false;
    if let Some(sid) = query.session_id.as_deref() {
        if let Some(h) = state.sessions.lock().await.get(sid).cloned() {
            session_busy = h.turn_running.load(Ordering::SeqCst)
                || h.compacting.load(Ordering::SeqCst);
            if let Ok(rt) = h.runtime.try_lock() {
                if let Ok(ag) = rt.agent.try_lock() {
                    if let Ok(tools) = ag.registry().list_tools().await {
                        tools_list = tools.into_iter().map(|t| t.name).collect();
                    }
                    context_tokens = ag.estimate_session_tokens().await.unwrap_or(0);
                }
            }
        }
    }

    Ok(Json(serde_json::json!({
        "pid": std::process::id(),
        "rss_mb": rss_mb,
        "workspace_root": ws.display().to_string(),
        "git": git_status,
        "active_sessions": active_sessions,
        "busy_sessions": busy_sessions,
        "busy_session_ids": busy_session_ids,
        "session_busy": session_busy,
        "tools_count": tools_list.len(),
        "tools": tools_list,
        "skills_count": skills_count,
        "mcp_servers_count": cfg.mcp.servers.len(),
        "context_tokens": context_tokens,
    })))
}
