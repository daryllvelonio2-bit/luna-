//! Zero-subprocess live browser streaming via Chromium DevTools Protocol (CDP).
//!
//! Proxies `Page.startScreencast` JPEG frames directly over an authenticated Axum
//! WebSocket as raw binary payloads (~40-80 KB per frame vs ~1.5 MB PNG subprocess
//! screenshots) and forwards mouse, wheel, keyboard, and viewport resize events
//! straight through CDP `Input.*` in under 10 ms.

use std::sync::Arc;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio_tungstenite::tungstenite::Message as TungMsg;

use super::{
    browser_session_name, get_cdp_url, resolve_agent_browser_bin, DEFAULT_VIEWPORT_HEIGHT,
    DEFAULT_VIEWPORT_WIDTH, MAX_VIEWPORT_HEIGHT, MAX_VIEWPORT_WIDTH, MIN_VIEWPORT_DIM,
};
use crate::state::WebState;

#[derive(Deserialize)]
struct CdpTarget {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws_url: String,
}

#[derive(Deserialize)]
struct ClientMsg {
    kind: String,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default)]
    dx: f64,
    #[serde(default)]
    dy: f64,
    #[serde(default)]
    button: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

/// Resolve the active page target's `webSocketDebuggerUrl` from Chromium's `/json/list`.
async fn resolve_page_target(
    http: &reqwest::Client,
    cdp_browser_ws: &str,
    preferred_url: &str,
) -> Result<(String, String, String), String> {
    let parsed = url::Url::parse(cdp_browser_ws)
        .map_err(|e| format!("invalid CDP URL '{cdp_browser_ws}': {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "CDP URL missing host".to_string())?;
    let port = parsed
        .port()
        .ok_or_else(|| "CDP URL missing port".to_string())?;
    let list_url = format!("http://{host}:{port}/json/list");
    let targets: Vec<CdpTarget> = http
        .get(&list_url)
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
        .map_err(|e| format!("failed to query CDP target list: {e}"))?
        .json()
        .await
        .map_err(|e| format!("failed to parse CDP target list: {e}"))?;

    let chosen = targets
        .iter()
        .find(|t| {
            t.kind == "page"
                && !t.ws_url.is_empty()
                && !preferred_url.is_empty()
                && t.url == preferred_url
        })
        .or_else(|| {
            targets
                .iter()
                .find(|t| t.kind == "page" && !t.ws_url.is_empty() && t.url != "about:blank")
        })
        .or_else(|| {
            targets
                .iter()
                .find(|t| t.kind == "page" && !t.ws_url.is_empty())
        })
        .ok_or_else(|| "no active CDP page target found".to_string())?;

    Ok((
        chosen.ws_url.clone(),
        chosen.url.clone(),
        chosen.title.clone(),
    ))
}

fn cdp_button(name: Option<&str>) -> &'static str {
    match name {
        Some("right") => "right",
        Some("middle") => "middle",
        _ => "left",
    }
}

fn key_meta(key: &str) -> (u32, &'static str, Option<&'static str>) {
    match key {
        "Enter" => (13, "Enter", Some("\r")),
        "Backspace" => (8, "Backspace", None),
        "Tab" => (9, "Tab", None),
        "Escape" => (27, "Escape", None),
        "ArrowLeft" => (37, "ArrowLeft", None),
        "ArrowUp" => (38, "ArrowUp", None),
        "ArrowRight" => (39, "ArrowRight", None),
        "ArrowDown" => (40, "ArrowDown", None),
        "Delete" => (46, "Delete", None),
        "Home" => (36, "Home", None),
        "End" => (35, "End", None),
        "PageUp" => (33, "PageUp", None),
        "PageDown" => (34, "PageDown", None),
        " " | "Space" => (32, "Space", Some(" ")),
        _ => (0, "", None),
    }
}

fn start_screencast_cmd(id: u64, width: u32, height: u32) -> TungMsg {
    let payload = json!({
        "id": id,
        "method": "Page.startScreencast",
        "params": {
            "format": "jpeg",
            "quality": 74,
            "maxWidth": width.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_WIDTH),
            "maxHeight": height.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_HEIGHT),
            "everyNthFrame": 1,
        }
    });
    TungMsg::Text(payload.to_string().into())
}

async fn send_cdp(
    tx: &mut futures_util::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        TungMsg,
    >,
    next_id: &mut u64,
    method: &str,
    params: serde_json::Value,
) -> Result<(), String> {
    let id = *next_id;
    *next_id = next_id.wrapping_add(1);
    let msg = json!({ "id": id, "method": method, "params": params });
    tx.send(TungMsg::Text(msg.to_string().into()))
        .await
        .map_err(|e| format!("CDP send failed: {e}"))
}

