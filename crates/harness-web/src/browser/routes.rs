//! Axum HTTP routes for the built-in browser tab, capture picker, and visual editor.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use super::{
    browser_session_name, close_session, crop_png, eval_json, format_capture_context,
    format_visual_changes_context, png_data_url, resolve_agent_browser_bin, run_agent_browser,
    screenshot_png_bytes, scripts, validate_browser_url, MAX_VIEWPORT_HEIGHT, MAX_VIEWPORT_WIDTH,
    MIN_VIEWPORT_DIM,
};
use crate::state::WebState;

pub fn browser_router() -> Router<Arc<WebState>> {
    Router::new()
        .route(
            "/api/sessions/{session_id}/browser/state",
            get(browser_state),
        )
        .route(
            "/api/sessions/{session_id}/browser/open",
            post(browser_open),
        )
        .route(
            "/api/sessions/{session_id}/browser/proxy/open",
            post(browser_proxy_open),
        )
        .route(
            "/api/sessions/{session_id}/browser/proxy/meta",
            post(browser_proxy_meta),
        )
        .route("/api/sessions/{session_id}/browser/nav", post(browser_nav))
        .route(
            "/api/sessions/{session_id}/browser/viewport",
            post(browser_viewport),
        )
        .route(
            "/api/sessions/{session_id}/browser/frame",
            get(browser_frame),
        )
        .route(
            "/api/sessions/{session_id}/browser/stream",
            get(super::stream::browser_stream_ws),
        )
        .route(
            "/api/sessions/{session_id}/browser/interact",
            post(browser_interact),
        )
        .route(
            "/api/sessions/{session_id}/browser/capture",
            post(browser_capture),
        )
        .route(
            "/api/sessions/{session_id}/browser/editor/select",
            post(browser_editor_select),
        )
        .route(
            "/api/sessions/{session_id}/browser/editor/edit",
            post(browser_editor_edit),
        )
        .route(
            "/api/sessions/{session_id}/browser/editor/apply",
            post(browser_editor_apply),
        )
        .route(
            "/api/sessions/{session_id}/browser/close",
            post(browser_close),
        )
}

fn require_bin() -> Result<String, (StatusCode, String)> {
    resolve_agent_browser_bin().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "agent-browser CLI was not found. Install it (`npm i -g agent-browser`) or set LUNA_AGENT_BROWSER."
                .to_string(),
        )
    })
}

fn map_err(err: String) -> (StatusCode, String) {
    (StatusCode::BAD_GATEWAY, err)
}

async fn capture_frame_payload(
    state: &Arc<WebState>,
    session_id: &str,
    bin: &str,
    b_session: &str,
    bump_revision: bool,
) -> Result<serde_json::Value, (StatusCode, String)> {
    let snap = eval_json(bin, b_session, scripts::SNAPSHOT_JS)
        .await
        .unwrap_or_else(|_| serde_json::json!({}));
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
        .unwrap_or(super::DEFAULT_VIEWPORT_WIDTH as u64) as u32;
    let vh = snap
        .pointer("/viewport/height")
        .and_then(|v| v.as_u64())
        .unwrap_or(super::DEFAULT_VIEWPORT_HEIGHT as u64) as u32;
    let changes_count = snap
        .get("changes")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    let png = screenshot_png_bytes(bin, b_session)
        .await
        .map_err(map_err)?;
    let image = png_data_url(&png);

    let cached = state
        .browser
        .update_state(session_id, |s| {
            s.open = !url.is_empty();
            s.url = url.clone();
            s.title = title.clone();
            s.viewport_width = vw;
            s.viewport_height = vh;
            s.changes_count = changes_count;
            if bump_revision {
                s.revision = s.revision.wrapping_add(1);
            }
        })
        .await;

    Ok(serde_json::json!({
        "image": image,
        "url": cached.url,
        "title": cached.title,
        "viewport": { "width": cached.viewport_width, "height": cached.viewport_height },
        "allow_public": cached.allow_public,
        "open": cached.open,
        "changes_count": cached.changes_count,
        "revision": cached.revision,
        "element": snap.get("element").cloned().unwrap_or(serde_json::Value::Null),
        "changes": snap.get("changes").cloned().unwrap_or_else(|| serde_json::json!([])),
    }))
}

