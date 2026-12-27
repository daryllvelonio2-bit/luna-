//! Pinned-skills and self-update routes (split from extra_routes.rs for the
//! 2,000-line file rule); facaded through `extra_routes`.

use super::*;

/// Read a response body up to `cap` bytes (truncating past it) instead of `resp.bytes()` /
/// `resp.json()`, which accumulate without bound.
async fn read_capped(mut resp: reqwest::Response, cap: usize) -> Result<Vec<u8>, reqwest::Error> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len() + chunk.len() > cap {
            break;
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn read_json_capped_local(
    resp: reqwest::Response,
    cap: usize,
) -> Result<serde_json::Value, String> {
    let bytes = read_capped(resp, cap).await.map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
pub struct PinnedSkillsQuery {
    pub session_id: Option<String>,
}

#[derive(Serialize)]
pub struct PinnedSkillEntry {
    pub name: String,
    pub scope: String,
    pub description: String,
}

#[derive(Serialize)]
pub struct PinnedSkillsResponse {
    pub global: Vec<String>,
    pub session: Vec<String>,
    pub all: Vec<String>,
    pub items: Vec<PinnedSkillEntry>,
}

pub async fn get_pinned_skills(
    State(state): State<Arc<WebState>>,
    Query(query): Query<PinnedSkillsQuery>,
) -> Result<Json<PinnedSkillsResponse>, (StatusCode, String)> {
    let cfg = state.config.read().await;
    let global = cfg.agent.pinned_skills.clone();
    let session = if let Some(sid) = &query.session_id {
        state.store.get_pinned_skills(sid).await.unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut all = global.clone();
    for s in &session {
        if !all
            .iter()
            .any(|existing| harness_plugins::names_match(existing, s))
        {
            all.push(s.clone());
        }
    }

    let available = gather_available_skills(&cfg);
    let mut items = Vec::new();
    for g in &global {
        let desc = available
            .iter()
            .find(|s| harness_plugins::names_match(&s.name, g))
            .map(|s| s.description.clone())
            .unwrap_or_default();
        items.push(PinnedSkillEntry {
            name: g.clone(),
            scope: "global".to_string(),
            description: desc,
        });
    }
    for s in &session {
        if !global.iter().any(|g| harness_plugins::names_match(g, s)) {
            let desc = available
                .iter()
                .find(|item| harness_plugins::names_match(&item.name, s))
                .map(|item| item.description.clone())
                .unwrap_or_default();
            items.push(PinnedSkillEntry {
                name: s.clone(),
                scope: "session".to_string(),
                description: desc,
            });
        }
    }

    Ok(Json(PinnedSkillsResponse {
        global,
        session,
        all,
        items,
    }))
}

#[derive(Deserialize)]
pub struct PinSkillsPayload {
    pub skills: Vec<String>,
    #[serde(default = "default_session_scope")]
    pub scope: String,
    pub session_id: Option<String>,
}

fn default_session_scope() -> String {
    "session".to_string()
}

pub async fn pin_skills(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<PinSkillsPayload>,
) -> Result<Json<PinnedSkillsResponse>, (StatusCode, String)> {
    if payload.skills.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "no skills specified to pin".to_string(),
        ));
    }

    let scope = payload.scope.to_ascii_lowercase();
    let is_global = scope == "global";

    if is_global {
        let mut cfg = state.config.write().await;
        for s in &payload.skills {
            let clean = s.trim();
            if !clean.is_empty()
                && !cfg
                    .agent
                    .pinned_skills
                    .iter()
                    .any(|p| harness_plugins::names_match(p, clean))
            {
                cfg.agent.pinned_skills.push(clean.to_string());
            }
        }
        persist_config(&cfg)?;
    } else {
        let sid = payload.session_id.as_deref().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "session_id required when pinning to session".to_string(),
            )
        })?;
        let mut session_pinned = state
            .store
            .get_pinned_skills(sid)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        for s in &payload.skills {
            let clean = s.trim();
            if !clean.is_empty()
                && !session_pinned
                    .iter()
                    .any(|p| harness_plugins::names_match(p, clean))
            {
                session_pinned.push(clean.to_string());
            }
        }
        state
            .store
            .set_pinned_skills(sid, &session_pinned)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    refresh_live_pinned_skills(&state, payload.session_id.as_deref()).await;

    get_pinned_skills(
        State(state),
        Query(PinnedSkillsQuery {
            session_id: payload.session_id,
        }),
    )
    .await
}

#[derive(Deserialize)]
pub struct UnpinSkillPayload {
    pub skill: String,
    pub scope: Option<String>,
    pub session_id: Option<String>,
}

