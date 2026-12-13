//! Built-in mobile connector: the LAN bridge between the Luna mobile app
//! and a running Luna harness web server (`luna web`).
//!
//! This is the same connector that ships standalone in the `luna-mobile`
//! project (same routes, same device store at `~/.luna-mobile/devices.json`),
//! embedded in the `luna` binary as `luna mobile-connector serve` so the
//! `/pair` chat command can start it automatically — no separate binary to
//! install and no manual `LUNA_WEB_TOKEN=... luna-mobile-connector serve`
//! incantation. The standalone binary and this built-in one are wire- and
//! store-compatible; run exactly one of them on the connector port.
//!
//! - The harness stays bound to loopback (or its LAN address); the connector
//!   exchanges the harness token for the harness session cookie and proxies
//!   authenticated device requests upstream. Phones never see the harness
//!   token or cookie.
//! - A phone pairs with a one-time code minted by the operator (loopback or
//!   operator token only) and then uses its own per-device bearer token,
//!   stored SHA-256-hashed on disk here.
//! - One upstream WebSocket to the harness feeds every phone: app events are
//!   forwarded as-is, interrupt-worthy events become per-device notifications
//!   (queued, replayed on reconnect, acked by the phone), and call invites /
//!   call state are signaling frames on the same stream.
//!
//! Pairing mint/redeem do not need the upstream web server at all; only the
//! proxied app routes and the event stream do.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path as AxumPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, Mutex};
use uuid::Uuid;

/// How long a pairing code stays redeemable.
const PAIRING_CODE_TTL: Duration = Duration::from_secs(300);
/// Random bytes behind a pairing code (rendered as hex in the QR payload).
const PAIRING_CODE_BYTES: usize = 16;
/// Random bytes behind a device token (rendered as hex to the phone once).
const DEVICE_TOKEN_BYTES: usize = 32;
/// At most this many unacknowledged notifications are kept per device.
const MAX_PENDING_NOTIFICATIONS_PER_DEVICE: usize = 100;
/// `last_seen_at` is persisted at most this often, not on every request.
const LAST_SEEN_PERSIST_INTERVAL_SECS: i64 = 300;
/// Longest notification body preview; the full text lives in the transcript.
const NOTIFICATION_BODY_MAX_CHARS: usize = 160;
/// Upstream request ceiling: chat sends return immediately (the turn streams
/// over the WebSocket), so a slow upstream must fail fast, not hang a phone.
const UPSTREAM_TIMEOUT_SECS: u64 = 30;
/// Largest proxied request body (a chat message with pasted images).
const MAX_PROXY_BODY_BYTES: usize = 10 * 1024 * 1024;
/// Mobile WebSocket broadcast depth, mirroring the harness web stream.
const MOBILE_BROADCAST_CAPACITY: usize = 512;
/// First upstream reconnect delay; doubles up to the cap below.
const UPSTREAM_RECONNECT_MIN_SECS: u64 = 1;
const UPSTREAM_RECONNECT_MAX_SECS: u64 = 30;

/// Settings for the built-in mobile connector server.
#[derive(Debug, Clone)]
pub struct MobileConnectorOptions {
    /// Interface to bind (default `0.0.0.0`: phones reach it over the LAN).
    pub host: String,
    /// Port to listen on (default 3081, the standalone connector's port).
    pub port: u16,
    /// Upstream harness web server base URL (default `http://127.0.0.1:3080`).
    pub luna_base: String,
    /// Static harness token exchanged for the session cookie. `None` is fine
    /// for pairing-only use: proxied routes fail until it is provided.
    pub luna_token: Option<String>,
    /// Operator token allowing non-loopback admin calls (`X-Operator-Token`).
    pub operator_token: Option<String>,
    /// Internal readiness file written once the listener is bound (the
    /// detached-spawn handshake `/pair` waits on).
    pub ready_file: Option<PathBuf>,
}

impl Default for MobileConnectorOptions {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 3081,
            luna_base: "http://127.0.0.1:3080".to_string(),
            luna_token: None,
            operator_token: None,
            ready_file: None,
        }
    }
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_secret(secret: &str) -> String {
    let digest = Sha256::digest(secret.trim().as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let first_line = text.lines().next().unwrap_or("").trim();
    let mut out: String = first_line.chars().take(max_chars).collect();
    if first_line.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// One paired phone. Only the token hash is ever persisted.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeviceRecord {
    id: String,
    name: String,
    token_hash: String,
    created_at: DateTime<Utc>,
    last_seen_at: Option<DateTime<Utc>>,
}

/// Public device summary (never the hash).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSummary {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: Option<DateTime<Utc>>,
}