async fn browser_state(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Json<serde_json::Value> {
    let bin = resolve_agent_browser_bin();
    let cached = state.browser.get_state(&session_id).await;
    let is_local = url::Url::parse(&cached.url)
        .ok()
        .and_then(|u| u.host_str().map(super::is_local_or_private_host))
        .unwrap_or(false);
    Json(serde_json::json!({
        "available": bin.is_some(),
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
        "proxy_origin": cached.proxy_origin,
        "bridge_token": cached.bridge_token,
        "is_local": is_local,
    }))
}

async fn browser_proxy_open(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<OpenReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let current = state.browser.get_state(&session_id).await;
    let allow_public = req.allow_public.unwrap_or(current.allow_public);
    let url =
        validate_browser_url(&req.url, allow_public).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let parsed = url::Url::parse(&url).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let is_local = parsed
        .host_str()
        .is_some_and(super::is_local_or_private_host);
    let info = state
        .browser
        .ensure_proxy(&session_id, parsed)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
    let updated = state
        .browser
        .update_state(&session_id, |s| {
            s.open = true;
            s.url = url.clone();
            s.allow_public = allow_public;
            s.proxy_origin = Some(info.proxy_origin.clone());
            s.bridge_token = Some(info.bridge_token.clone());
            s.revision = s.revision.wrapping_add(1);
        })
        .await;
    Ok(Json(serde_json::json!({
        "available": resolve_agent_browser_bin().is_some(),
        "open": true,
        "url": updated.url,
        "title": updated.title,
        "viewport": { "width": updated.viewport_width, "height": updated.viewport_height },
        "allow_public": updated.allow_public,
        "changes_count": updated.changes_count,
        "revision": updated.revision,
        "proxy_origin": info.proxy_origin,
        "iframe_url": info.iframe_url,
        "bridge_token": info.bridge_token,
        "is_local": is_local,
    })))
}

#[derive(Deserialize)]
struct ProxyMetaReq {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    changes_count: Option<usize>,
    #[serde(default)]
    viewport_width: Option<u32>,
    #[serde(default)]
    viewport_height: Option<u32>,
}

async fn browser_proxy_meta(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<ProxyMetaReq>,
) -> Json<serde_json::Value> {
    let updated = state
        .browser
        .update_state(&session_id, |s| {
            if let Some(u) = req.url.filter(|u| !u.is_empty()) {
                s.url = u;
                s.open = true;
            }
            if let Some(t) = req.title {
                s.title = t;
            }
            if let Some(c) = req.changes_count {
                s.changes_count = c;
            }
            if let Some(w) = req.viewport_width.filter(|w| *w >= MIN_VIEWPORT_DIM) {
                s.viewport_width = w.min(MAX_VIEWPORT_WIDTH);
            }
            if let Some(h) = req.viewport_height.filter(|h| *h >= MIN_VIEWPORT_DIM) {
                s.viewport_height = h.min(MAX_VIEWPORT_HEIGHT);
            }
        })
        .await;
    Json(serde_json::json!({
        "ok": true,
        "url": updated.url,
        "title": updated.title,
        "changes_count": updated.changes_count,
    }))
}

#[derive(Deserialize)]
struct OpenReq {
    url: String,
    #[serde(default)]
    allow_public: Option<bool>,
}

async fn browser_open(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<OpenReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let current = state.browser.get_state(&session_id).await;
    let allow_public = req.allow_public.unwrap_or(current.allow_public);
    let url =
        validate_browser_url(&req.url, allow_public).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);

    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;

    state
        .browser
        .update_state(&session_id, |s| {
            s.allow_public = allow_public;
        })
        .await;

    let vw = current.viewport_width.to_string();
    let vh = current.viewport_height.to_string();
    let _ = run_agent_browser(&bin, &b_session, &["set", "viewport", &vw, &vh], None).await;
    run_agent_browser(&bin, &b_session, &["open", &url], None)
        .await
        .map_err(map_err)?;

    Ok(Json(
        capture_frame_payload(&state, &session_id, &bin, &b_session, true).await?,
    ))
}

#[derive(Deserialize)]
struct NavReq {
    action: String,
}

async fn browser_nav(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<NavReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let cmd = match req.action.as_str() {
        "back" => "back",
        "forward" => "forward",
        "reload" => "reload",
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("Unsupported nav action: {other}"),
            ));
        }
    };
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);
    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;
    run_agent_browser(&bin, &b_session, &[cmd], None)
        .await
        .map_err(map_err)?;
    Ok(Json(
        capture_frame_payload(&state, &session_id, &bin, &b_session, true).await?,
    ))
}

