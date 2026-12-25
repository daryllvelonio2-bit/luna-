//! Parity routes for the mobile client: the read-mostly surfaces the CLI /
//! TUI already expose but `harness-web` did not, so the mobile
//! app can reach them over the same `/api/*` proxy the connector forwards.
//!
//! Each handler mirrors the JSON shape of the corresponding CLI command:
//! `luna hooks --json`, `luna mcp list/tools --json`, `luna skill list --json`,
//! `luna notes project list --json`, and `luna diff` (per-turn checkpoint diffs).
//! Deliberately absent (see `docs/mobile-parity.md` in luna-mobile-kotlin):
//! skill *install* (owned by `harness-cli`, which `harness-web` cannot depend
//! on), raw `config` get/list/set (the config file carries gateway tokens;
//! the curated `/api/settings` surface is the mobile-safe read), and notes
//! graph/docs generation (file-writing CLI workflow; mobile reads notes via
//! `/api/notes` and `/api/knowledge-graph`).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt as _;
use serde::Deserialize;

use harness_core::hooks::{HookRunner, PROJECT_HOOKS_RELATIVE, USER_HOOKS_RELATIVE};
use harness_mcp::McpStdioClient;
use harness_plugins::{plugin_skill, SkillLoader, PLUGIN_SKILL_NAME};
use harness_scheduler::{automation_skill, AUTOMATION_SKILL_NAME};

use crate::state::WebState;

/// Route-availability flags advertised in `/api/bootstrap` so clients hide
/// unsupported surfaces instead of hard-coding a server version. `voice` is
/// always `false`: voice capture/playback is desktop-only by decision.
pub fn mobile_capabilities() -> serde_json::Value {
    serde_json::json!({
        "voice": false,
        "diff": true,
        "hooks": true,
        "mcp_listing": true,
        "mcp_tools": true,
        "skills_listing": true,
        "skills_install": false,
        "config_raw": false,
        "settings": true,
        "memory_store_ops": true,
        "notes_projects": true,
        "notes_graph_build": false,
        "plugin_ui_assets": true,
    })
}

pub fn parity_router() -> Router<Arc<WebState>> {
    Router::new()
        .route("/api/hooks", get(list_hooks))
        .route("/api/mcp", get(list_mcp_servers))
        .route("/api/mcp/tools", get(list_mcp_tools))
        .route("/api/skills", get(list_skills))
        .route(
            "/api/notes/projects",
            get(list_note_projects).post(create_note_project),
        )
        .route("/api/notes/projects/{slug}/link", post(link_note_project))
        .route("/api/sessions/{session_id}/diff", get(get_session_diff))
        .route("/api/appearance", get(get_appearance).post(save_appearance))
}

// ---------------------------------------------------------------------------
// External Appearance (`~/.luna/appearance.yaml`)
// ---------------------------------------------------------------------------

const MAX_APPEARANCE_BYTES: usize = 256 * 1024;
const APPEARANCE_ENV_VAR: &str = "LUNA_APPEARANCE";
const APPEARANCE_FILE_RELATIVE: &str = ".luna/appearance.yaml";

fn resolve_appearance_path() -> std::path::PathBuf {
    if let Ok(raw) = std::env::var(APPEARANCE_ENV_VAR) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return std::path::PathBuf::from(trimmed);
        }
    }
    harness_core::config::home_dir().join(APPEARANCE_FILE_RELATIVE)
}

#[derive(Debug, Deserialize)]
struct SaveAppearanceRequest {
    yaml: String,
}

async fn get_appearance() -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let path = resolve_appearance_path();
    let exists = path.exists();
    let yaml = if exists {
        std::fs::read_to_string(&path)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    } else {
        String::new()
    };
    Ok(Json(serde_json::json!({
        "path": path.display().to_string(),
        "exists": exists,
        "yaml": yaml,
    })))
}

async fn save_appearance(
    Json(req): Json<SaveAppearanceRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if req.yaml.len() > MAX_APPEARANCE_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("appearance YAML exceeds {MAX_APPEARANCE_BYTES} bytes"),
        ));
    }
    let path = resolve_appearance_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    std::fs::write(&path, req.yaml.as_bytes())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "path": path.display().to_string(),
        "bytes": req.yaml.len(),
    })))
}

// ---------------------------------------------------------------------------
// Hooks (`luna hooks --json`)
// ---------------------------------------------------------------------------

