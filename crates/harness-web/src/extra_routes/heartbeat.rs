use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;

use harness_core::ToolRegistry;
use harness_plugins::SkillLoader;

use crate::state::WebState;

const GIT_STATUS_TIMEOUT: Duration = Duration::from_secs(2);
const GIT_STATUS_CACHE_TTL: Duration = Duration::from_secs(5);
const SKILLS_COUNT_CACHE_TTL: Duration = Duration::from_secs(30);

type GitCacheEntry = (PathBuf, Instant, Option<(String, usize)>);
type SkillsCacheEntry = (PathBuf, PathBuf, Instant, usize);

static GIT_STATUS_CACHE: OnceLock<Mutex<Option<GitCacheEntry>>> = OnceLock::new();
static SKILLS_COUNT_CACHE: OnceLock<Mutex<Option<SkillsCacheEntry>>> = OnceLock::new();

#[derive(Deserialize)]
pub(super) struct HeartbeatQuery {
    session_id: Option<String>,
}

/// Async `git status --porcelain -b` bounded by [`GIT_STATUS_TIMEOUT`] with zero polling.
async fn git_status_cached(ws: &Path) -> Option<(String, usize)> {
    let cache = GIT_STATUS_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((ref cached_ws, at, ref val)) = *guard {
            if cached_ws == ws && at.elapsed() < GIT_STATUS_CACHE_TTL {
                return val.clone();
            }
        }
    }

    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["status", "--porcelain", "-b"])
        .current_dir(ws)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    // The web daemon runs detached without a console; without this flag every cached
    // `git status` refresh pops a visible console window on Windows.
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let parsed = match tokio::time::timeout(GIT_STATUS_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines();
            let branch = lines
                .next()
                .unwrap_or("## unknown")
                .strip_prefix("## ")
                .and_then(|s| s.split("...").next())
                .unwrap_or("unknown")
                .to_string();
            let dirty = lines.count();
            Some((branch, dirty))
        }
        _ => None,
    };

    if let Ok(mut guard) = cache.lock() {
        *guard = Some((ws.to_path_buf(), Instant::now(), parsed.clone()));
    }
    parsed
}

/// Count loaded skills with a short TTL so heartbeats do not re-walk every `SKILL.md` on disk.
fn skills_count_cached(skills_dir: &Path, ws_skills: &Path) -> usize {
    let cache = SKILLS_COUNT_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((ref d1, ref d2, at, count)) = *guard {
            if d1 == skills_dir && d2 == ws_skills && at.elapsed() < SKILLS_COUNT_CACHE_TTL {
                return count;
            }
        }
    }
    let mut count = 0usize;
    if let Ok(skills) = SkillLoader::load_skills_from_dir(skills_dir) {
        count += skills.len();
    }
    if ws_skills.exists() {
        if let Ok(skills) = SkillLoader::load_skills_from_dir(ws_skills) {
            count += skills.len();
        }
    }
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((
            skills_dir.to_path_buf(),
            ws_skills.to_path_buf(),
            Instant::now(),
            count,
        ));
    }
    count
}

pub(super) async fn get_heartbeat(
    State(state): State<Arc<WebState>>,
    Query(query): Query<HeartbeatQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (ws, skills_dir, mcp_servers_count) = {
        let cfg = state.config.read().await;
        (
            cfg.paths.workspace_root.clone(),
            cfg.paths.skills_dir.clone(),
            cfg.mcp.servers.len(),
        )
    };

    let git_status = git_status_cached(&ws)
        .await
        .map(|(branch, dirty)| serde_json::json!({ "branch": branch, "dirty": dirty }));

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
    let ws_skills = ws.join(".harness/skills");
    let skills_count =
        tokio::task::spawn_blocking(move || skills_count_cached(&skills_dir, &ws_skills))
            .await
            .unwrap_or(0);

    let mut tools_list = Vec::new();
    let mut context_tokens = 0u32;
    let mut session_busy = false;
    if let Some(sid) = query.session_id.as_deref() {
        if let Some(h) = state.sessions.lock().await.get(sid).cloned() {
            session_busy =
                h.turn_running.load(Ordering::SeqCst) || h.compacting.load(Ordering::SeqCst);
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
        "mcp_servers_count": mcp_servers_count,
        "context_tokens": context_tokens,
    })))
}