/// A phone notification derived from a harness app event (or a call invite).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileNotification {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub title: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct MobileStoreFile {
    devices: Vec<DeviceRecord>,
}

/// Pairing codes, device tokens, and per-device pending notifications.
/// Persisted at the same path the standalone `luna-mobile-connector` uses,
/// so devices paired with one stay paired with the other.
pub struct MobileStore {
    path: PathBuf,
    file: std::sync::RwLock<MobileStoreFile>,
    /// Hashed pairing code -> expiry. In-memory only: a connector restart
    /// voids outstanding codes, which is the safe direction.
    pairing_codes: std::sync::RwLock<HashMap<String, Instant>>,
    /// Unacknowledged notifications, per device id.
    pending: std::sync::RwLock<HashMap<String, Vec<MobileNotification>>>,
}

impl MobileStore {
    pub fn new(path: PathBuf) -> Self {
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<MobileStoreFile>(&raw).ok())
            .unwrap_or_else(|| {
                if path.exists() {
                    tracing::warn!(
                        "mobile device store at {} did not parse; starting empty",
                        path.display()
                    );
                }
                MobileStoreFile::default()
            });
        Self {
            path,
            file: std::sync::RwLock::new(loaded),
            pairing_codes: std::sync::RwLock::new(HashMap::new()),
            pending: std::sync::RwLock::new(HashMap::new()),
        }
    }

    fn persist(&self) {
        let snapshot = match self.file.read() {
            Ok(f) => f,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Ok(body) = serde_json::to_string_pretty(&*snapshot) else {
            return;
        };
        if let Some(parent) = self.path.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                tracing::warn!("mobile store dir {}: {err}", parent.display());
                return;
            }
        }
        // Owner-only (0600): the file carries device token hashes.
        if let Err(err) = harness_core::fsutil::write_private(&self.path, body.as_bytes()) {
            tracing::warn!("failed to persist mobile devices: {err}");
        }
    }

    /// Mint a single-use pairing code; returns the plaintext for the QR/link.
    pub fn create_pairing_code(&self) -> String {
        let code = random_hex(PAIRING_CODE_BYTES);
        let mut codes = self
            .pairing_codes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        codes.retain(|_, expiry| *expiry > now);
        codes.insert(hash_secret(&code), now + PAIRING_CODE_TTL);
        code
    }

    /// Redeem a pairing code. On success returns `(device_id, token)`; the
    /// token plaintext is shown to the phone exactly once.
    pub fn redeem_pairing_code(
        &self,
        code: &str,
        device_name: Option<&str>,
    ) -> Option<(String, String)> {
        let hashed = hash_secret(code);
        {
            let mut codes = self
                .pairing_codes
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            codes.retain(|_, expiry| *expiry > now);
            // Single-use: removing on any attempt burns the code.
            codes.remove(&hashed)?;
        }
        let token = random_hex(DEVICE_TOKEN_BYTES);
        let mut name = device_name
            .unwrap_or("Android phone")
            .trim()
            .chars()
            .take(64)
            .collect::<String>();
        if name.is_empty() {
            name = "Android phone".to_string();
        }
        let record = DeviceRecord {
            id: Uuid::new_v4().to_string(),
            name,
            token_hash: hash_secret(&token),
            created_at: Utc::now(),
            last_seen_at: Some(Utc::now()),
        };
        let device_id = record.id.clone();
        {
            let mut file = self.file.write().unwrap_or_else(|e| e.into_inner());
            file.devices.push(record);
        }
        self.persist();
        Some((device_id, token))
    }

    /// Authenticate a device token, returning the device id. Updates
    /// `last_seen_at` in memory, persisting at most every few minutes.
    pub fn authenticate(&self, token: &str) -> Option<String> {
        let hashed = hash_secret(token);
        let mut persist_needed = false;
        let found = {
            let mut file = self.file.write().unwrap_or_else(|e| e.into_inner());
            let now = Utc::now();
            file.devices
                .iter_mut()
                .find(|d| constant_time_eq(&d.token_hash, &hashed))
                .map(|d| {
                    let stale = d.last_seen_at.is_none_or(|seen| {
                        (now - seen).num_seconds() >= LAST_SEEN_PERSIST_INTERVAL_SECS
                    });
                    if stale {
                        persist_needed = true;
                    }
                    d.last_seen_at = Some(now);
                    d.id.clone()
                })
        };
        if persist_needed {
            self.persist();
        }
        found
    }

    pub fn list_devices(&self) -> Vec<DeviceSummary> {
        let file = self.file.read().unwrap_or_else(|e| e.into_inner());
        file.devices
            .iter()
            .map(|d| DeviceSummary {
                id: d.id.clone(),
                name: d.name.clone(),
                created_at: d.created_at,
                last_seen_at: d.last_seen_at,
            })
            .collect()
    }

    pub fn revoke_device(&self, device_id: &str) -> bool {
        let removed = {
            let mut file = self.file.write().unwrap_or_else(|e| e.into_inner());
            let before = file.devices.len();
            file.devices.retain(|d| d.id != device_id);
            file.devices.len() != before
        };
        if removed {
            self.pending
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(device_id);
            self.persist();
        }
        removed
    }

    /// Queue a notification for every paired device (capped per device).
    pub fn push_notification(&self, notification: MobileNotification) {
        let devices: Vec<String> = {
            let file = self.file.read().unwrap_or_else(|e| e.into_inner());
            file.devices.iter().map(|d| d.id.clone()).collect()
        };
        let mut pending = self.pending.write().unwrap_or_else(|e| e.into_inner());
        for device_id in devices {
            let queue = pending.entry(device_id).or_default();
            queue.push(notification.clone());
            let excess = queue
                .len()
                .saturating_sub(MAX_PENDING_NOTIFICATIONS_PER_DEVICE);
            if excess > 0 {
                queue.drain(..excess);
            }
        }
    }

    pub fn pending_for(&self, device_id: &str) -> Vec<MobileNotification> {
        self.pending
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(device_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn ack_notification(&self, device_id: &str, notification_id: &str) -> bool {
        let mut pending = self.pending.write().unwrap_or_else(|e| e.into_inner());
        let Some(queue) = pending.get_mut(device_id) else {
            return false;
        };
        let before = queue.len();
        queue.retain(|n| n.id != notification_id);
        queue.len() != before
    }
}

/// Extract a device token from `Authorization: Bearer …` or
/// `X-Luna-Device-Token` request headers.
pub fn device_token_from(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get("x-luna-device-token")
        .and_then(|v| v.to_str().ok())
    {
        let token = value.trim();
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    let auth = headers.get("authorization")?.to_str().ok()?;
    let token = auth
        .strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("bearer "))?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

struct AppState {
    store: Arc<MobileStore>,
    http: reqwest::Client,
    /// Client with redirects disabled, only for the token exchange.
    exchange_http: reqwest::Client,
    luna_base: String,
    luna_token: Option<String>,
    /// `luna_session=<value>` cookie header value once exchanged.
    luna_cookie: Mutex<Option<String>>,
    /// Operator token for non-loopback admin calls (`X-Operator-Token`).
    operator_token: Option<String>,
    mobile_tx: broadcast::Sender<serde_json::Value>,
}

fn device_id_of(state: &AppState, headers: &HeaderMap) -> Option<String> {
    device_token_from(headers).and_then(|token| state.store.authenticate(&token))
}

/// Operator actions (mint pairing codes, revoke devices, invite calls) are
/// allowed from loopback — the PC itself — or with the optional
/// `CONNECTOR_OPERATOR_TOKEN`. A paired phone token is never enough, so a
/// phone can never mint another device.
fn operator_allowed(state: &AppState, headers: &HeaderMap, peer: SocketAddr) -> bool {
    if peer.ip().is_loopback() {
        return true;
    }
    let Some(expected) = state.operator_token.as_deref() else {
        return false;
    };
    headers
        .get("x-operator-token")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|given| constant_time_eq(given.trim(), expected))
}

#[allow(clippy::result_large_err)]
fn operator_required(
    state: &AppState,
    headers: &HeaderMap,
    peer: SocketAddr,
) -> Result<(), Response> {
    if operator_allowed(state, headers, peer) {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            "operator access required (loopback or X-Operator-Token)",
        )
            .into_response())
    }
}