async fn list_hooks(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await.clone();
    let runner = HookRunner::load(&cfg.paths.workspace_root, &cfg.hooks)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let bound = runner.bound();

    let home = harness_core::config::home_dir();
    let user_file = (home != std::path::Path::new(".")).then(|| home.join(USER_HOOKS_RELATIVE));
    let project_file = cfg.paths.workspace_root.join(PROJECT_HOOKS_RELATIVE);

    let hooks: Vec<serde_json::Value> = bound
        .iter()
        .map(|(event, spec)| {
            serde_json::json!({
                "event": event.as_str(),
                "matcher": spec.matcher,
                "command": spec.command,
                "timeout_secs": spec.timeout_secs.unwrap_or(cfg.hooks.timeout_secs),
            })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "enabled": cfg.hooks.enabled,
        "trust_workspace": cfg.hooks.trust_workspace,
        "timeout_secs": runner.timeout().as_secs(),
        "disabled_events": cfg.hooks.disabled,
        "user_file": user_file.as_ref().map(|path| path.display().to_string()),
        "user_file_exists": user_file.as_ref().map(|path| path.is_file()),
        "project_file": project_file.display().to_string(),
        "project_file_exists": project_file.is_file(),
        "hooks": hooks,
    })))
}

// ---------------------------------------------------------------------------
// MCP servers (`luna mcp list` / `luna mcp tools`)
// ---------------------------------------------------------------------------

async fn list_mcp_servers(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let mcp = &cfg.mcp;
    // Mirrors the CLI's `list` JSON. Env vars are intentionally not exposed:
    // server env commonly carries API tokens (the CLI never prints it either).
    let servers: Vec<serde_json::Value> = mcp
        .servers
        .iter()
        .map(|server| {
            serde_json::json!({
                "name": server.name,
                "command": server.command,
                "args": server.args,
                "enabled": server.enabled,
                "tools": server.tools,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "enabled": mcp.enabled,
        "startup_timeout_secs": mcp.startup_timeout_secs,
        "call_timeout_secs": mcp.call_timeout_secs,
        "servers": servers,
    })))
}

/// How many MCP servers `GET /api/mcp/tools` starts at once. Matches the
/// bound the CLI tool dispatcher uses, for the same reason: hide startup
/// latency without turning one request into a process fork bomb.
const MAX_CONCURRENT_MCP_STARTS: usize = 4;

async fn list_mcp_tools(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await.clone();
    if cfg.mcp.servers.is_empty() {
        return Ok(Json(serde_json::json!({
            "enabled": cfg.mcp.enabled,
            "servers": [],
        })));
    }

    let mcp = cfg.mcp.clone();
    // Owned snapshots per server: the bounded stream below moves each future,
    // so it cannot borrow from `mcp` across items.
    struct McpServerSnapshot {
        name: String,
        command: String,
        args: Vec<String>,
        env: std::collections::BTreeMap<String, String>,
        cwd: Option<std::path::PathBuf>,
        allowed_tools: Vec<String>,
    }
    let enabled_servers: Vec<McpServerSnapshot> = mcp
        .servers
        .iter()
        .filter(|server| server.enabled)
        .map(|server| McpServerSnapshot {
            name: server.name.clone(),
            command: server.command.clone(),
            args: server.args.clone(),
            env: server.env.clone(),
            cwd: server.cwd.clone(),
            allowed_tools: server.tools.clone(),
        })
        .collect();
    let startup_timeout_secs = mcp.startup_timeout_secs;
    let call_timeout_secs = mcp.call_timeout_secs;
    let report: Vec<(String, Result<Vec<String>, String>)> =
        futures_util::stream::iter(enabled_servers)
            .map(|snapshot| async move {
                let McpServerSnapshot {
                    name,
                    command,
                    args,
                    env,
                    cwd: cwd_raw,
                    allowed_tools,
                } = snapshot;
                let args_ref: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                let cwd = cwd_raw.as_ref().map(|dir| {
                    std::path::PathBuf::from(harness_core::config::expand_tilde(
                        &dir.to_string_lossy(),
                    ))
                });
                let outcome = match McpStdioClient::spawn(
                    &command,
                    &args_ref,
                    &env,
                    cwd.as_deref(),
                    startup_timeout_secs,
                    call_timeout_secs,
                )
                .await
                {
                    Ok(client) => client.list_tools().await.map(|tools| {
                        let allowed: std::collections::HashSet<&str> =
                            allowed_tools.iter().map(|s| s.as_str()).collect();
                        tools
                            .into_iter()
                            .filter(|t| allowed.is_empty() || allowed.contains(t.name.as_str()))
                            .map(|t| format!("mcp__{}__{}", name, t.name))
                            .collect::<Vec<_>>()
                    }),
                    Err(e) => Err(e),
                };
                (name, outcome.map_err(|e| e.to_string()))
            })
            .buffered(MAX_CONCURRENT_MCP_STARTS)
            .collect()
            .await;

    let servers: Vec<serde_json::Value> = report
        .iter()
        .map(|(name, outcome)| match outcome {
            Ok(tools) => serde_json::json!({ "name": name, "tools": tools }),
            Err(error) => serde_json::json!({ "name": name, "error": error }),
        })
        .collect();
    Ok(Json(serde_json::json!({
        "enabled": mcp.enabled,
        "servers": servers,
    })))
}