#[derive(Deserialize)]
struct ViewportReq {
    width: u32,
    height: u32,
}

async fn browser_viewport(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<ViewportReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);
    let w = req.width.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_WIDTH);
    let h = req.height.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_HEIGHT);
    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;
    run_agent_browser(
        &bin,
        &b_session,
        &["set", "viewport", &w.to_string(), &h.to_string()],
        None,
    )
    .await
    .map_err(map_err)?;
    Ok(Json(
        capture_frame_payload(&state, &session_id, &bin, &b_session, true).await?,
    ))
}

async fn browser_frame(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);
    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;
    Ok(Json(
        capture_frame_payload(&state, &session_id, &bin, &b_session, false).await?,
    ))
}

#[derive(Deserialize)]
struct InteractReq {
    kind: String,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    dx: Option<f64>,
    #[serde(default)]
    dy: Option<f64>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    key: Option<String>,
}

async fn browser_interact(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<InteractReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !matches!(
        req.kind.as_str(),
        "click" | "dblclick" | "wheel" | "type" | "press"
    ) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Unsupported interaction kind: {}", req.kind),
        ));
    }
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);
    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;

    match req.kind.as_str() {
        "click" => {
            let (x, y) = (req.x.unwrap_or(0.0), req.y.unwrap_or(0.0));
            let xs = format!("{x:.1}");
            let ys = format!("{y:.1}");
            run_agent_browser(&bin, &b_session, &["mouse", "move", &xs, &ys], None)
                .await
                .map_err(map_err)?;
            run_agent_browser(&bin, &b_session, &["mouse", "down", "left"], None)
                .await
                .map_err(map_err)?;
            run_agent_browser(&bin, &b_session, &["mouse", "up", "left"], None)
                .await
                .map_err(map_err)?;
        }
        "dblclick" => {
            let (x, y) = (req.x.unwrap_or(0.0), req.y.unwrap_or(0.0));
            let xs = format!("{x:.1}");
            let ys = format!("{y:.1}");
            run_agent_browser(&bin, &b_session, &["mouse", "move", &xs, &ys], None)
                .await
                .map_err(map_err)?;
            for _ in 0..2 {
                run_agent_browser(&bin, &b_session, &["mouse", "down", "left"], None)
                    .await
                    .map_err(map_err)?;
                run_agent_browser(&bin, &b_session, &["mouse", "up", "left"], None)
                    .await
                    .map_err(map_err)?;
            }
        }
        "wheel" => {
            if let (Some(x), Some(y)) = (req.x, req.y) {
                let xs = format!("{x:.1}");
                let ys = format!("{y:.1}");
                let _ =
                    run_agent_browser(&bin, &b_session, &["mouse", "move", &xs, &ys], None).await;
            }
            let dy = format!("{:.1}", req.dy.unwrap_or(240.0));
            let dx = format!("{:.1}", req.dx.unwrap_or(0.0));
            run_agent_browser(&bin, &b_session, &["mouse", "wheel", &dy, &dx], None)
                .await
                .map_err(map_err)?;
        }
        "type" => {
            let text = req.text.unwrap_or_default();
            if !text.is_empty() {
                run_agent_browser(&bin, &b_session, &["keyboard", "type", "--", &text], None)
                    .await
                    .map_err(map_err)?;
            }
        }
        "press" => {
            let key = req.key.unwrap_or_default();
            if !key.is_empty() {
                run_agent_browser(&bin, &b_session, &["press", "--", &key], None)
                    .await
                    .map_err(map_err)?;
            }
        }
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("Unsupported interaction kind: {other}"),
            ));
        }
    }

    Ok(Json(
        capture_frame_payload(&state, &session_id, &bin, &b_session, true).await?,
    ))
}

#[derive(Deserialize)]
struct CaptureReq {
    mode: String,
    x: f64,
    y: f64,
    #[serde(default)]
    width: Option<f64>,
    #[serde(default)]
    height: Option<f64>,
    #[serde(default)]
    note: Option<String>,
    /// Optional live DOM descriptor supplied directly by the native 60fps iframe bridge.
    #[serde(default)]
    element: Option<serde_json::Value>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    viewport_width: Option<u32>,
    #[serde(default)]
    viewport_height: Option<u32>,
    #[serde(default)]
    scroll_x: Option<f64>,
    #[serde(default)]
    scroll_y: Option<f64>,
}