pub async fn unpin_skill(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<UnpinSkillPayload>,
) -> Result<Json<PinnedSkillsResponse>, (StatusCode, String)> {
    let clean = payload.skill.trim();
    if clean.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "no skill specified to unpin".to_string(),
        ));
    }

    let scope = payload
        .scope
        .as_deref()
        .unwrap_or("both")
        .to_ascii_lowercase();
    let unpin_global = scope == "global" || scope == "both";
    let unpin_session = scope == "session" || scope == "both";

    if unpin_global {
        let mut cfg = state.config.write().await;
        cfg.agent
            .pinned_skills
            .retain(|p| !harness_plugins::names_match(p, clean));
        persist_config(&cfg)?;
    }

    if unpin_session {
        if let Some(sid) = &payload.session_id {
            let mut session_pinned = state.store.get_pinned_skills(sid).await.unwrap_or_default();
            session_pinned.retain(|p| !harness_plugins::names_match(p, clean));
            state
                .store
                .set_pinned_skills(sid, &session_pinned)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
    }

    refresh_live_pinned_skills(&state, payload.session_id.as_deref()).await;

    get_pinned_skills(
        State(state),
        Query(PinnedSkillsQuery {
            session_id: payload.session_id,
        }),
    )
    .await
}

fn gather_available_skills(cfg: &harness_core::Config) -> Vec<harness_plugins::Skill> {
    let mut all_skills = Vec::new();
    if let Ok(skills) = harness_plugins::SkillLoader::load_skills_from_dir(&cfg.paths.skills_dir) {
        all_skills.extend(skills);
    }
    let ws_skills = cfg.paths.workspace_root.join(".harness/skills");
    if ws_skills.exists() {
        if let Ok(skills) = harness_plugins::SkillLoader::load_skills_from_dir(&ws_skills) {
            all_skills.extend(skills);
        }
    }
    all_skills.push(harness_plugins::plugin_skill());
    all_skills
}

async fn refresh_live_pinned_skills(state: &Arc<WebState>, target_sid: Option<&str>) {
    let cfg = state.config.read().await;
    let global_pinned = cfg.agent.pinned_skills.clone();
    let available = gather_available_skills(&cfg);

    let sessions = state.sessions.lock().await;
    for (sid, handle) in sessions.iter() {
        if target_sid.is_none() || target_sid == Some(sid.as_str()) {
            let session_pinned = state.store.get_pinned_skills(sid).await.unwrap_or_default();
            let mut combined = session_pinned;
            for g in &global_pinned {
                if !combined.iter().any(|s| harness_plugins::names_match(s, g)) {
                    combined.push(g.clone());
                }
            }
            let resolved = harness_plugins::resolve_pinned_instructions(
                &combined,
                &available,
                Some(&cfg.paths.skills_dir),
            );
            let rt = handle.runtime.lock().await;
            let mut ag = rt.agent.lock().await;
            ag.set_pinned_skills(combined);
            ag.set_pinned_skill_instructions(resolved);
        }
    }
}

#[derive(Serialize)]
pub struct UpdateCheckResponse {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_url: String,
    /// The release's published notes (`body`), so the web popup can expand
    /// the details without leaving the app. Empty when the release has none.
    pub release_notes: String,
}

pub async fn get_update_status(
    State(state): State<Arc<WebState>>,
) -> Result<Json<UpdateCheckResponse>, (StatusCode, String)> {
    // Clone the repo and drop the config guard before any network call: holding the
    // read lock across the request stalled config writes for its whole duration.
    let repo = state.config.read().await.update.repo.clone();
    let release_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut req = state
        .http_client
        .get(&release_url)
        .timeout(std::time::Duration::from_secs(4))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "luna-web/1.0");
    if let Ok(tok) = std::env::var("GITHUB_TOKEN").or_else(|_| std::env::var("GH_TOKEN")) {
        req = req.bearer_auth(tok);
    }

    let current = env!("CARGO_PKG_VERSION").to_string();
    let res = req.send().await;
    if let Ok(resp) = res {
        if resp.status().is_success() {
            if let Ok(body) = read_json_capped_local(resp, 8 * 1024 * 1024).await {
                if let Some(tag) = body.get("tag_name").and_then(|v| v.as_str()) {
                    let latest_ver = tag.strip_prefix('v').unwrap_or(tag).to_string();
                    let has_update = is_version_newer(&current, &latest_ver);
                    let html_url = body
                        .get("html_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let notes = body
                        .get("body")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    return Ok(Json(UpdateCheckResponse {
                        current_version: current,
                        latest_version: latest_ver,
                        has_update,
                        release_url: html_url,
                        release_notes: notes,
                    }));
                }
            }
        }
    }

    Ok(Json(UpdateCheckResponse {
        current_version: current.clone(),
        latest_version: current,
        has_update: false,
        release_url: format!("https://github.com/{repo}/releases"),
        release_notes: String::new(),
    }))
}

fn is_version_newer(current: &str, candidate: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.split('.')
            .filter_map(|p| p.split('-').next().and_then(|n| n.parse::<u64>().ok()))
            .collect()
    };
    let c = parse(current);
    let cand = parse(candidate);
    cand > c
}

