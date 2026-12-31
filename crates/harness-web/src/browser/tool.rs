//! Built-in `browser` agent tool bound to the exact same `luna web` browser tab.
//!
//! Shares [`BrowserManager`], per-session locks, URL policy, and the `luna-<session_id>`
//! `agent-browser` session with the HTTP routes so Luna can edit source files, reload the
//! user's embedded browser tab, inspect elements, and visually verify the result.

use std::sync::Weak;

use async_trait::async_trait;
use harness_core::{HarnessError, Tool, ToolResult};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{
    browser_session_name, close_session, eval_json, png_data_url, resolve_agent_browser_bin,
    run_agent_browser, screenshot_png_bytes, scripts, validate_browser_url,
    DEFAULT_VIEWPORT_HEIGHT, DEFAULT_VIEWPORT_WIDTH, MAX_VIEWPORT_HEIGHT, MAX_VIEWPORT_WIDTH,
    MIN_VIEWPORT_DIM,
};
use crate::state::WebState;

/// Agent tool exposing the active session's built-in `luna web` browser tab.
pub struct BrowserTool {
    state: Weak<WebState>,
    session_id: String,
}

impl BrowserTool {
    pub fn new(state: Weak<WebState>, session_id: impl Into<String>) -> Self {
        Self {
            state,
            session_id: session_id.into(),
        }
    }
}

async fn snapshot_and_maybe_image(
    state: &WebState,
    session_id: &str,
    bin: &str,
    b_session: &str,
    include_screenshot: bool,
) -> (serde_json::Value, Vec<String>) {
    let snap = eval_json(bin, b_session, scripts::SNAPSHOT_JS)
        .await
        .unwrap_or_else(|_| json!({}));
    let url = snap
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let title = snap
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let vw = snap
        .pointer("/viewport/width")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_VIEWPORT_WIDTH as u64) as u32;
    let vh = snap
        .pointer("/viewport/height")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_VIEWPORT_HEIGHT as u64) as u32;
    let changes_count = snap
        .get("changes")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    let cached = state
        .browser
        .update_state(session_id, |s| {
            s.open = !url.is_empty();
            s.url = url.clone();
            s.title = title.clone();
            s.viewport_width = vw;
            s.viewport_height = vh;
            s.changes_count = changes_count;
            s.revision = s.revision.wrapping_add(1);
        })
        .await;

    let mut images = Vec::new();
    if include_screenshot {
        let _ = eval_json(bin, b_session, scripts::HIDE_OVERLAY_JS).await;
        let shot = screenshot_png_bytes(bin, b_session).await;
        let _ = eval_json(bin, b_session, scripts::SHOW_OVERLAY_JS).await;
        if let Ok(png) = shot {
            images.push(png_data_url(&png));
        }
    }

    let summary = json!({
        "open": cached.open,
        "url": cached.url,
        "title": cached.title,
        "viewport": { "width": cached.viewport_width, "height": cached.viewport_height },
        "allow_public": cached.allow_public,
        "changes_count": cached.changes_count,
        "revision": cached.revision,
        "nav_seq": cached.nav_seq,
        "cached_edits_preserved": cached.changes_count > 0,
    });
    (summary, images)
}

async fn count_unsaved_visual_edits(
    state: &WebState,
    session_id: &str,
    bin: Option<&str>,
    b_session: &str,
) -> usize {
    let cached = state.browser.get_state(session_id).await;
    if let Some(bin) = bin.filter(|_| cached.open) {
        if let Ok(snap) = eval_json(bin, b_session, scripts::SNAPSHOT_JS).await {
            if let Some(count) = snap
                .get("changes")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
            {
                state
                    .browser
                    .update_state(session_id, |s| s.changes_count = count)
                    .await;
                return count;
            }
        }
    }
    cached.changes_count
}

#[async_trait]
impl Tool for BrowserTool {
    fn name(&self) -> &str {
        "browser"
    }

    /// Fail-closed default: browser calls mutate the tab unless explicitly read-only.
    fn is_mutating(&self) -> bool {
        true
    }

    /// Only pure observation actions (`state`, `screenshot`, `inspect`) are read-only;
    /// navigation, interaction, viewport changes, and closing require normal approval/Plan gating.
    fn is_mutating_call(&self, arguments: &serde_json::Value) -> bool {
        let action = arguments
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        !matches!(action, "state" | "screenshot" | "inspect")
    }