#[allow(clippy::result_large_err)]
fn device_required(state: &AppState, headers: &HeaderMap) -> Result<String, Response> {
    device_id_of(state, headers)
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "device token required").into_response())
}

/// Exchange the harness token for a `luna_session` cookie. The harness
/// issues it as a 302 to `/`; redirects are disabled so the `Set-Cookie`
/// header can be read directly instead of depending on a cookie jar.
async fn ensure_luna_session(state: &Arc<AppState>) -> Result<String, String> {
    if let Some(cookie) = state.luna_cookie.lock().await.clone() {
        return Ok(cookie);
    }
    let token = state.luna_token.as_deref().ok_or_else(|| {
        "no harness token configured for the mobile connector: start `luna web` \
         (the built-in connector does this automatically when it can) or pass \
         --luna-token / LUNA_WEB_TOKEN"
            .to_string()
    })?;
    let url = format!("{}/?token={}", state.luna_base.trim_end_matches('/'), token);
    let resp = state
        .exchange_http
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("harness token exchange failed: {e}"))?;
    let cookie = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|raw| {
            raw.split(';')
                .next()
                .filter(|pair| pair.trim_start().starts_with("luna_session="))
                .map(str::trim)
                .map(str::to_string)
        })
        .ok_or_else(|| {
            format!(
                "harness rejected the token exchange (HTTP {}): \
                 check the connector token matches `luna web --token`",
                resp.status()
            )
        })?;
    *state.luna_cookie.lock().await = Some(cookie.clone());
    Ok(cookie)
}

