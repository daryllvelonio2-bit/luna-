//! Zero-subprocess live browser streaming via Chromium DevTools Protocol (CDP).
//!
//! Used as the fallback preview engine (e.g. public HTTPS sites or manual CDP mode).
//! Splits CDP frame reading from client input forwarding and passes frames through a
//! latest-frame-only `watch` channel so lagging clients drop stale frames instead of
//! accumulating input latency.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as TungMsg;

use super::{
    browser_session_name, get_cdp_url, resolve_agent_browser_bin, DEFAULT_VIEWPORT_HEIGHT,
    DEFAULT_VIEWPORT_WIDTH, MAX_VIEWPORT_HEIGHT, MAX_VIEWPORT_WIDTH, MIN_VIEWPORT_DIM,
};
use crate::state::WebState;

/// Default JPEG quality for CDP screencast frames (balances crispness vs decode speed).
const DEFAULT_STREAM_QUALITY: u8 = 68;
/// Bounds for client-requested JPEG quality.
const MIN_STREAM_QUALITY: u8 = 30;
const MAX_STREAM_QUALITY: u8 = 92;
/// Bounded queue depth for outbound CDP commands from input/ack tasks.
const CDP_CMD_QUEUE_CAPACITY: usize = 64;
/// Distinct CDP request-id ranges for acks, user input, and shutdown cleanup.
const ACK_ID_BASE: u64 = 10_000;
const INPUT_ID_BASE: u64 = 100_000;
const STOP_CMD_ID: u64 = 999_999;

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
struct CdpEventEnvelope {
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<CdpEventParams>,
}

#[derive(Deserialize)]
struct CdpEventParams {
    #[serde(rename = "sessionId", default)]
    session_id: i64,
    #[serde(default)]
    data: Option<String>,
    #[serde(default)]
    frame: Option<CdpFrameMeta>,
}

#[derive(Deserialize)]
struct CdpFrameMeta {
    #[serde(rename = "parentId", default)]
    parent_id: Option<String>,
    #[serde(default)]
    url: String,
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
    #[serde(rename = "clickCount", default)]
    click_count: Option<u32>,
    #[serde(default)]
    modifiers: u32,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    quality: Option<u8>,
    /// Device-simulation fields (DeviceSwitcher): when the client picks a
    /// named phone/tablet, the page must also see that device's scale
    /// factor, mobile/touch flags and user agent — not just its CSS size.
    #[serde(default)]
    device_scale_factor: Option<f64>,
    #[serde(default)]
    mobile: Option<bool>,
    #[serde(default)]
    has_touch: Option<bool>,
    #[serde(default)]
    user_agent: Option<String>,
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

fn start_screencast_params(width: u32, height: u32, quality: u8) -> serde_json::Value {
    json!({
        "format": "jpeg",
        "quality": quality.clamp(MIN_STREAM_QUALITY, MAX_STREAM_QUALITY),
        "maxWidth": width.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_WIDTH),
        "maxHeight": height.clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_HEIGHT),
        "everyNthFrame": 1,
    })
}