struct HeadlessShotReq<'a> {
    url: &'a str,
    viewport_w: u32,
    viewport_h: u32,
    scroll_x: f64,
    scroll_y: f64,
    replay_changes: Option<&'a [serde_json::Value]>,
}

async fn best_effort_headless_png(
    state: &Arc<WebState>,
    session_id: &str,
    shot: HeadlessShotReq<'_>,
) -> Option<Vec<u8>> {
    let bin = resolve_agent_browser_bin()?;
    let b_session = browser_session_name(session_id);
    let lock = state.browser.session_lock(session_id).await;
    let _guard = lock.lock().await;
    let vw = shot.viewport_w.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_WIDTH);
    let vh = shot.viewport_h.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_HEIGHT);
    let _ = run_agent_browser(
        &bin,
        &b_session,
        &["set", "viewport", &vw.to_string(), &vh.to_string()],
        None,
    )
    .await;
    if !shot.url.is_empty() {
        let current = eval_json(&bin, &b_session, "location.href")
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if current != shot.url
            && run_agent_browser(&bin, &b_session, &["open", shot.url], None)
                .await
                .is_err()
        {
            return None;
        }
    }
    let scroll_js = format!(
        "window.scrollTo({:.0}, {:.0}); true;",
        shot.scroll_x, shot.scroll_y
    );
    let _ = eval_json(&bin, &b_session, &scroll_js).await;
    if let Some(changes) = shot.replay_changes {
        for ch in changes {
            let kind = ch.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            let selector = ch.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            let after = ch.get("after");
            let payload = match (kind, after) {
                ("move", Some(a)) => serde_json::json!({
                    "action": "move",
                    "selector": selector,
                    "dx": a.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    "dy": a.get("dy").and_then(|v| v.as_f64()).unwrap_or(0.0),
                }),
                ("resize", Some(a)) => serde_json::json!({
                    "action": "resize",
                    "selector": selector,
                    "width": a.get("width").and_then(|v| v.as_str()).and_then(|s| s.trim_end_matches("px").parse::<f64>().ok()),
                    "height": a.get("height").and_then(|v| v.as_str()).and_then(|s| s.trim_end_matches("px").parse::<f64>().ok()),
                }),
                ("text", Some(a)) => serde_json::json!({
                    "action": "text",
                    "selector": selector,
                    "text": a.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                }),
                ("reorder", Some(a)) => {
                    let from = ch
                        .get("before")
                        .and_then(|b| b.get("sibling_index"))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0);
                    let to = a.get("sibling_index").and_then(|v| v.as_i64()).unwrap_or(0);
                    let step = if to < from { -1 } else { 1 };
                    let count = (to - from).abs();
                    for _ in 0..count {
                        let p = serde_json::json!({
                            "action": "reorder",
                            "selector": selector,
                            "delta": step,
                        });
                        if let Ok(json_str) = serde_json::to_string(&p) {
                            let _ = eval_json(&bin, &b_session, &scripts::apply_edit_js(&json_str))
                                .await;
                        }
                    }
                    continue;
                }
                ("visibility", _) => serde_json::json!({
                    "action": "toggle_hide",
                    "selector": selector,
                }),
                ("style", Some(a)) => {
                    if let Some((prop, val)) = a.as_object().and_then(|m| m.iter().next()) {
                        serde_json::json!({
                            "action": "style",
                            "selector": selector,
                            "prop": prop,
                            "value": val.as_str().unwrap_or(""),
                        })
                    } else {
                        continue;
                    }
                }
                _ => continue,
            };
            if let Ok(json_str) = serde_json::to_string(&payload) {
                let _ = eval_json(&bin, &b_session, &scripts::apply_edit_js(&json_str)).await;
            }
        }
    }
    let _ = eval_json(&bin, &b_session, scripts::HIDE_OVERLAY_JS).await;
    let png = screenshot_png_bytes(&bin, &b_session).await.ok();
    let _ = eval_json(&bin, &b_session, scripts::SHOW_OVERLAY_JS).await;
    png
}