/// Map a harness app-event JSON value to a phone notification, if the event
/// is worth interrupting the user for. Streaming deltas are not.
pub fn notification_for_event(event: &serde_json::Value) -> Option<MobileNotification> {
    let base =
        |kind: &str, session_id: Option<String>, title: &str, body: String| MobileNotification {
            id: Uuid::new_v4().to_string(),
            kind: kind.to_string(),
            session_id,
            title: title.to_string(),
            body: truncate_preview(&body, NOTIFICATION_BODY_MAX_CHARS),
            created_at: Utc::now(),
        };
    let session_id = || {
        event
            .get("session_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let text_of = |key: &str| {
        event
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    match event.get("kind").and_then(|v| v.as_str())? {
        "approval_requested" => {
            let req = event
                .get("request")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let tool = req.get("tool").and_then(|v| v.as_str()).unwrap_or("a tool");
            let body = match req.get("target").and_then(|v| v.as_str()) {
                Some(target) if !target.trim().is_empty() => format!("{tool}: {target}"),
                _ => format!("Luna wants to run {tool}"),
            };
            Some(base(
                "approval_needed",
                session_id(),
                "Approval needed",
                body,
            ))
        }
        "clarify_requested" => {
            let question = event
                .get("request")
                .and_then(|r| r.get("questions"))
                .and_then(|qs| qs.as_array())
                .and_then(|qs| qs.first())
                .and_then(|q| q.get("question"))
                .and_then(|q| q.as_str())
                .filter(|q| !q.trim().is_empty())
                .unwrap_or("A question is waiting in Luna")
                .to_string();
            Some(base(
                "clarify_needed",
                session_id(),
                "Luna needs your answer",
                question,
            ))
        }
        "sudo_requested" => Some(base(
            "sudo_needed",
            session_id(),
            "Permission needed",
            "Luna is waiting for a sudo password".to_string(),
        )),
        "turn_finished" => Some(base(
            "turn_finished",
            session_id(),
            "Luna finished",
            text_of("reply"),
        )),
        "turn_failed" => Some(base(
            "turn_failed",
            session_id(),
            "Luna hit an error",
            text_of("error"),
        )),
        "subagent_finished" => {
            let success = event
                .get("success")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            Some(base(
                if success {
                    "subagent_finished"
                } else {
                    "subagent_failed"
                },
                session_id(),
                if success {
                    "Background task finished"
                } else {
                    "Background task failed"
                },
                text_of("summary"),
            ))
        }
        "job_completed" => Some(base(
            "job_completed",
            session_id(),
            "Job completed",
            text_of("command"),
        )),
        _ => None,
    }
}

fn ws_url_for(base: &str) -> String {
    let ws_base = base
        .trim_end_matches('/')
        .replace("https://", "wss://")
        .replace("http://", "ws://");
    format!("{ws_base}/api/ws")
}

/// Hold one upstream WebSocket to the harness and fan events out to phones.
/// Reconnects with backoff; lag is reported to phones as a `resync` frame so
/// they reload transcripts instead of trusting a gappy stream.
fn spawn_upstream_forwarder(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut backoff = UPSTREAM_RECONNECT_MIN_SECS;
        loop {
            let cookie = match ensure_luna_session(&state).await {
                Ok(c) => c,
                Err(err) => {
                    tracing::warn!("upstream session: {err}");
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(UPSTREAM_RECONNECT_MAX_SECS);
                    continue;
                }
            };
            let url = ws_url_for(&state.luna_base);
            // `into_client_request` on the URL string generates the required
            // handshake headers (sec-websocket-key etc.); a hand-built
            // http::Request would be missing them and rejected.
            use tokio_tungstenite::tungstenite::client::IntoClientRequest;
            let mut request = match url.as_str().into_client_request() {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!("bad upstream ws url {url}: {err}");
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    continue;
                }
            };
            match tokio_tungstenite::tungstenite::http::header::HeaderValue::from_str(&cookie) {
                Ok(value) => {
                    request.headers_mut().insert(
                        tokio_tungstenite::tungstenite::http::header::HeaderName::from_static(
                            "cookie",
                        ),
                        value,
                    );
                }
                Err(err) => {
                    tracing::warn!("bad upstream cookie header: {err}");
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    continue;
                }
            }
            let (mut upstream, _) = match tokio_tungstenite::connect_async(request).await {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::warn!("upstream ws connect failed: {err}");
                    *state.luna_cookie.lock().await = None;
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(UPSTREAM_RECONNECT_MAX_SECS);
                    continue;
                }
            };
            backoff = UPSTREAM_RECONNECT_MIN_SECS;
            tracing::info!("upstream harness ws connected");
            while let Some(frame) = upstream.next().await {
                match frame {
                    Ok(tokio_tungstenite::tungstenite::Message::Text(text)) => {
                        let Ok(event) = serde_json::from_str::<serde_json::Value>(&text) else {
                            continue;
                        };
                        let _ = state.mobile_tx.send(serde_json::json!({
                            "kind": "app_event",
                            "event": event,
                        }));
                        if let Some(notification) = notification_for_event(&event) {
                            state.store.push_notification(notification.clone());
                            let _ = state.mobile_tx.send(serde_json::json!({
                                "kind": "notification",
                                "notification": notification,
                            }));
                        }
                    }
                    Ok(tokio_tungstenite::tungstenite::Message::Close(_)) => break,
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!("upstream ws error: {err}");
                        break;
                    }
                }
            }
            tracing::warn!("upstream harness ws disconnected; reconnecting");
            *state.luna_cookie.lock().await = None;
            tokio::time::sleep(Duration::from_secs(backoff)).await;
        }
    });
}

