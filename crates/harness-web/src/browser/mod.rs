//! Built-in controlled browser backend powered by the `agent-browser` CLI.
//!
//! Each Luna session maps to one isolated headless browser session
//! (`luna-<sanitized_id>`). All subprocess calls are bounded by a timeout,
//! run headless with `CREATE_NO_WINDOW` on Windows, and validate target URLs
//! against loopback/private-network defaults (public URLs require explicit opt-in).

pub mod bridge;
pub mod proxy;
pub mod routes;
pub mod scripts;
pub mod stream;
pub mod tool;

use std::collections::HashMap;
use std::io::Cursor;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use url::Url;

/// Environment override pointing directly to the `agent-browser` binary.
pub const AGENT_BROWSER_ENV: &str = "LUNA_AGENT_BROWSER";
/// Environment flag enabling public `http(s)` origins by default.
pub const ALLOW_PUBLIC_ENV: &str = "LUNA_BROWSER_ALLOW_PUBLIC";
/// Hard timeout per `agent-browser` invocation so a hung page never stalls the daemon.
const BROWSER_CMD_TIMEOUT: Duration = Duration::from_secs(25);
/// Default embedded browser viewport dimensions (CSS pixels).
pub const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
pub const DEFAULT_VIEWPORT_HEIGHT: u32 = 800;
/// Viewport bounds accepted from the UI.
pub const MIN_VIEWPORT_DIM: u32 = 320;
pub const MAX_VIEWPORT_WIDTH: u32 = 2560;
pub const MAX_VIEWPORT_HEIGHT: u32 = 1800;
/// Halo padding (in pixels) kept around cropped element captures for visual context.
const ELEMENT_CROP_PAD_PX: u32 = 10;

/// Per-session cached browser metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserSessionState {
    pub open: bool,
    pub url: String,
    pub title: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub allow_public: bool,
    pub changes_count: usize,
    pub revision: u64,
    /// Monotonic counter bumped whenever Luna's `browser` tool requests live nav/reload.
    #[serde(default)]
    pub nav_seq: u64,
    /// Last tool-requested navigation action (`"reload"`, `"open"`, `"back"`, `"forward"`).
    #[serde(default)]
    pub nav_action: Option<String>,
    /// Optional target URL for tool-requested `"open"`.
    #[serde(default)]
    pub nav_url: Option<String>,
    #[serde(default)]
    pub proxy_origin: Option<String>,
    #[serde(default)]
    pub bridge_token: Option<String>,
}

impl Default for BrowserSessionState {
    fn default() -> Self {
        Self {
            open: false,
            url: String::new(),
            title: String::new(),
            viewport_width: DEFAULT_VIEWPORT_WIDTH,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            allow_public: allow_public_by_env(),
            changes_count: 0,
            revision: 0,
            nav_seq: 0,
            nav_action: None,
            nav_url: None,
            proxy_origin: None,
            bridge_token: None,
        }
    }
}

/// Process-wide coordinator mapping Luna session IDs to isolated `agent-browser` sessions
/// and loopback reverse-proxy listeners for native 60 FPS iframe previews.
#[derive(Default)]
pub struct BrowserManager {
    sessions: Mutex<HashMap<String, BrowserSessionState>>,
    /// Per-session locks so clicks/captures/screenshots on the same tab serialize cleanly.
    locks: Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>,
    /// Per-session loopback reverse proxies for native iframe mode.
    proxies: Mutex<HashMap<String, proxy::ProxySession>>,
}