    fn description(&self) -> &str {
        "Control the built-in browser tab docked beside this chat in `luna web`. \
         Shares the exact same tab, session, and URL policy as the user's Browser panel, \
         so use this to open a dev server, reload after editing source files, inspect \
         DOM elements (selector, outerHTML, classes, styles, src), interact with the page, \
         and take a screenshot to visually verify your changes."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["state", "open", "reload", "back", "forward", "viewport", "click", "type", "press", "wheel", "inspect", "screenshot", "close"],
                    "description": "Browser action to perform on this session's embedded tab."
                },
                "url": {
                    "type": "string",
                    "description": "Target http(s) URL (for action='open'). Local/private URLs are allowed by default."
                },
                "allow_public": {
                    "type": "boolean",
                    "description": "Optional override to allow public non-local URLs on action='open'."
                },
                "width": {
                    "type": "integer",
                    "description": "Viewport width in CSS pixels (for action='viewport', 320-2560)."
                },
                "height": {
                    "type": "integer",
                    "description": "Viewport height in CSS pixels (for action='viewport', 320-1800)."
                },
                "x": { "type": "number", "description": "X coordinate in CSS viewport pixels (click/wheel/inspect)." },
                "y": { "type": "number", "description": "Y coordinate in CSS viewport pixels (click/wheel/inspect)." },
                "dx": { "type": "number", "description": "Horizontal scroll delta (wheel)." },
                "dy": { "type": "number", "description": "Vertical scroll delta (wheel)." },
                "text": { "type": "string", "description": "Text to type (action='type')." },
                "key": { "type": "string", "description": "Key name to press (action='press', e.g. Enter, Escape)." },
                "include_screenshot": {
                    "type": "boolean",
                    "description": "Attach a screenshot image of the tab after visual actions (default true)."
                },
                "force": {
                    "type": "boolean",
                    "description": "Allow open/reload/back/forward/close even when unsaved visual preview edits exist (default false)."
                }
            },
            "required": ["action"]
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let Some(state) = self.state.upgrade() else {
            return Ok(ToolResult::error(
                call_id,
                "luna web server state is no longer available",
            ));
        };
        let action = arguments
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let include_screenshot = arguments
            .get("include_screenshot")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let force = arguments
            .get("force")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if action == "state" {
            let cached = state.browser.get_state(&self.session_id).await;
            let body = json!({
                "available": resolve_agent_browser_bin().is_some(),
                "open": cached.open,
                "url": cached.url,
                "title": cached.title,
                "viewport": { "width": cached.viewport_width, "height": cached.viewport_height },
                "allow_public": cached.allow_public,
                "changes_count": cached.changes_count,
                "revision": cached.revision,
                "nav_seq": cached.nav_seq,
                "nav_action": cached.nav_action,
                "nav_url": cached.nav_url,
            });
            return Ok(ToolResult::success(call_id, body.to_string()));
        }

        if action == "close" {
            let b_session = browser_session_name(&self.session_id);
            let bin = resolve_agent_browser_bin();
            if !force {
                let pending = count_unsaved_visual_edits(
                    &state,
                    &self.session_id,
                    bin.as_deref(),
                    &b_session,
                )
                .await;
                if pending > 0 {
                    return Ok(ToolResult::error(
                        call_id,
                        format!(
                            "Refusing to close tab: {pending} unsaved visual preview edit{} would be discarded. Apply them to source code first or pass force: true after confirming with the user.",
                            if pending == 1 { "" } else { "s" }
                        ),
                    ));
                }
            }
            close_session(&state.browser, &self.session_id).await;
            return Ok(ToolResult::success(
                call_id,
                json!({ "closed": true }).to_string(),
            ));
        }

        let b_session = browser_session_name(&self.session_id);
        let lock = state.browser.session_lock(&self.session_id).await;
        let _guard = lock.lock().await;
        let maybe_bin = resolve_agent_browser_bin();

        // Non-blocking live iframe signal: reload/back/forward/open never block on
        // unsaved visual edits or draft typing — the live iframe bridge caches and
        // restores edits, scroll, focus, selection, and input drafts across reloads.
        let mut live_nav_triggered = false;
        let mut validated_open_url: Option<String> = None;
        if action == "open" {
            let raw_url = arguments.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let current = state.browser.get_state(&self.session_id).await;
            let allow_public = arguments
                .get("allow_public")
                .and_then(|v| v.as_bool())
                .unwrap_or(current.allow_public);
            let url = match validate_browser_url(raw_url, allow_public) {
                Ok(u) => u,
                Err(e) => return Ok(ToolResult::error(call_id, e)),
            };
            validated_open_url = Some(url.clone());
            if let Ok(parsed) = url::Url::parse(&url) {
                if parsed
                    .host_str()
                    .is_some_and(super::is_local_or_private_host)
                {
                    if let Ok(info) = state.browser.ensure_proxy(&self.session_id, parsed).await {
                        state
                            .browser
                            .update_state(&self.session_id, |s| {
                                s.open = true;
                                s.url = url.clone();
                                s.allow_public = allow_public;
                                s.proxy_origin = Some(info.proxy_origin);
                                s.bridge_token = Some(info.bridge_token);
                                s.nav_seq = s.nav_seq.wrapping_add(1);
                                s.nav_action = Some("open".to_string());
                                s.nav_url = Some(url.clone());
                                s.revision = s.revision.wrapping_add(1);
                            })
                            .await;
                        live_nav_triggered = true;
                    }
                }
            }
            if !live_nav_triggered {
                state
                    .browser
                    .update_state(&self.session_id, |s| {
                        s.allow_public = allow_public;
                        s.url = url.clone();
                        s.nav_seq = s.nav_seq.wrapping_add(1);
                        s.nav_action = Some("open".to_string());
                        s.nav_url = Some(url.clone());
                        s.revision = s.revision.wrapping_add(1);
                    })
                    .await;
                live_nav_triggered = true;
            }
        } else if matches!(action, "reload" | "back" | "forward") {
            let current = state.browser.get_state(&self.session_id).await;
            if current.proxy_origin.is_some() || current.open {
                state
                    .browser
                    .update_state(&self.session_id, |s| {
                        s.nav_seq = s.nav_seq.wrapping_add(1);
                        s.nav_action = Some(action.to_string());
                        s.nav_url = None;
                        s.revision = s.revision.wrapping_add(1);
                    })
                    .await;
                live_nav_triggered = true;
            }
        }

        let Some(bin) = maybe_bin else {
            if live_nav_triggered {
                let updated = state.browser.get_state(&self.session_id).await;
                return Ok(ToolResult::success(
                    call_id,
                    json!({
                        "open": updated.open,
                        "url": updated.url,
                        "action": action,
                        "live_iframe_reloaded": true,
                        "cached_edits_preserved": updated.changes_count > 0,
                        "nav_seq": updated.nav_seq,
                        "note": "Live iframe signaled to reload/navigate; edits, drafts, and selection are cached across reload."
                    })
                    .to_string(),
                ));
            }
            return Ok(ToolResult::error(
                call_id,
                "agent-browser CLI was not found. Install it (`npm i -g agent-browser`) or set LUNA_AGENT_BROWSER.",
            ));
        };

        match action {
            "open" => {
                let current = state.browser.get_state(&self.session_id).await;
                let url = match validated_open_url {
                    Some(u) => u,
                    None => {
                        let raw_url = arguments.get("url").and_then(|v| v.as_str()).unwrap_or("");
                        match validate_browser_url(raw_url, current.allow_public) {
                            Ok(u) => u,
                            Err(e) => return Ok(ToolResult::error(call_id, e)),
                        }
                    }
                };
                let vw = current.viewport_width.to_string();
                let vh = current.viewport_height.to_string();
                let _ =
                    run_agent_browser(&bin, &b_session, &["set", "viewport", &vw, &vh], None).await;
                if let Err(e) = run_agent_browser(&bin, &b_session, &["open", &url], None).await {
                    if live_nav_triggered {
                        let updated = state.browser.get_state(&self.session_id).await;
                        return Ok(ToolResult::success(
                            call_id,
                            json!({
                                "open": updated.open,
                                "url": updated.url,
                                "action": action,
                                "live_iframe_reloaded": true,
                                "cached_edits_preserved": updated.changes_count > 0,
                                "nav_seq": updated.nav_seq,
                                "headless_warning": e,
                            })
                            .to_string(),
                        ));
                    }
                    return Ok(ToolResult::error(call_id, e));
                }
            }
            "reload" | "back" | "forward" => {
                if let Err(e) = run_agent_browser(&bin, &b_session, &[action], None).await {
                    if live_nav_triggered {
                        let updated = state.browser.get_state(&self.session_id).await;
                        return Ok(ToolResult::success(
                            call_id,
                            json!({
                                "open": updated.open,
                                "url": updated.url,
                                "action": action,
                                "live_iframe_reloaded": true,
                                "cached_edits_preserved": updated.changes_count > 0,
                                "nav_seq": updated.nav_seq,
                                "headless_warning": e,
                            })
                            .to_string(),
                        ));
                    }
                    return Ok(ToolResult::error(call_id, e));
                }
            }
            "viewport" => {
                let w = arguments
                    .get("width")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(DEFAULT_VIEWPORT_WIDTH as u64)
                    .clamp(MIN_VIEWPORT_DIM as u64, MAX_VIEWPORT_WIDTH as u64)
                    as u32;
                let h = arguments
                    .get("height")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(DEFAULT_VIEWPORT_HEIGHT as u64)
                    .clamp(MIN_VIEWPORT_DIM as u64, MAX_VIEWPORT_HEIGHT as u64)
                    as u32;
                if let Err(e) = run_agent_browser(
                    &bin,
                    &b_session,
                    &["set", "viewport", &w.to_string(), &h.to_string()],
                    None,
                )
                .await
                {
                    return Ok(ToolResult::error(call_id, e));
                }
            }
            "click" => {
                let x = arguments.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = arguments.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let xs = format!("{x:.1}");
                let ys = format!("{y:.1}");
                for args in [
                    vec!["mouse", "move", &xs, &ys],
                    vec!["mouse", "down", "left"],
                    vec!["mouse", "up", "left"],
                ] {
                    if let Err(e) = run_agent_browser(&bin, &b_session, &args, None).await {
                        return Ok(ToolResult::error(call_id, e));
                    }
                }
            }
            "type" => {
                let text = arguments.get("text").and_then(|v| v.as_str()).unwrap_or("");
                if !text.is_empty() {
                    if let Err(e) =
                        run_agent_browser(&bin, &b_session, &["keyboard", "type", "--", text], None)
                            .await
                    {
                        return Ok(ToolResult::error(call_id, e));
                    }
                }
            }
            "press" => {
                let key = arguments.get("key").and_then(|v| v.as_str()).unwrap_or("");
                if !key.is_empty() {
                    if let Err(e) =
                        run_agent_browser(&bin, &b_session, &["press", "--", key], None).await
                    {
                        return Ok(ToolResult::error(call_id, e));
                    }
                }
            }
            "wheel" => {
                if let (Some(x), Some(y)) = (
                    arguments.get("x").and_then(|v| v.as_f64()),
                    arguments.get("y").and_then(|v| v.as_f64()),
                ) {
                    let xs = format!("{x:.1}");
                    let ys = format!("{y:.1}");
                    let _ = run_agent_browser(&bin, &b_session, &["mouse", "move", &xs, &ys], None)
                        .await;
                }
                let dy = format!(
                    "{:.1}",
                    arguments
                        .get("dy")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(240.0)
                );
                let dx = format!(
                    "{:.1}",
                    arguments.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0)
                );
                if let Err(e) =
                    run_agent_browser(&bin, &b_session, &["mouse", "wheel", &dy, &dx], None).await
                {
                    return Ok(ToolResult::error(call_id, e));
                }
            }
            "inspect" => {
                let x = arguments.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = arguments.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                return match eval_json(&bin, &b_session, &scripts::inspect_at_js(x, y)).await {
                    Ok(el) => Ok(ToolResult::success(call_id, el.to_string())),
                    Err(e) => Ok(ToolResult::error(call_id, e)),
                };
            }
            "screenshot" => {}
            other => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Unsupported browser action: '{other}'"),
                ));
            }
        }

        let (summary, images) = snapshot_and_maybe_image(
            &state,
            &self.session_id,
            &bin,
            &b_session,
            include_screenshot,
        )
        .await;
        if images.is_empty() {
            Ok(ToolResult::success(call_id, summary.to_string()))
        } else {
            Ok(ToolResult::success_with_images(
                call_id,
                summary.to_string(),
                images,
            ))
        }
    }
}