#[derive(Serialize, Deserialize)]
struct PairingCreated {
    code: String,
    expires_in_secs: u64,
}

#[allow(clippy::result_large_err)]
async fn create_pairing(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<PairingCreated>, Response> {
    operator_required(&state, &headers, peer)?;
    let code = state.store.create_pairing_code();
    Ok(Json(PairingCreated {
        code,
        expires_in_secs: PAIRING_CODE_TTL.as_secs(),
    }))
}

#[derive(Deserialize)]
struct RedeemPairingReq {
    code: String,
    device_name: Option<String>,
}

#[derive(Serialize)]
struct RedeemPairingResp {
    device_id: String,
    token: String,
}

/// The only unauthenticated route: redeeming a single-use pairing code.
async fn redeem_pairing(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<RedeemPairingReq>,
) -> Result<Json<RedeemPairingResp>, (StatusCode, String)> {
    state
        .store
        .redeem_pairing_code(&payload.code, payload.device_name.as_deref())
        .map(|(device_id, token)| Json(RedeemPairingResp { device_id, token }))
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                "invalid or expired pairing code".to_string(),
            )
        })
}

#[allow(clippy::result_large_err)]
async fn list_devices(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Vec<DeviceSummary>>, Response> {
    operator_required(&state, &headers, peer)?;
    Ok(Json(state.store.list_devices()))
}

#[allow(clippy::result_large_err)]
async fn revoke_device_route(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(device_id): AxumPath<String>,
) -> Result<StatusCode, Response> {
    operator_required(&state, &headers, peer)?;
    if state.store.revoke_device(&device_id) {
        Ok(StatusCode::OK)
    } else {
        Err((StatusCode::NOT_FOUND, "device not found").into_response())
    }
}

#[derive(Debug, Default, Deserialize)]
struct InviteCallReq {
    device_id: Option<String>,
    session_id: Option<String>,
    text: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct InviteCallResp {
    call_id: String,
}

/// Ask Luna to call a paired phone: broadcast a `call_invite` frame on the
/// mobile WebSocket. Operator-only (loopback CLI or operator token); the
/// phone's UI turns it into a ringing incoming-call screen while the app is
/// connected.
#[allow(clippy::result_large_err)]
async fn invite_call(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(payload): Json<InviteCallReq>,
) -> Result<Json<InviteCallResp>, Response> {
    operator_required(&state, &headers, peer)?;
    let call_id = Uuid::new_v4().to_string();
    let _ = state.mobile_tx.send(serde_json::json!({
        "kind": "call_invite",
        "call_id": call_id,
        "session_id": payload.session_id,
        "text": payload.text,
        "target_device_id": payload.device_id,
    }));
    Ok(Json(InviteCallResp { call_id }))
}

#[allow(clippy::result_large_err)]
async fn list_notifications(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<MobileNotification>>, Response> {
    let device_id = device_required(&state, &headers)?;
    Ok(Json(state.store.pending_for(&device_id)))
}

#[allow(clippy::result_large_err)]
async fn ack_notification_route(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(notification_id): AxumPath<String>,
) -> Result<StatusCode, Response> {
    let device_id = device_required(&state, &headers)?;
    if state.store.ack_notification(&device_id, &notification_id) {
        Ok(StatusCode::OK)
    } else {
        Err((StatusCode::NOT_FOUND, "notification not found").into_response())
    }
}

// ---------------------------------------------------------------------------
// Duplex mobile WebSocket: harness events + notifications down, call
// signaling and notification-acks up.
// ---------------------------------------------------------------------------

async fn mobile_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let device_id = device_id_of(&state, &headers);
    ws.on_upgrade(move |socket| handle_mobile_socket(socket, state, device_id))
}

async fn handle_mobile_socket(
    mut socket: WebSocket,
    state: Arc<AppState>,
    device_id: Option<String>,
) {
    let mut rx = state.mobile_tx.subscribe();

    let hello = serde_json::json!({
        "kind": "hello",
        "device_id": device_id,
        "protocol": 1,
    })
    .to_string();
    if socket.send(WsMessage::Text(hello.into())).await.is_err() {
        return;
    }

    // Replay anything queued while this phone was away, oldest first. The
    // phone acks each one; until then it stays queued (at-least-once).
    if let Some(device_id) = device_id.as_deref() {
        for notification in state.store.pending_for(device_id) {
            let frame = serde_json::json!({
                "kind": "notification",
                "notification": notification,
            })
            .to_string();
            if socket.send(WsMessage::Text(frame.into())).await.is_err() {
                return;
            }
        }
    }

    loop {
        tokio::select! {
            event = rx.recv() => {
                match event {
                    Ok(frame) => {
                        // Directed call invites only ring their target device.
                        let directed_to_other = device_id.is_some()
                            && frame.get("kind").and_then(|k| k.as_str()) == Some("call_invite")
                            && frame.get("target_device_id").and_then(|v| v.as_str())
                                .is_some_and(|target| Some(target) != device_id.as_deref());
                        if directed_to_other {
                            continue;
                        }
                        let json = frame.to_string();
                        let sent = tokio::time::timeout(
                            Duration::from_secs(5),
                            socket.send(WsMessage::Text(json.into())),
                        ).await;
                        if !matches!(sent, Ok(Ok(()))) {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let resync = serde_json::json!({ "kind": "resync" }).to_string();
                        if socket.send(WsMessage::Text(resync.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        let _ = handle_mobile_client_message(&state, &mut socket, device_id.as_deref(), text.as_str()).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

/// Handle one inbound phone frame. Call-signaling frames are rebroadcast as
/// `call_state` so every connected client observes the same state machine.
async fn handle_mobile_client_message(
    state: &Arc<AppState>,
    socket: &mut WebSocket,
    device_id: Option<&str>,
    text: &str,
) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    match value.get("action").and_then(|v| v.as_str()).unwrap_or("") {
        "ping" => {
            let pong = serde_json::json!({ "kind": "pong" }).to_string();
            return socket.send(WsMessage::Text(pong.into())).await.is_err();
        }
        "call_start" => {
            let call_id = value
                .get("call_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let _ = state.mobile_tx.send(serde_json::json!({
                "kind": "call_state",
                "call_id": call_id,
                "state": "connected",
                "session_id": value.get("session_id").cloned().unwrap_or(serde_json::Value::Null),
                "device_id": device_id,
                "origin": "device",
            }));
        }
        "call_accept" | "call_decline" | "call_end" => {
            let state_name = match value.get("action").and_then(|v| v.as_str()) {
                Some("call_accept") => "accepted",
                Some("call_decline") => "declined",
                _ => "ended",
            };
            let _ = state.mobile_tx.send(serde_json::json!({
                "kind": "call_state",
                "call_id": value.get("call_id").cloned().unwrap_or(serde_json::Value::Null),
                "state": state_name,
                "session_id": value.get("session_id").cloned().unwrap_or(serde_json::Value::Null),
                "device_id": device_id,
                "origin": "device",
            }));
        }
        "notify_ack" => {
            if let (Some(device), Some(notification_id)) = (
                device_id,
                value.get("notification_id").and_then(|v| v.as_str()),
            ) {
                state.store.ack_notification(device, notification_id);
            }
        }
        _ => {}
    }
    false
}

// ---------------------------------------------------------------------------
// Authenticated proxy to the harness REST API. The phone speaks the same
// /api/sessions... surface as the web UI; the connector swaps its device
// token for the harness session cookie.
// ---------------------------------------------------------------------------

async fn proxy_handler(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if path.starts_with("/api/mobile/") {
        return (StatusCode::NOT_FOUND, "unknown mobile route").into_response();
    }
    if device_id_of(&state, req.headers()).is_none() {
        return (StatusCode::UNAUTHORIZED, "device token required").into_response();
    }
    let method = req.method().clone();
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let content_type = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = match axum::body::to_bytes(req.into_body(), MAX_PROXY_BODY_BYTES).await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("request body: {err}"),
            )
                .into_response()
        }
    };

    let mut retried = false;
    loop {
        let cookie = match ensure_luna_session(&state).await {
            Ok(c) => c,
            Err(err) => {
                return (StatusCode::BAD_GATEWAY, err).into_response();
            }
        };
        let url = format!("{}{path}{query}", state.luna_base.trim_end_matches('/'));
        let mut builder = state
            .http
            .request(method.clone(), &url)
            .header("cookie", &cookie);
        if let Some(ct) = &content_type {
            builder = builder.header("content-type", ct);
        }
        let resp = match builder.body(body.clone()).send().await {
            Ok(r) => r,
            Err(err) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    format!("harness unreachable: {err}"),
                )
                    .into_response()
            }
        };
        if resp.status() == StatusCode::UNAUTHORIZED && !retried {
            // Cookie expired (harness restarted): re-exchange once and retry.
            retried = true;
            *state.luna_cookie.lock().await = None;
            continue;
        }
        let status = resp.status();
        let upstream_ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(err) => {
                return (StatusCode::BAD_GATEWAY, format!("harness response: {err}"))
                    .into_response()
            }
        };
        let mut builder = Response::builder().status(status);
        if let Some(ct) = upstream_ct {
            if let Ok(value) = HeaderValue::from_str(&ct) {
                builder = builder.header("content-type", value);
            }
        }
        return match builder.body(Body::from(bytes)) {
            Ok(r) => r.into_response(),
            Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "response build failed").into_response(),
        };
    }
}

fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/mobile/ws", get(mobile_ws_handler))
        .route("/api/mobile/pairing", post(create_pairing))
        .route("/api/mobile/pair", post(redeem_pairing))
        .route("/api/mobile/devices", get(list_devices))
        .route(
            "/api/mobile/devices/{device_id}",
            delete(revoke_device_route),
        )
        .route("/api/mobile/call", post(invite_call))
        .route("/api/mobile/notifications", get(list_notifications))
        .route(
            "/api/mobile/notifications/{notification_id}/ack",
            post(ack_notification_route),
        )
        .fallback(any(proxy_handler))
        .with_state(state)
}