fn cdp_cmd(id: u64, method: &str, params: serde_json::Value) -> TungMsg {
    let msg = json!({ "id": id, "method": method, "params": params });
    TungMsg::Text(msg.to_string().into())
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

    let (cdp_cmd_tx, mut cdp_cmd_rx) = mpsc::channel::<TungMsg>(CDP_CMD_QUEUE_CAPACITY);
    let (frame_tx, mut frame_rx) = watch::channel::<Option<Bytes>>(None);
    let (meta_tx, mut meta_rx) = mpsc::channel::<String>(16);

    // Seed initial CDP commands.
    let _ = cdp_cmd_tx.send(cdp_cmd(1, "Page.enable", json!({}))).await;
    let _ = cdp_cmd_tx
        .send(cdp_cmd(
            2,
            "Page.startScreencast",
            start_screencast_params(vw, vh, DEFAULT_STREAM_QUALITY),
        ))
        .await;

    // Dedicated CDP writer task: never waits on JPEG decode or client WS backpressure.
    let cdp_writer = tokio::spawn(async move {
        while let Some(msg) = cdp_cmd_rx.recv().await {
            if cdp_tx.send(msg).await.is_err() {
                break;
            }
        }
        let _ = cdp_tx
            .send(cdp_cmd(STOP_CMD_ID, "Page.stopScreencast", json!({})))
            .await;
        let _ = cdp_tx.close().await;
    });

    // Dedicated CDP reader task: typed deserialization + immediate ack + latest-frame drop queue.
    let reader_cmd_tx = cdp_cmd_tx.clone();
    let reader_state = state.clone();
    let reader_sid = session_id.clone();
    let cdp_reader = tokio::spawn(async move {
        let mut ack_seq: u64 = ACK_ID_BASE;
        while let Some(Ok(frame)) = cdp_rx.next().await {
            let TungMsg::Text(text) = frame else {
                continue;
            };
            let Ok(env) = serde_json::from_str::<CdpEventEnvelope>(text.as_str()) else {
                continue;
            };
            let Some(params) = env.params else {
                continue;
            };
            match env.method.as_deref() {
                Some("Page.screencastFrame") => {
                    ack_seq = ack_seq.wrapping_add(1);
                    let _ = reader_cmd_tx.try_send(cdp_cmd(
                        ack_seq,
                        "Page.screencastFrameAck",
                        json!({ "sessionId": params.session_id }),
                    ));
                    if let Some(b64) = params.data {
                        if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(b64) {
                            let _ = frame_tx.send(Some(Bytes::from(jpeg)));
                        }
                    }
                }
                Some("Page.frameNavigated") => {
                    if let Some(meta) = params.frame {
                        if meta.parent_id.is_none() && !meta.url.is_empty() {
                            let nav_url = meta.url;
                            reader_state
                                .browser
                                .update_state(&reader_sid, |s| {
                                    s.url = nav_url.clone();
                                    s.open = true;
                                })
                                .await;
                            let _ = meta_tx
                                .try_send(json!({ "type": "meta", "url": nav_url }).to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    });

    // Dedicated client writer task: always delivers the freshest available JPEG frame.
    let client_writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = frame_rx.changed() => {
                    if changed.is_err() { break; }
                    let maybe_buf = frame_rx.borrow_and_update().clone();
                    if let Some(buf) = maybe_buf {
                        if client_tx.send(WsMessage::Binary(buf)).await.is_err() {
                            break;
                        }
                    }
                }
                maybe_meta = meta_rx.recv() => {
                    let Some(meta) = maybe_meta else { break; };
                    if client_tx.send(WsMessage::Text(meta.into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Input forwarder runs independently on its own task loop so frames never delay clicks/scroll.
    let mut next_id: u64 = INPUT_ID_BASE;
    let mut send_input = |method: &str, params: serde_json::Value| {
        next_id = next_id.wrapping_add(1);
        let _ = cdp_cmd_tx.try_send(cdp_cmd(next_id, method, params));
    };

    while let Some(Ok(frame)) = client_rx.next().await {
        match frame {
            WsMessage::Close(_) => break,
            WsMessage::Text(text) => {
                let Ok(cmd) = serde_json::from_str::<ClientMsg>(text.as_str()) else {
                    continue;
                };
                match cmd.kind.as_str() {
                    "move" => {
                        send_input(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseMoved",
                                "x": cmd.x,
                                "y": cmd.y,
                                "modifiers": cmd.modifiers,
                            }),
                        );
                    }
                    "mousedown" => {
                        send_input(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mousePressed",
                                "x": cmd.x,
                                "y": cmd.y,
                                "button": cdp_button(cmd.button.as_deref()),
                                "clickCount": cmd.click_count.unwrap_or(1),
                                "modifiers": cmd.modifiers,
                            }),
                        );
                    }
                    "mouseup" => {
                        send_input(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseReleased",
                                "x": cmd.x,
                                "y": cmd.y,
                                "button": cdp_button(cmd.button.as_deref()),
                                "clickCount": cmd.click_count.unwrap_or(1),
                                "modifiers": cmd.modifiers,
                            }),
                        );
                    }
                    "click" => {
                        let btn = cdp_button(cmd.button.as_deref());
                        let count = cmd.click_count.unwrap_or(1);
                        send_input(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mousePressed",
                                "x": cmd.x,
                                "y": cmd.y,
                                "button": btn,
                                "clickCount": count,
                                "modifiers": cmd.modifiers,
                            }),
                        );
                        send_input(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseReleased",
                                "x": cmd.x,
                                "y": cmd.y,
                                "button": btn,
                                "clickCount": count,
                                "modifiers": cmd.modifiers,
                            }),
                        );
                    }
                    "wheel" => {
                        send_input(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseWheel",
                                "x": cmd.x,
                                "y": cmd.y,
                                "deltaX": cmd.dx,
                                "deltaY": cmd.dy,
                                "modifiers": cmd.modifiers,
                            }),
                        );
                    }
                    "type" => {
                        if let Some(t) = cmd.text.filter(|s| !s.is_empty()) {
                            send_input("Input.insertText", json!({ "text": t }));
                        }
                    }
                    "press" => {
                        if let Some(k) = cmd.key {
                            let (code, code_name, text_val) = key_meta(&k);
                            let mut down = json!({
                                "type": if text_val.is_some() { "keyDown" } else { "rawKeyDown" },
                                "key": k,
                                "modifiers": cmd.modifiers,
                            });
                            let mut up = json!({
                                "type": "keyUp",
                                "key": k,
                                "modifiers": cmd.modifiers,
                            });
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
                            send_input("Input.dispatchKeyEvent", down);
                            send_input("Input.dispatchKeyEvent", up);
                        }
                    }
                    "resize" => {
                        let rw = cmd
                            .width
                            .unwrap_or(vw)
                            .clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_WIDTH);
                        let rh = cmd
                            .height
                            .unwrap_or(vh)
                            .clamp(MIN_VIEWPORT_DIM, MAX_VIEWPORT_HEIGHT);
                        let quality = cmd.quality.unwrap_or(DEFAULT_STREAM_QUALITY);
                        // Device simulation: scale factor/mobile/touch/UA ride
                        // the resize so CDP reports the chosen device, not a
                        // shrunken desktop. Defaults preserve the old desktop
                        // behavior (`mobile` inferred from narrow widths).
                        let dsf = cmd
                            .device_scale_factor
                            .filter(|v| *v > 0.0)
                            .unwrap_or(1.0)
                            .clamp(0.5, 4.0);
                        let mobile = cmd.mobile.unwrap_or(rw <= 480);
                        let has_touch = cmd.has_touch.unwrap_or(mobile);
                        if let Some(ua) = cmd.user_agent.as_deref().filter(|s| !s.trim().is_empty())
                        {
                            send_input(
                                "Emulation.setUserAgentOverride",
                                json!({ "userAgent": ua }),
                            );
                        }
                        send_input(
                            "Emulation.setDeviceMetricsOverride",
                            json!({
                                "width": rw,
                                "height": rh,
                                "deviceScaleFactor": dsf,
                                "mobile": mobile,
                            }),
                        );
                        send_input(
                            "Emulation.setTouchEmulationEnabled",
                            json!({ "enabled": has_touch, "maxTouchPoints": if has_touch { 5 } else { 0 } }),
                        );
                        send_input("Page.stopScreencast", json!({}));
                        send_input(
                            "Page.startScreencast",
                            start_screencast_params(rw, rh, quality),
                        );
                        state
                            .browser
                            .update_state(&session_id, |s| {
                                s.viewport_width = rw;
                                s.viewport_height = rh;
                            })
                            .await;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    drop(cdp_cmd_tx);
    cdp_reader.abort();
    client_writer.abort();
    let _ = cdp_writer.await;
}