async fn browser_capture(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<CaptureReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !matches!(req.mode.as_str(), "element" | "region") {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "Capture mode must be 'element' or 'region', got '{}'",
                req.mode
            ),
        ));
    }

    // Fast path for the native 60fps iframe bridge: caller already has the live DOM descriptor.
    if req.element.is_some() || req.url.is_some() {
        let cached = state.browser.get_state(&session_id).await;
        let url = req.url.unwrap_or(cached.url);
        let title = req.title.unwrap_or(cached.title);
        let rw = req.width.unwrap_or(120.0).max(1.0);
        let rh = req.height.unwrap_or(60.0).max(1.0);
        let rect = req
            .element
            .as_ref()
            .filter(|_| req.mode == "element")
            .and_then(|el| el.get("rect").cloned())
            .unwrap_or_else(
                || serde_json::json!({ "x": req.x, "y": req.y, "width": rw, "height": rh }),
            );
        let context_markdown = format_capture_context(
            &req.mode,
            &url,
            &title,
            &rect,
            req.element.as_ref(),
            req.note.as_deref(),
        );
        let image = if let Some(full_png) = best_effort_headless_png(
            &state,
            &session_id,
            HeadlessShotReq {
                url: &url,
                viewport_w: req.viewport_width.unwrap_or(cached.viewport_width),
                viewport_h: req.viewport_height.unwrap_or(cached.viewport_height),
                scroll_x: req.scroll_x.unwrap_or(0.0),
                scroll_y: req.scroll_y.unwrap_or(0.0),
                replay_changes: None,
            },
        )
        .await
        {
            let rx = rect.get("x").and_then(|v| v.as_f64()).unwrap_or(req.x);
            let ry = rect.get("y").and_then(|v| v.as_f64()).unwrap_or(req.y);
            let cw = rect.get("width").and_then(|v| v.as_f64()).unwrap_or(rw);
            let ch = rect.get("height").and_then(|v| v.as_f64()).unwrap_or(rh);
            crop_png(&full_png, rx, ry, cw, ch, req.mode == "element")
                .ok()
                .map(|b| png_data_url(&b))
        } else {
            None
        };
        return Ok(Json(serde_json::json!({
            "image": image,
            "rect": rect,
            "element": req.element,
            "url": url,
            "title": title,
            "context_markdown": context_markdown,
        })));
    }
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);
    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;

    let cached = state.browser.get_state(&session_id).await;
    let (rect, element) = match req.mode.as_str() {
        "element" => {
            let el = eval_json(&bin, &b_session, &scripts::inspect_at_js(req.x, req.y))
                .await
                .map_err(map_err)?;
            let rect = el.get("rect").cloned().unwrap_or_else(
                || serde_json::json!({ "x": req.x, "y": req.y, "width": 120.0, "height": 60.0 }),
            );
            (rect, Some(el))
        }
        "region" => {
            let rw = req.width.unwrap_or(1.0).max(1.0);
            let rh = req.height.unwrap_or(1.0).max(1.0);
            let cx = req.x + rw / 2.0;
            let cy = req.y + rh / 2.0;
            let el = eval_json(&bin, &b_session, &scripts::inspect_at_js(cx, cy))
                .await
                .ok()
                .filter(|v| !v.is_null());
            (
                serde_json::json!({ "x": req.x, "y": req.y, "width": rw, "height": rh }),
                el,
            )
        }
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("Capture mode must be 'element' or 'region', got '{other}'"),
            ));
        }
    };

    // Hide the editor overlay briefly so the captured PNG is clean.
    let _ = eval_json(&bin, &b_session, scripts::HIDE_OVERLAY_JS).await;
    let full_png = screenshot_png_bytes(&bin, &b_session)
        .await
        .map_err(map_err);
    let _ = eval_json(&bin, &b_session, scripts::SHOW_OVERLAY_JS).await;
    let full_png = full_png?;

    let rx = rect.get("x").and_then(|v| v.as_f64()).unwrap_or(req.x);
    let ry = rect.get("y").and_then(|v| v.as_f64()).unwrap_or(req.y);
    let rw = rect.get("width").and_then(|v| v.as_f64()).unwrap_or(120.0);
    let rh = rect.get("height").and_then(|v| v.as_f64()).unwrap_or(60.0);
    let cropped = crop_png(&full_png, rx, ry, rw, rh, req.mode == "element").map_err(map_err)?;

    let context_markdown = format_capture_context(
        &req.mode,
        &cached.url,
        &cached.title,
        &rect,
        element.as_ref(),
        req.note.as_deref(),
    );

    Ok(Json(serde_json::json!({
        "image": png_data_url(&cropped),
        "rect": rect,
        "element": element,
        "url": cached.url,
        "title": cached.title,
        "context_markdown": context_markdown,
    })))
}