// ---------------------------------------------------------------------------
// Skills (`luna skill list`) — listing only; install stays CLI-owned.
// ---------------------------------------------------------------------------

async fn list_skills(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let mut skills: Vec<serde_json::Value> = Vec::new();

    let push_dir = |dir: &std::path::Path, source: &str, out: &mut Vec<serde_json::Value>| {
        if let Ok(loaded) = SkillLoader::load_skills_from_dir(dir) {
            for s in loaded {
                out.push(serde_json::json!({
                    "name": s.name,
                    "description": s.description,
                    "path": s.file_path.display().to_string(),
                    "has_command": s.command.is_some(),
                    "source": source,
                }));
            }
        }
    };
    push_dir(&cfg.paths.skills_dir, "global", &mut skills);
    let ws_skills = cfg.paths.workspace_root.join(".harness/skills");
    if ws_skills.exists() {
        push_dir(&ws_skills, "workspace", &mut skills);
    }

    let has_skill = |name: &str| {
        skills.iter().any(|item| {
            item.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| harness_plugins::names_match(n, name))
        })
    };
    let has_automation = has_skill(AUTOMATION_SKILL_NAME);
    let has_plugin = has_skill(PLUGIN_SKILL_NAME);
    if !has_automation {
        let s = automation_skill();
        skills.push(serde_json::json!({
            "name": s.name,
            "description": s.description,
            "path": s.file_path.display().to_string(),
            "has_command": s.command.is_some(),
            "source": "builtin",
        }));
    }
    if !has_plugin {
        let s = plugin_skill();
        skills.push(serde_json::json!({
            "name": s.name,
            "description": s.description,
            "path": s.file_path.display().to_string(),
            "has_command": s.command.is_some(),
            "source": "builtin",
        }));
    }

    Ok(Json(serde_json::json!({ "skills": skills })))
}

// ---------------------------------------------------------------------------
// Notes projects (`luna notes project list|new|link`)
// ---------------------------------------------------------------------------

fn project_json(
    project: &harness_notes::projects::Project,
    note_count: usize,
) -> serde_json::Value {
    serde_json::json!({
        "slug": project.slug,
        "name": project.name,
        "path": project.dir,
        "notes": note_count,
        "source": project.source_root().map(|root| root.display().to_string()),
    })
}

async fn project_note_counts(
    state: &WebState,
) -> Result<BTreeMap<String, usize>, (StatusCode, String)> {
    use harness_core::NotesEngine as _;
    let (notes_dir, notes_db) = {
        let cfg = state.config.read().await;
        (cfg.paths.notes_dir.clone(), cfg.paths.notes_db.clone())
    };
    let engine = harness_notes::FileNotesEngine::new(notes_dir, Some(notes_db))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let notes = engine
        .list_notes(usize::MAX, 0)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for note in &notes {
        let slug = harness_notes::projects::project_from_tags(&note.tags)
            .unwrap_or_else(|| harness_notes::projects::DEFAULT_PROJECT.to_string());
        *counts.entry(slug).or_default() += 1;
    }
    Ok(counts)
}

async fn list_note_projects(
    State(state): State<Arc<WebState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let notes_dir = state.config.read().await.paths.notes_dir.clone();
    let listed = harness_notes::projects::list(&notes_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let counts = project_note_counts(&state).await?;
    let projects: Vec<serde_json::Value> = listed
        .iter()
        .map(|project| project_json(project, counts.get(&project.slug).copied().unwrap_or(0)))
        .collect();
    Ok(Json(serde_json::json!({
        "notes_dir": notes_dir,
        "projects": projects,
    })))
}

#[derive(Deserialize)]
struct CreateNoteProjectReq {
    name: String,
    root: Option<String>,
}

async fn create_note_project(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<CreateNoteProjectReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if payload.name.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "name is required".into()));
    }
    let notes_dir = state.config.read().await.paths.notes_dir.clone();
    let project = harness_notes::projects::ensure(&notes_dir, &payload.name)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(root) = payload.root.as_deref().filter(|s| !s.trim().is_empty()) {
        harness_notes::projects::link_source(&project, Some(std::path::Path::new(root)))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    let counts = project_note_counts(&state).await?;
    Ok(Json(project_json(
        &project,
        counts.get(&project.slug).copied().unwrap_or(0),
    )))
}

#[derive(Deserialize)]
struct LinkNoteProjectReq {
    root: Option<String>,
    clear: Option<bool>,
}