impl BrowserManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn session_lock(&self, session_id: &str) -> std::sync::Arc<Mutex<()>> {
        let mut guard = self.locks.lock().await;
        guard
            .entry(session_id.to_string())
            .or_insert_with(|| std::sync::Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn get_state(&self, session_id: &str) -> BrowserSessionState {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    pub async fn update_state<F>(&self, session_id: &str, f: F) -> BrowserSessionState
    where
        F: FnOnce(&mut BrowserSessionState),
    {
        let mut guard = self.sessions.lock().await;
        let entry = guard.entry(session_id.to_string()).or_default();
        f(entry);
        entry.clone()
    }

    pub async fn remove_state(&self, session_id: &str) {
        self.sessions.lock().await.remove(session_id);
        self.locks.lock().await.remove(session_id);
        if let Some(proxy) = self.proxies.lock().await.remove(session_id) {
            proxy.shutdown();
        }
    }

    /// Ensure a loopback reverse proxy exists for `session_id` and point it at `target_url`.
    pub async fn ensure_proxy(
        &self,
        session_id: &str,
        target_url: Url,
    ) -> Result<proxy::ProxyInfo, String> {
        let mut guard = self.proxies.lock().await;
        if let Some(existing) = guard.get(session_id) {
            existing.set_target(target_url.clone()).await;
            return Ok(existing.info_for(&target_url));
        }
        let session = proxy::spawn_proxy_session(target_url.clone()).await?;
        let info = session.info_for(&target_url);
        guard.insert(session_id.to_string(), session);
        Ok(info)
    }

    pub async fn session_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.sessions.lock().await.keys().cloned().collect();
        for pid in self.proxies.lock().await.keys() {
            if !ids.contains(pid) {
                ids.push(pid.clone());
            }
        }
        ids
    }
}

/// Close one session's controlled browser daemon and loopback preview proxy, and drop its state.
pub async fn close_session(manager: &BrowserManager, session_id: &str) {
    manager.remove_state(session_id).await;
    if let Some(bin) = resolve_agent_browser_bin() {
        let b_session = browser_session_name(session_id);
        let _ = run_agent_browser(&bin, &b_session, &["close"], None).await;
    }
}

/// Close every tracked controlled browser session (used on graceful server shutdown).
pub async fn close_all(manager: &BrowserManager) {
    for session_id in manager.session_ids().await {
        close_session(manager, &session_id).await;
    }
}

fn allow_public_by_env() -> bool {
    std::env::var(ALLOW_PUBLIC_ENV).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

/// Derive a safe `agent-browser --session` name (letters, digits, `-`, `_` only).
pub fn browser_session_name(luna_session_id: &str) -> String {
    let clean: String = luna_session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    if clean.is_empty() {
        "luna-default".to_string()
    } else {
        format!("luna-{clean}")
    }
}

/// Resolve the `agent-browser` binary path from env, `PATH`, and (on Windows)
/// the native binary bundled inside `%APPDATA%\npm\node_modules\agent-browser`.
pub fn resolve_agent_browser_bin() -> Option<String> {
    if let Ok(explicit) = std::env::var(AGENT_BROWSER_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }

    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();

    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let npm = PathBuf::from(appdata).join("npm");
            let native = npm
                .join("node_modules")
                .join("agent-browser")
                .join("bin")
                .join("agent-browser-win32-x64.exe");
            if native.is_file() {
                return Some(native.to_string_lossy().into_owned());
            }
            let cmd = npm.join("agent-browser.cmd");
            if cmd.is_file() {
                return Some(cmd.to_string_lossy().into_owned());
            }
        }
        resolve_from_dirs(&path_dirs, &["agent-browser.exe", "agent-browser.cmd"])
    }
    #[cfg(not(windows))]
    {
        resolve_from_dirs(&path_dirs, &["agent-browser"])
    }
}

fn resolve_from_dirs(dirs: &[PathBuf], names: &[&str]) -> Option<String> {
    for dir in dirs {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// True when `host` refers to loopback, RFC 1918 private LAN, or `.local` mDNS.
pub fn is_local_or_private_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if trimmed == "localhost" || trimmed.ends_with(".localhost") || trimmed.ends_with(".local") {
        return true;
    }
    match trimmed.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            if ip.is_link_local() || ip.is_unspecified() {
                return false;
            }
            ip.is_loopback() || ip.is_private()
        }
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        Err(_) => false,
    }
}