/// WebSocket upgrade handler: `GET /api/sessions/{session_id}/browser/stream`.
pub async fn browser_stream_ws(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| handle_stream(state, session_id, socket))
}

async fn handle_stream(state: Arc<WebState>, session_id: String, client_ws: WebSocket) {
    let (mut client_tx, mut client_rx) = client_ws.split();

    let Some(bin) = resolve_agent_browser_bin() else {
        let _ = client_tx
            .send(WsMessage::Text(
                json!({ "type": "error", "message": "agent-browser CLI not found" })
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    };

    let cached = state.browser.get_state(&session_id).await;
    if !cached.open {
        let _ = client_tx
            .send(WsMessage::Text(
                json!({ "type": "status", "connected": false, "reason": "no_page" })
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    }

    let b_session = browser_session_name(&session_id);
    let cdp_ws = match get_cdp_url(&bin, &b_session).await {
        Ok(url) => url,
        Err(err) => {
            let _ = client_tx
                .send(WsMessage::Text(
                    json!({ "type": "error", "message": err })
                        .to_string()
                        .into(),
                ))
                .await;
            return;
        }
    };

    let (page_ws_url, page_url, page_title) =
        match resolve_page_target(&state.http_client, &cdp_ws, &cached.url).await {
            Ok(v) => v,
            Err(err) => {
                let _ = client_tx
                    .send(WsMessage::Text(
                        json!({ "type": "error", "message": err })
                            .to_string()
                            .into(),
                    ))
                    .await;
                return;
            }
        };

    let (cdp_stream, _) = match tokio_tungstenite::connect_async(&page_ws_url).await {
        Ok(pair) => pair,
        Err(err) => {
            let _ = client_tx
                .send(WsMessage::Text(
                    json!({ "type": "error", "message": format!("CDP WebSocket failed: {err}") })
                        .to_string()
                        .into(),
                ))
                .await;
            return;
        }
    };

    let (mut cdp_tx, mut cdp_rx) = cdp_stream.split();
    let mut next_id: u64 = 1;
    let vw = if cached.viewport_width >= MIN_VIEWPORT_DIM {
        cached.viewport_width
    } else {
        DEFAULT_VIEWPORT_WIDTH
    };
    let vh = if cached.viewport_height >= MIN_VIEWPORT_DIM {
        cached.viewport_height
    } else {
        DEFAULT_VIEWPORT_HEIGHT
    };

    let _ = send_cdp(&mut cdp_tx, &mut next_id, "Page.enable", json!({})).await;
    let _ = cdp_tx.send(start_screencast_cmd(next_id, vw, vh)).await;
    next_id = next_id.wrapping_add(1);

    let _ = client_tx
        .send(WsMessage::Text(
            json!({
                "type": "status",
                "connected": true,
                "url": page_url,
                "title": page_title,
                "width": vw,
                "height": vh,
            })
            .to_string()
            .into(),
        ))
        .await;

    loop {
        tokio::select! {
            cdp_frame = cdp_rx.next() => {
                let Some(Ok(frame)) = cdp_frame else { break; };
                let TungMsg::Text(text) = frame else { continue; };
                let Ok(msg) = serde_json::from_str::<serde_json::Value>(text.as_str()) else { continue; };
                match msg.get("method").and_then(|v| v.as_str()) {
                    Some("Page.screencastFrame") => {
                        let Some(params) = msg.get("params") else { continue; };
                        let ack_id = params.get("sessionId").and_then(|v| v.as_i64()).unwrap_or(0);
                        // Acknowledge immediately so Chromium keeps pumping frames at max FPS.
                        let _ = send_cdp(
                            &mut cdp_tx,
                            &mut next_id,
                            "Page.screencastFrameAck",
                            json!({ "sessionId": ack_id }),
                        ).await;
                        if let Some(b64) = params.get("data").and_then(|v| v.as_str()) {
                            if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(b64) {
                                if client_tx.send(WsMessage::Binary(jpeg.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Some("Page.frameNavigated") => {
                        // Only report top-level navigations (no parentId).
                        let is_top = msg.pointer("/params/frame/parentId").is_none();
                        if is_top {
                            let nav_url = msg
                                .pointer("/params/frame/url")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            if !nav_url.is_empty() {
                                state.browser.update_state(&session_id, |s| {
                                    s.url = nav_url.clone();
                                    s.open = true;
                                }).await;
                                let _ = client_tx.send(WsMessage::Text(
                                    json!({ "type": "meta", "url": nav_url }).to_string().into()
                                )).await;
                            }
                        }
                    }
                    _ => {}
                }
            }
            client_frame = client_rx.next() => {
                let Some(Ok(frame)) = client_frame else { break; };
                match frame {
                    WsMessage::Close(_) => break,
                    WsMessage::Text(text) => {
                        let Ok(cmd) = serde_json::from_str::<ClientMsg>(text.as_str()) else { continue; };
                        match cmd.kind.as_str() {
                            "move" => {
                                let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.dispatchMouseEvent", json!({
                                    "type": "mouseMoved",
                                    "x": cmd.x,
                                    "y": cmd.y,
                                })).await;
                            }
                            "mousedown" => {
                                let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.dispatchMouseEvent", json!({
                                    "type": "mousePressed",
                                    "x": cmd.x,
                                    "y": cmd.y,
                                    "button": cdp_button(cmd.button.as_deref()),
                                    "clickCount": 1,
                                })).await;
                            }
                            "mouseup" => {
                                let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.dispatchMouseEvent", json!({
                                    "type": "mouseReleased",
                                    "x": cmd.x,
                                    "y": cmd.y,
                                    "button": cdp_button(cmd.button.as_deref()),
                                    "clickCount": 1,
                                })).await;
                            }
                            "click" => {
                                let btn = cdp_button(cmd.button.as_deref());
                                let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.dispatchMouseEvent", json!({
                                    "type": "mousePressed",
                                    "x": cmd.x,
                                    "y": cmd.y,
                                    "button": btn,
                                    "clickCount": 1,
                                })).await;
                                let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.dispatchMouseEvent", json!({
                                    "type": "mouseReleased",
                                    "x": cmd.x,
                                    "y": cmd.y,
                                    "button": btn,
                                    "clickCount": 1,
                                })).await;
                            }
                            "wheel" => {
                                let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.dispatchMouseEvent", json!({
                                    "type": "mouseWheel",
                                    "x": cmd.x,
                                    "y": cmd.y,
                                    "deltaX": cmd.dx,
                                    "deltaY": cmd.dy,
                                })).await;
                            }
                            "type" => {
                                if let Some(t) = cmd.text.filter(|s| !s.is_empty()) {
                                    let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.insertText", json!({
                                        "text": t,
                                    })).await;
                                }
                            }
                            "press" => {
                                if let Some(k) = cmd.key {
                                    let (code, code_name, text_val) = key_meta(&k);
                                    let mut down = json!({
                                        "type": if text_val.is_some() { "keyDown" } else { "rawKeyDown" },
                                        "key": k,
                                    });
                                    let mut up = json!({ "type": "keyUp", "key": k });
                                    if code != 0 {
                                        down["windowsVirtualKeyCode"] = json!(code);
                                        down["nativeVirtualKeyCode"] = json!(code);
                                        down["code"] = json!(code_name);
                                        up["windowsVirtualKeyCode"] = json!(code);
                                        up["nativeVirtualKeyCode"] = json!(code);
                                        up["code"] = json!(code_name);
                                    }
                                    if let Some(txt) = text_val {
                                        down["text"] = json!(txt);
                                        down["unmodifiedText"] = json!(txt);
                                    }
                                    let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.dispatchKeyEvent", down).await;
                                    let _ = send_cdp(&mut cdp_tx, &mut next_id, "Input.dispatchKeyEvent", up).await;
                                }
                            }
                            "resize" => {
                                let rw = cmd.width.unwrap_or(vw).clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_WIDTH);
                                let rh = cmd.height.unwrap_or(vh).clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_HEIGHT);
                                let _ = send_cdp(&mut cdp_tx, &mut next_id, "Emulation.setDeviceMetricsOverride", json!({
                                    "width": rw,
                                    "height": rh,
                                    "deviceScaleFactor": 1,
                                    "mobile": rw <= 480,
                                })).await;
                                let _ = send_cdp(&mut cdp_tx, &mut next_id, "Page.stopScreencast", json!({})).await;
                                let _ = cdp_tx.send(start_screencast_cmd(next_id, rw, rh)).await;
                                next_id = next_id.wrapping_add(1);
                                state.browser.update_state(&session_id, |s| {
                                    s.viewport_width = rw;
                                    s.viewport_height = rh;
                                }).await;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let _ = send_cdp(&mut cdp_tx, &mut next_id, "Page.stopScreencast", json!({})).await;
    let _ = cdp_tx.close().await;
}