async fn link_note_project(
    State(state): State<Arc<WebState>>,
    Path(slug): Path<String>,
    Json(payload): Json<LinkNoteProjectReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (notes_dir, workspace_root) = {
        let cfg = state.config.read().await;
        (
            cfg.paths.notes_dir.clone(),
            cfg.paths.workspace_root.clone(),
        )
    };
    let wanted = harness_notes::projects::slugify_project(&slug);
    let project = harness_notes::projects::list(&notes_dir)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .find(|candidate| candidate.slug == wanted)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("project '{slug}' does not exist; create it with POST /api/notes/projects first"),
            )
        })?;

    if payload.clear.unwrap_or(false) {
        harness_notes::projects::link_source(&project, None)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let counts = project_note_counts(&state).await?;
        return Ok(Json(project_json(
            &project,
            counts.get(&project.slug).copied().unwrap_or(0),
        )));
    }

    let target = match payload.root.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(root) => {
            let path = std::path::PathBuf::from(root);
            if !path.is_dir() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("source root '{root}' is not a directory"),
                ));
            }
            path
        }
        None => harness_notes::projects::detect_source_root(&workspace_root).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!(
                    "no source tree found at or above '{}'; pass `root`",
                    workspace_root.display()
                ),
            )
        })?,
    };

    harness_notes::projects::link_source(&project, Some(&target))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let counts = project_note_counts(&state).await?;
    Ok(Json(project_json(
        &project,
        counts.get(&project.slug).copied().unwrap_or(0),
    )))
}

// ---------------------------------------------------------------------------
// Session diff (`luna diff` / `/diff`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct SessionDiffQuery {
    turn: Option<u32>,
    all: Option<bool>,
    stat: Option<bool>,
    limit: Option<usize>,
}

async fn get_session_diff(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Query(query): Query<SessionDiffQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let store = harness_core::checkpoint::CheckpointStore::new(
        cfg.paths.checkpoints_dir.clone(),
        cfg.paths.workspace_root.clone(),
    );
    drop(cfg);

    let checkpoints = store
        .list(&session_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if checkpoints.is_empty() {
        return Ok(Json(serde_json::json!({
            "session_id": session_id,
            "turns": [],
        })));
    }

    let stat_only = query.stat.unwrap_or(false);
    let turns = if query.all.unwrap_or(false) {
        let mut diffs = store
            .diff_all(&session_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        // Oldest first (the store's order); cap to the newest `limit` turns,
        // mirroring `luna diff --all --limit` (default 200).
        let limit = query.limit.unwrap_or(200).max(1);
        if diffs.len() > limit {
            diffs = diffs.split_off(diffs.len() - limit);
        }
        diffs
    } else {
        let seq = match query.turn {
            Some(seq) => {
                if !checkpoints.iter().any(|c| c.seq == seq) {
                    return Err((
                        StatusCode::NOT_FOUND,
                        format!("no checkpoint {seq} in session {session_id}"),
                    ));
                }
                seq
            }
            None => checkpoints
                .last()
                .map(|c| c.seq)
                .unwrap_or_else(|| unreachable!("non-empty checkpoint list")),
        };
        vec![store
            .diff(&session_id, seq)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?]
    };

    let turns: Vec<serde_json::Value> = turns
        .iter()
        .map(|turn| {
            let mut value = serde_json::to_value(turn).unwrap_or(serde_json::json!({}));
            let summary = turn.summary();
            value["summary"] = serde_json::to_value(summary).unwrap_or(serde_json::json!({}));
            value["stat"] = serde_json::json!(summary.stat_line());
            if stat_only {
                if let Some(files) = value.get("files").and_then(|f| f.as_array()) {
                    let stat_files: Vec<serde_json::Value> = files
                        .iter()
                        .map(|file| {
                            serde_json::json!({
                                "path": file.get("path"),
                                "kind": file.get("kind"),
                                "additions": file.get("additions"),
                                "deletions": file.get("deletions"),
                                "note": file.get("note"),
                            })
                        })
                        .collect();
                    value["files"] = serde_json::json!(stat_files);
                }
            }
            value
        })
        .collect();

    Ok(Json(serde_json::json!({
        "session_id": session_id,
        "turns": turns,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_hide_voice_and_match_route_availability() {
        let caps = mobile_capabilities();
        assert_eq!(caps["voice"], serde_json::json!(false));
        assert_eq!(caps["diff"], serde_json::json!(true));
        assert_eq!(caps["hooks"], serde_json::json!(true));
        assert_eq!(caps["mcp_listing"], serde_json::json!(true));
        assert_eq!(caps["mcp_tools"], serde_json::json!(true));
        assert_eq!(caps["skills_listing"], serde_json::json!(true));
        assert_eq!(caps["skills_install"], serde_json::json!(false));
        assert_eq!(caps["config_raw"], serde_json::json!(false));
        assert_eq!(caps["memory_store_ops"], serde_json::json!(true));
        assert_eq!(caps["notes_projects"], serde_json::json!(true));
        assert_eq!(caps["notes_graph_build"], serde_json::json!(false));
    }
}