#[derive(Serialize)]
pub struct UpdateApplyResponse {
    pub success: bool,
    pub message: String,
}

pub async fn apply_update(
    State(state): State<Arc<WebState>>,
) -> Result<Json<UpdateApplyResponse>, (StatusCode, String)> {
    let repo = state.config.read().await.update.repo.clone();
    let release_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut req = state
        .http_client
        .get(&release_url)
        .timeout(std::time::Duration::from_secs(120))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "luna-web/1.0");
    if let Ok(tok) = std::env::var("GITHUB_TOKEN").or_else(|_| std::env::var("GH_TOKEN")) {
        req = req.bearer_auth(tok);
    }
    let resp = req.send().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to fetch release info: {e}"),
        )
    })?;
    let body: serde_json::Value = read_json_capped_local(resp, 8 * 1024 * 1024)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to parse release response: {e}"),
            )
        })?;

    let assets = body
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "No release assets found".to_string(),
            )
        })?;

    let target_names: &[&str] = if cfg!(target_os = "windows") {
        &["luna-windows-x86_64.zip", "luna-windows-x86_64.exe"]
    } else if cfg!(target_os = "macos") {
        &["luna-macos-x86_64", "luna-macos-aarch64"]
    } else {
        &["luna-linux-x86_64", "luna-linux-x86_64.tar.gz"]
    };

    let mut download_url = None;
    for target in target_names {
        if let Some(asset) = assets.iter().find(|a| {
            a.get("name")
                .and_then(|n| n.as_str())
                .is_some_and(|name| name == *target)
        }) {
            if let Some(url) = asset.get("browser_download_url").and_then(|u| u.as_str()) {
                download_url = Some(url.to_string());
                break;
            }
        }
    }

    let download_url = download_url.ok_or_else(|| {
        (
            StatusCode::BAD_GATEWAY,
            "Could not find matching binary in release assets".to_string(),
        )
    })?;

    let download_resp = state
        .http_client
        .get(&download_url)
        .timeout(std::time::Duration::from_secs(120))
        .header("User-Agent", "luna-web/1.0")
        .send()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Download failed: {e}"),
            )
        })?;
    // Streamed into one Vec under a hard cap (release artifacts are tens of MB): the old
    // `.bytes()` + `.to_vec()` copy held the asset twice in memory.
    let bytes = read_capped(download_resp, 256 * 1024 * 1024)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Read bytes failed: {e}"),
            )
        })?;

    let binary = if bytes.starts_with(b"\x7fELF") || bytes.starts_with(b"MZ") {
        bytes
    } else {
        let cursor = std::io::Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Invalid zip archive: {e}"),
            )
        })?;
        let mut extracted = None;
        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let name = file.name().to_string();
            if name == "luna"
                || name.ends_with("/luna")
                || name == "luna.exe"
                || name.ends_with("/luna.exe")
            {
                use std::io::Read;
                const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;
                let mut buf = Vec::new();
                file.by_ref()
                    .take(MAX_BINARY_BYTES + 1)
                    .read_to_end(&mut buf)
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                if buf.len() as u64 > MAX_BINARY_BYTES {
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        "Binary inside zip is too large".to_string(),
                    ));
                }
                extracted = Some(buf);
                break;
            }
        }
        extracted.ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "No luna binary inside zip".to_string(),
            )
        })?
    };

    let exe = std::env::current_exe().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Cannot find current exe: {e}"),
        )
    })?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "luna".to_string());
    let staging = exe.with_file_name(format!("{name}.new"));

    let old = exe.with_file_name(format!("{name}.old"));
    // Blocking write + rename off the async worker (a slow disk stalled a runtime thread).
    tokio::task::spawn_blocking(move || -> Result<(), (StatusCode, String)> {
        std::fs::write(&staging, &binary).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to write new binary: {e}"),
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // A non-executable staged binary would brick the install: surface it.
            std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).map_err(
                |e| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Failed to mark the new binary executable: {e}"),
                    )
                },
            )?;
        }
        // The backup rename and cleanup are deliberately best-effort: `old` may not exist on
        // first install, and any hard failure resurfaces through the staging rename below.
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&exe, &old).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to move existing binary aside: {e}"),
            )
        })?;
        if let Err(e) = std::fs::rename(&staging, &exe) {
            // Roll back so a failed replacement (e.g. antivirus lock on Windows) never leaves no binary.
            let _ = std::fs::rename(&old, &exe);
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to replace binary: {e}"),
            ));
        }
        // Final cleanup: leaving the backup in place is harmless (next run removes it).
        let _ = std::fs::remove_file(&old);
        Ok(())
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("update install task failed: {e}"),
        )
    })??;

    let tag = body
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("latest");
    Ok(Json(UpdateApplyResponse {
        success: true,
        message: format!(
            "Successfully installed {tag}! Please restart luna (`luna web --stop && luna web`)."
        ),
    }))
}