/// Validate a URL requested for the built-in browser.
///
/// Only `http://` and `https://` are allowed (no `file://`, `javascript:`, `data:`,
/// or cloud link-local metadata addresses). By default only loopback and private LAN
/// origins are permitted unless `allow_public` is explicitly enabled.
pub fn validate_browser_url(raw: &str, allow_public: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL must not be empty.".to_string());
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let parsed = Url::parse(&normalized).map_err(|e| format!("Invalid URL '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "Unsupported scheme '{}': only http:// and https:// are allowed.",
            parsed.scheme()
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(format!("URL '{trimmed}' is missing a host."));
    };
    // Always reject link-local metadata addresses (169.254.0.0/16).
    if matches!(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>(),
        Ok(IpAddr::V4(ip)) if ip.is_link_local()
    ) {
        return Err("Link-local metadata addresses are blocked.".to_string());
    }
    if !allow_public && !is_local_or_private_host(host) {
        return Err(format!(
            "Origin '{host}' is blocked by default. Enable 'Allow public sites' to open non-local URLs."
        ));
    }
    Ok(parsed.to_string())
}

/// Run an `agent-browser` command for the given session, optionally piping `stdin_data`.
pub async fn run_agent_browser(
    bin: &str,
    session_name: &str,
    args: &[&str],
    stdin_data: Option<&str>,
) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("--session")
        .arg(session_name)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch agent-browser ({bin}): {e}"))?;

    if let (Some(payload), Some(mut stdin)) = (stdin_data, child.stdin.take()) {
        stdin
            .write_all(payload.as_bytes())
            .await
            .map_err(|e| format!("failed to write script to agent-browser stdin: {e}"))?;
        stdin
            .shutdown()
            .await
            .map_err(|e| format!("failed to close agent-browser stdin: {e}"))?;
    }

    let output = tokio::time::timeout(BROWSER_CMD_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| {
            format!(
                "agent-browser {:?} timed out after {}s",
                args,
                BROWSER_CMD_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("agent-browser I/O error: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("agent-browser {:?} failed: {detail}", args));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Query the running session's Chrome DevTools Protocol WebSocket URL.
pub async fn get_cdp_url(bin: &str, session_name: &str) -> Result<String, String> {
    let raw = run_agent_browser(bin, session_name, &["get", "cdp-url", "--json"], None).await?;
    let parsed: serde_json::Value = serde_json::from_str(raw.trim())
        .map_err(|e| format!("failed to parse cdp-url JSON: {e}"))?;
    if let Some(err) = parsed
        .get("error")
        .and_then(|v| v.as_str())
        .filter(|e| !e.is_empty())
    {
        return Err(err.to_string());
    }
    parsed
        .pointer("/data/cdpUrl")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "agent-browser did not return a cdpUrl".to_string())
}

/// Evaluate JavaScript via `--stdin --json` and return the decoded `data.result` value.
pub async fn eval_json(
    bin: &str,
    session_name: &str,
    js: &str,
) -> Result<serde_json::Value, String> {
    let raw =
        run_agent_browser(bin, session_name, &["eval", "--stdin", "--json"], Some(js)).await?;
    let parsed: serde_json::Value = serde_json::from_str(raw.trim())
        .map_err(|e| format!("failed to parse agent-browser eval JSON: {e}"))?;
    if let Some(err) = parsed
        .get("error")
        .and_then(|v| v.as_str())
        .filter(|e| !e.is_empty())
    {
        return Err(err.to_string());
    }
    if parsed.get("success").and_then(|v| v.as_bool()) == Some(false) {
        return Err(format!("agent-browser eval failed: {parsed}"));
    }
    Ok(parsed
        .pointer("/data/result")
        .cloned()
        .unwrap_or(serde_json::Value::Null))
}

/// Capture a PNG screenshot of the active tab into a temporary file, read its bytes, and clean up.
pub async fn screenshot_png_bytes(bin: &str, session_name: &str) -> Result<Vec<u8>, String> {
    let tmp = std::env::temp_dir().join(format!(
        "luna-browser-{}-{}.png",
        session_name,
        uuid::Uuid::new_v4()
    ));
    let tmp_str = tmp.to_string_lossy().into_owned();
    let res = run_agent_browser(bin, session_name, &["screenshot", &tmp_str], None).await;
    let bytes = std::fs::read(&tmp).map_err(|e| format!("failed to read screenshot file: {e}"));
    let _ = std::fs::remove_file(&tmp);
    res?;
    bytes
}

/// Encode raw PNG bytes as a `data:image/png;base64,...` URL.
pub fn png_data_url(bytes: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("data:image/png;base64,{encoded}")
}

/// Crop a PNG image to `(x, y, width, height)` in CSS viewport coordinates,
/// adding optional halo padding so Luna sees surrounding context.
pub fn crop_png(
    png_bytes: &[u8],
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    pad: bool,
) -> Result<Vec<u8>, String> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .map_err(|e| format!("failed to decode screenshot PNG: {e}"))?;
    let (img_w, img_h) = (img.width(), img.height());
    if img_w == 0 || img_h == 0 {
        return Err("captured screenshot is empty".to_string());
    }
    let extra = if pad { ELEMENT_CROP_PAD_PX } else { 0 };
    let cx = (x.max(0.0) as u32).saturating_sub(extra).min(img_w - 1);
    let cy = (y.max(0.0) as u32).saturating_sub(extra).min(img_h - 1);
    let right = ((x.max(0.0) + width.max(1.0)).ceil() as u32)
        .saturating_add(extra)
        .min(img_w);
    let bottom = ((y.max(0.0) + height.max(1.0)).ceil() as u32)
        .saturating_add(extra)
        .min(img_h);
    let cw = right.saturating_sub(cx).max(1);
    let ch = bottom.saturating_sub(cy).max(1);
    let cropped = img.crop_imm(cx, cy, cw, ch);
    let mut out = Cursor::new(Vec::new());
    cropped
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| format!("failed to encode cropped PNG: {e}"))?;
    Ok(out.into_inner())
}

/// Format concise element capture context for attaching to a chat message.
///
/// Drops zero/default CSS noise and redundant longhand duplicates so Luna gets
/// exact targeting context (and compact icon markup) without bloating the prompt.
pub fn format_capture_context(
    mode: &str,
    url: &str,
    title: &str,
    rect: &serde_json::Value,
    element: Option<&serde_json::Value>,
    note: Option<&str>,
) -> String {
    const MAX_STYLES: usize = 8;
    const MAX_TEXT_CHARS: usize = 120;
    const MAX_HTML_CHARS: usize = 320;

    let mut lines = Vec::new();
    if let Some(n) = note.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(n.to_string());
    }
    let rw = rect.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let rh = rect.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let sel = element
        .and_then(|el| el.get("selector").and_then(|v| v.as_str()))
        .unwrap_or("");
    let page_label = if !url.is_empty() { url } else { title };
    if !sel.is_empty() {
        lines.push(format!("[{mode}] `{sel}` ({rw:.0}×{rh:.0}) — {page_label}"));
    } else {
        lines.push(format!("[{mode}] ({rw:.0}×{rh:.0}) — {page_label}"));
    }

    if let Some(el) = element {
        let mut meta = Vec::new();
        if let Some(classes) = el
            .get("classes")
            .and_then(|v| v.as_array())
            .filter(|a| !a.is_empty())
        {
            let list: Vec<&str> = classes.iter().filter_map(|v| v.as_str()).take(8).collect();
            if !list.is_empty() {
                meta.push(format!("Classes: {}", list.join(" ")));
            }
        }
        if let Some(role) = el
            .get("role")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            meta.push(format!("Role: {role}"));
        }
        if let Some(aria) = el
            .get("aria_label")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            meta.push(format!("Aria-label: \"{aria}\""));
        }
        if let Some(src) = el
            .get("src")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            meta.push(format!("Src: {src}"));
        }
        if let Some(href) = el
            .get("href")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            meta.push(format!("Href: {href}"));
        }
        if !meta.is_empty() {
            lines.push(meta.join(" · "));
        }

        let compact_html = el
            .get("outer_html")
            .and_then(|v| v.as_str())
            .map(|h| h.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|h| !h.is_empty());
        let is_icon = el
            .get("tag")
            .and_then(|v| v.as_str())
            .is_some_and(|t| matches!(t, "svg" | "img" | "icon"))
            || compact_html
                .as_deref()
                .is_some_and(|h| h.contains("<svg") || h.contains("<img"));

        if let Some(text) = el
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let short = if text.chars().count() > MAX_TEXT_CHARS {
                let prefix: String = text.chars().take(MAX_TEXT_CHARS).collect();
                format!("{prefix}…")
            } else {
                text.to_string()
            };
            lines.push(format!("Text: \"{short}\""));
        }

        if let Some(styles) = el
            .get("styles")
            .and_then(|v| v.as_object())
            .filter(|m| !m.is_empty())
        {
            let has_shorthand = |k: &str| styles.contains_key(k);
            let mut pairs: Vec<String> = styles
                .iter()
                .filter(|(k, v)| {
                    let val = v.as_str().unwrap_or("").trim();
                    if val.is_empty()
                        || matches!(
                            val,
                            "0px"
                                | "0"
                                | "none"
                                | "normal"
                                | "auto"
                                | "static"
                                | "visible"
                                | "rgba(0, 0, 0, 0)"
                        )
                    {
                        return false;
                    }
                    if k.as_str() == "opacity" && val == "1" {
                        return false;
                    }
                    // Skip redundant longhand properties when shorthand is present.
                    if matches!(
                        k.as_str(),
                        "marginTop" | "marginRight" | "marginBottom" | "marginLeft"
                    ) && has_shorthand("margin")
                    {
                        return false;
                    }
                    if matches!(
                        k.as_str(),
                        "paddingTop" | "paddingRight" | "paddingBottom" | "paddingLeft"
                    ) && has_shorthand("padding")
                    {
                        return false;
                    }
                    if matches!(k.as_str(), "rowGap" | "columnGap") && has_shorthand("gap") {
                        return false;
                    }
                    true
                })
                .take(MAX_STYLES)
                .map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or("")))
                .collect();
            pairs.sort();
            if !pairs.is_empty() {
                lines.push(format!("Styles: {}", pairs.join("; ")));
            }
        }

        if let Some(html) = compact_html.filter(|h| is_icon || h.chars().count() <= MAX_HTML_CHARS)
        {
            let trimmed = if html.chars().count() > MAX_HTML_CHARS {
                let prefix: String = html.chars().take(MAX_HTML_CHARS).collect();
                format!("{prefix}…")
            } else {
                html
            };
            lines.push(format!("```html\n{trimmed}\n```"));
        }
    }
    lines.join("\n")
}

/// Format pending visual-editor changes into a concise, actionable prompt block for Luna.
pub fn format_visual_changes_context(
    url: &str,
    title: &str,
    changes: &[serde_json::Value],
    note: Option<&str>,
) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "[Visual Editor Changes — {} edit{}]",
        changes.len(),
        if changes.len() == 1 { "" } else { "s" }
    ));
    lines.push(format!("Page: {title} ({url})"));
    lines.push("Requested edits to implement in the source code:".to_string());
    for (idx, change) in changes.iter().enumerate() {
        let summary = change
            .get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or("Edit");
        let sel = change
            .get("selector")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if sel.is_empty() {
            lines.push(format!("{}. {summary}", idx + 1));
        } else {
            lines.push(format!("{}. {summary} — `{sel}`", idx + 1));
        }
    }
    if let Some(n) = note.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("Note: {n}"));
    }
    lines.push(
        "Apply these visual edits cleanly to the real source files, reload the browser tab, and verify."
            .to_string(),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests;