/// The device store path: `$LUNA_MOBILE_DATA/devices.json`, else
/// `~/.luna-mobile/devices.json` — the standalone connector's location.
fn data_file_path() -> PathBuf {
    if let Ok(dir) = std::env::var("LUNA_MOBILE_DATA") {
        return PathBuf::from(dir).join("devices.json");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".luna-mobile/devices.json");
    }
    PathBuf::from("luna-mobile-data/devices.json")
}

/// Best-effort LAN address of this machine (the address a phone on the same
/// Wi-Fi would dial), via a UDP socket's chosen source address.
fn detected_lan_ip() -> String {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0");
    if let Ok(socket) = socket {
        if socket.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = socket.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

fn write_ready_file(path: Option<&Path>, port: u16) {
    if let Some(p) = path {
        if let Some(parent) = p.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                tracing::warn!("could not create the mobile connector ready dir: {error}");
            }
        }
        let payload = serde_json::json!({ "ok": true, "port": port });
        let tmp = p.with_extension("tmp");
        if harness_core::fsutil::write_private(&tmp, payload.to_string().as_bytes()).is_ok() {
            if let Err(error) = harness_core::fsutil::replace_file(&tmp, p) {
                tracing::warn!("could not publish the mobile connector ready file: {error}");
            }
        } else if let Err(error) =
            harness_core::fsutil::write_private(p, payload.to_string().as_bytes())
        {
            tracing::warn!("could not write the mobile connector ready file: {error}");
        }
    }
}