#[derive(Deserialize)]
struct SelectReq {
    x: f64,
    y: f64,
}

async fn browser_editor_select(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<SelectReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);
    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;

    let _ = eval_json(&bin, &b_session, &scripts::select_at_js(req.x, req.y))
        .await
        .map_err(map_err)?;
    Ok(Json(
        capture_frame_payload(&state, &session_id, &bin, &b_session, true).await?,
    ))
}

#[derive(Deserialize, serde::Serialize)]
struct EditReq {
    action: String,
    #[serde(default)]
    selector: Option<String>,
    #[serde(default)]
    dx: Option<f64>,
    #[serde(default)]
    dy: Option<f64>,
    #[serde(default)]
    width: Option<f64>,
    #[serde(default)]
    height: Option<f64>,
    #[serde(default)]
    delta: Option<i32>,
    #[serde(default)]
    prop: Option<String>,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

async fn browser_editor_edit(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<EditReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);
    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;

    let payload = serde_json::to_string(&req).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("Invalid edit payload: {e}"),
        )
    })?;
    let snap = eval_json(&bin, &b_session, &scripts::apply_edit_js(&payload))
        .await
        .map_err(map_err)?;
    if let Some(err) = snap.get("error").and_then(|v| v.as_str()) {
        return Err((StatusCode::BAD_REQUEST, err.to_string()));
    }
    Ok(Json(
        capture_frame_payload(&state, &session_id, &bin, &b_session, true).await?,
    ))
}

#[derive(Deserialize)]
struct ApplyReq {
    #[serde(default)]
    note: Option<String>,
    /// Optional inline snapshot fields from the native 60fps iframe bridge.
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    changes: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    viewport_width: Option<u32>,
    #[serde(default)]
    viewport_height: Option<u32>,
    #[serde(default)]
    scroll_x: Option<f64>,
    #[serde(default)]
    scroll_y: Option<f64>,
}

async fn browser_editor_apply(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    Json(req): Json<ApplyReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if let Some(changes) = req.changes {
        if changes.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "No pending visual edits to apply.".to_string(),
            ));
        }
        let cached = state.browser.get_state(&session_id).await;
        let url = req.url.unwrap_or(cached.url);
        let title = req.title.unwrap_or(cached.title);
        let context_markdown =
            format_visual_changes_context(&url, &title, &changes, req.note.as_deref());
        let image = best_effort_headless_png(
            &state,
            &session_id,
            HeadlessShotReq {
                url: &url,
                viewport_w: req.viewport_width.unwrap_or(cached.viewport_width),
                viewport_h: req.viewport_height.unwrap_or(cached.viewport_height),
                scroll_x: req.scroll_x.unwrap_or(0.0),
                scroll_y: req.scroll_y.unwrap_or(0.0),
                replay_changes: Some(&changes),
            },
        )
        .await
        .map(|b| png_data_url(&b));
        return Ok(Json(serde_json::json!({
            "image": image,
            "url": url,
            "title": title,
            "changes": changes,
            "context_markdown": context_markdown,
        })));
    }
    let bin = require_bin()?;
    let b_session = browser_session_name(&session_id);
    let lock = state.browser.session_lock(&session_id).await;
    let _guard = lock.lock().await;

    let snap = eval_json(&bin, &b_session, scripts::SNAPSHOT_JS)
        .await
        .map_err(map_err)?;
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
    let changes = snap
        .get("changes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if changes.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "No pending visual edits to apply.".to_string(),
        ));
    }

    let _ = eval_json(&bin, &b_session, scripts::HIDE_OVERLAY_JS).await;
    let png = screenshot_png_bytes(&bin, &b_session)
        .await
        .map_err(map_err);
    let _ = eval_json(&bin, &b_session, scripts::SHOW_OVERLAY_JS).await;
    let png = png?;

    let context_markdown =
        format_visual_changes_context(&url, &title, &changes, req.note.as_deref());

    Ok(Json(serde_json::json!({
        "image": png_data_url(&png),
        "url": url,
        "title": title,
        "changes": changes,
        "context_markdown": context_markdown,
    })))
}

async fn browser_close(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Json<serde_json::Value> {
    close_session(&state.browser, &session_id).await;
    Json(serde_json::json!({ "closed": true }))
}