/// Serve the mobile connector until the process is killed. This is the
/// built-in equivalent of the standalone `luna-mobile-connector serve`.
pub async fn run_mobile_connector(
    options: MobileConnectorOptions,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let luna_token = options.luna_token.filter(|t| !t.trim().is_empty());
    let operator_token = options.operator_token.filter(|t| !t.trim().is_empty());

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(UPSTREAM_TIMEOUT_SECS))
        .build()?;
    let exchange_http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(UPSTREAM_TIMEOUT_SECS))
        .build()?;
    let (mobile_tx, _) = broadcast::channel(MOBILE_BROADCAST_CAPACITY);
    let state = Arc::new(AppState {
        store: Arc::new(MobileStore::new(data_file_path())),
        http,
        exchange_http,
        luna_base: options.luna_base.trim_end_matches('/').to_string(),
        luna_token,
        luna_cookie: Mutex::new(None),
        operator_token,
        mobile_tx,
    });

    spawn_upstream_forwarder(state.clone());

    let listener =
        tokio::net::TcpListener::bind(format!("{}:{}", options.host, options.port)).await?;
    let bound_port = listener.local_addr()?.port();
    let lan_ip = detected_lan_ip();
    println!(
        "luna mobile-connector: listening on {}:{}",
        options.host, options.port
    );
    println!("luna mobile-connector: phone base URL: http://{lan_ip}:{bound_port}");
    println!(
        "luna mobile-connector: upstream harness: {}",
        state.luna_base
    );
    if state.luna_token.is_none() {
        println!(
            "luna mobile-connector: WARNING no harness token configured; \
             pairing works, but proxied app routes will fail until one is provided"
        );
    }
    write_ready_file(options.ready_file.as_deref(), bound_port);
    axum::serve(
        listener,
        build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (MobileStore, PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "luna-mobile-connector-test-{}.json",
            Uuid::new_v4().simple()
        ));
        (MobileStore::new(path.clone()), path)
    }

    #[test]
    fn pairing_code_is_single_use() {
        let (store, path) = temp_store();
        let code = store.create_pairing_code();
        let (device_id, token) = store
            .redeem_pairing_code(&code, Some("Pixel"))
            .expect("first redeem succeeds");
        assert!(store.redeem_pairing_code(&code, Some("Pixel")).is_none());
        assert_eq!(store.authenticate(&token), Some(device_id));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn wrong_pairing_code_and_wrong_token_fail() {
        let (store, path) = temp_store();
        assert!(store.redeem_pairing_code("deadbeef", None).is_none());
        assert!(store.authenticate("not-a-token").is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn revoked_device_loses_auth_and_pending() {
        let (store, path) = temp_store();
        let code = store.create_pairing_code();
        let (device_id, token) = store
            .redeem_pairing_code(&code, None)
            .expect("redeem succeeds");
        store.push_notification(MobileNotification {
            id: "n1".to_string(),
            kind: "turn_finished".to_string(),
            session_id: Some("s1".to_string()),
            title: "Luna finished".to_string(),
            body: "done".to_string(),
            created_at: Utc::now(),
        });
        assert_eq!(store.pending_for(&device_id).len(), 1);
        assert!(store.revoke_device(&device_id));
        assert!(store.authenticate(&token).is_none());
        assert!(store.pending_for(&device_id).is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn notification_mapping_covers_interrupt_worthy_events_only() {
        let finished = notification_for_event(&serde_json::json!({
            "kind": "turn_finished",
            "session_id": "s1",
            "reply": "hello\nworld",
        }))
        .expect("turn finished notifies");
        assert_eq!(finished.kind, "turn_finished");
        assert_eq!(finished.body, "hello");

        assert!(notification_for_event(&serde_json::json!({
            "kind": "content_delta",
            "session_id": "s1",
            "delta": "streaming",
        }))
        .is_none());

        let approval = notification_for_event(&serde_json::json!({
            "kind": "approval_requested",
            "request_id": "r1",
            "session_id": "s1",
            "request": { "tool": "shell", "call_id": "c1", "target": "cargo test" },
        }))
        .expect("approval notifies");
        assert_eq!(approval.kind, "approval_needed");
        assert!(approval.body.contains("cargo test"));
    }

    #[test]
    fn device_token_header_parsing() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            "Bearer abc123".parse().expect("header value"),
        );
        assert_eq!(device_token_from(&headers).as_deref(), Some("abc123"));
        headers.insert(
            "x-luna-device-token",
            "xyz789".parse().expect("header value"),
        );
        assert_eq!(device_token_from(&headers).as_deref(), Some("xyz789"));
    }
}
