//! Live bridge between the Terminal TUI and `luna web`.
//!
//! Routing TUI turns through `luna web` and subscribing to `/api/ws` makes
//! `luna web` the single execution host for active sessions, so a session
//! started in the TUI streams live in the web/mobile app and vice versa.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use harness_app::events::AppEvent;
use harness_core::tools::delegate::SubagentTaskRecord;
use harness_core::Config;
use serde::Deserialize;
use tokio::sync::{mpsc, Notify};

use crate::commands::web;

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RemoteToolCallSnapshot {
    pub name: String,
    pub arguments: serde_json::Value,
    pub output: String,
    pub is_error: Option<bool>,
    pub finished: bool,
    /// Seconds the finished call ran, when the server measured it.
    #[serde(default)]
    pub elapsed_secs: Option<f32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RemoteActiveTurn {
    pub active: bool,
    pub query: String,
    pub reasoning: String,
    pub content: String,
    pub tool_calls: Vec<RemoteToolCallSnapshot>,
    pub started_at_unix_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RemoteSessionStatuses {
    pub busy: HashSet<String>,
    pub unread_done: HashSet<String>,
    pub needs_attention: HashSet<String>,
}

impl RemoteSessionStatuses {
    /// Update background/foreground session badges from any incoming `AppEvent`.
    /// Returns `true` when any status set changed so the UI knows to redraw.
    pub fn apply_event(&mut self, evt: &AppEvent, active_session_id: &str) -> bool {
        let sid = evt.session_id();
        match evt {
            AppEvent::TurnStarted { .. } => {
                let changed = self.busy.insert(sid.to_string());
                let cleared_done = self.unread_done.remove(sid);
                changed || cleared_done
            }
            AppEvent::TurnFinished { .. } | AppEvent::TurnFailed { .. } => {
                let mut changed = self.busy.remove(sid);
                changed |= self.needs_attention.remove(sid);
                if sid != active_session_id {
                    changed |= self.unread_done.insert(sid.to_string());
                }
                changed
            }
            AppEvent::ApprovalRequested { .. }
            | AppEvent::ClarifyRequested { .. }
            | AppEvent::SudoRequested { .. } => self.needs_attention.insert(sid.to_string()),
            AppEvent::ApprovalResolved { .. }
            | AppEvent::ClarifyResolved { .. }
            | AppEvent::SudoResolved { .. } => self.needs_attention.remove(sid),
            _ => false,
        }
    }
}

/// Client ping cadence on the TUI↔daemon socket: proves the link is alive.
const WS_PING_INTERVAL: Duration = Duration::from_secs(15);
/// A read that produces nothing for this long means the link is dead
/// (half-open TCP after a silent drop); break out and reconnect. Must
/// exceed [`WS_PING_INTERVAL`] so a healthy idle socket's own ping/pong
/// traffic never trips it.
const WS_READ_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone)]
#[allow(clippy::type_complexity)]
pub(crate) struct WebBridge {
    client: reqwest::Client,
    runtime_dir: std::path::PathBuf,
    base_url: Arc<RwLock<String>>,
    local_token: Arc<RwLock<String>>,
    active_session: Arc<RwLock<String>>,
    needs_resync: Arc<AtomicBool>,
    startup_warning: Arc<RwLock<Option<String>>>,
    send_lock: Arc<tokio::sync::Mutex<()>>,
    event_tx: mpsc::UnboundedSender<AppEvent>,
    notifier: Arc<Notify>,
    statuses: Arc<RwLock<RemoteSessionStatuses>>,
    session_tasks_memo: Arc<Mutex<HashMap<String, (Instant, Vec<SubagentTaskRecord>)>>>,
    /// Short-TTL memo for `fetch_session_state`: turn-end paths fetch
    /// context counters back-to-back; 250ms staleness is invisible there.
    session_state_memo: Arc<Mutex<HashMap<String, (Instant, serde_json::Value)>>>,
}

#[derive(Debug, Deserialize)]
struct ReadyFilePayload {
    ok: bool,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    port: Option<u16>,
}

fn read_local_token(runtime_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(runtime_dir.join("web-local-token")).ok()?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn base_url_from_state(st: &web::WebServerState) -> String {
    let host = match st.host.as_str() {
        "0.0.0.0" | "" => "127.0.0.1",
        "::" => "::1",
        other => other,
    };
    if host.contains(':') && !host.starts_with('[') {
        format!("http://[{host}]:{}", st.port)
    } else {
        format!("http://{host}:{}", st.port)
    }
}

fn discover_running_web(config: &Config) -> Option<(String, String)> {
    let runtime = web::runtime_dir(config);
    let st = web::read_state(&web::state_file_path(config))?;
    if !web::pid_is_luna_web(st.pid) {
        return None;
    }
    let token = read_local_token(&runtime)?;
    Some((base_url_from_state(&st), token))
}

async fn probe_running_web(base_url: &str, token: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(600))
        .build()
    else {
        return false;
    };
    // Authenticated endpoint: /api/auth/status is public and would accept any
    // daemon regardless of token, seeding a later 401 against a stale daemon.
    let url = format!("{}/api/heartbeat", base_url.trim_end_matches('/'));
    client
        .get(url)
        .header("X-Luna-Local-Token", token)
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

async fn discover_or_probe_web(config: &Config) -> Option<(String, String)> {
    if let Some(found) = discover_running_web(config) {
        return Some(found);
    }
    let runtime = web::runtime_dir(config);
    let token = read_local_token(&runtime)?;
    let candidate_base = web::read_state(&web::state_file_path(config))
        .map(|st| base_url_from_state(&st))
        .unwrap_or_else(|| "http://127.0.0.1:3080".to_string());
    if probe_running_web(&candidate_base, &token).await {
        return Some((candidate_base, token));
    }
    if candidate_base != "http://127.0.0.1:3080"
        && probe_running_web("http://127.0.0.1:3080", &token).await
    {
        return Some(("http://127.0.0.1:3080".to_string(), token));
    }
    None
}

/// Whether a running `luna web` daemon has zero busy sessions (turns, subagents, or jobs).
async fn is_daemon_idle(base_url: &str, token: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(600))
        .build()
    else {
        return false;
    };
    let url = format!("{}/api/heartbeat", base_url.trim_end_matches('/'));
    let Ok(resp) = client
        .get(url)
        .header("X-Luna-Local-Token", token)
        .send()
        .await
    else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return false;
    };
    if let Some(busy) = json.get("busy_sessions").and_then(|v| v.as_u64()) {
        return busy == 0;
    }
    json.get("active_sessions").and_then(|v| v.as_u64()) == Some(0)
}

async fn ensure_web_running(config: &Config) -> Option<(String, String, Option<String>)> {
    if let Some((base_url, token)) = discover_or_probe_web(config).await {
        let state_path = web::state_file_path(config);
        if let Some(st) = web::read_state(&state_path) {
            if web::pid_is_luna_web(st.pid) && web::is_daemon_stale(&st) {
                if is_daemon_idle(&base_url, &token).await {
                    if web::stop_pid(st.pid) {
                        let _ = std::fs::remove_file(&state_path);
                    }
                } else {
                    return Some((
                        base_url,
                        token,
                        Some(
                            "Connected to an older luna web daemon (active sessions in flight); restart with `luna web --stop` when idle."
                                .to_string(),
                        ),
                    ));
                }
            } else {
                return Some((base_url, token, None));
            }
        } else {
            return Some((base_url, token, None));
        }
    }

    let exe = std::env::current_exe().ok()?;
    let ready_path = std::env::temp_dir().join(format!(
        "luna-tui-web-ready-{}.json",
        uuid::Uuid::new_v4().simple()
    ));
    let _ = std::fs::remove_file(&ready_path);

    let spawn_port = std::env::var("LUNA_WEB_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(3080)
        .to_string();
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "web",
        "--daemon-child",
        "--no-open",
        "--host",
        "127.0.0.1",
        "--port",
    ])
    .arg(&spawn_port)
    .args(["--ready-file"])
    .arg(&ready_path)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    let mut child = cmd.spawn().ok()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(&ready_path) {
            let _ = std::fs::remove_file(&ready_path);
            if let Ok(payload) = serde_json::from_str::<ReadyFilePayload>(&raw) {
                if payload.ok {
                    let runtime = web::runtime_dir(config);
                    if let Some(token) = read_local_token(&runtime) {
                        let port = payload.port.unwrap_or(3080);
                        let base = format!("http://127.0.0.1:{port}");
                        let _ = web::write_state_public(
                            &web::state_file_path(config),
                            child.id(),
                            "127.0.0.1",
                            port,
                            payload.url.as_deref().unwrap_or(&base),
                            &runtime.join("web.log"),
                        );
                        return Some((base, token, None));
                    }
                    return discover_or_probe_web(config)
                        .await
                        .map(|(b, t)| (b, t, None));
                }
            }
            return discover_or_probe_web(config)
                .await
                .map(|(b, t)| (b, t, None));
        }
        if let Ok(Some(_)) = child.try_wait() {
            let _ = std::fs::remove_file(&ready_path);
            return discover_or_probe_web(config)
                .await
                .map(|(b, t)| (b, t, None));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = std::fs::remove_file(&ready_path);
    discover_or_probe_web(config)
        .await
        .map(|(b, t)| (b, t, None))
}

// Test-only helpers (`has_any_busy` etc.) are exercised only by tests;
// keep them lint-visible under --all-targets.
#[cfg_attr(not(test), allow(dead_code))]
impl WebBridge {
    /// Connect to a running `luna web` daemon (auto-starting it detached if needed)
    /// and spawn a background WebSocket listener forwarding `AppEvent`s for the
    /// active TUI session.
    pub async fn connect_or_start(
        config: &Config,
        initial_session_id: &str,
        event_tx: mpsc::UnboundedSender<AppEvent>,
        notifier: Arc<Notify>,
    ) -> Option<Self> {
        let (base_url, token, warning) = ensure_web_running(config).await?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .ok()?;

        let bridge = Self {
            client,
            runtime_dir: web::runtime_dir(config),
            base_url: Arc::new(RwLock::new(base_url)),
            local_token: Arc::new(RwLock::new(token)),
            active_session: Arc::new(RwLock::new(initial_session_id.to_string())),
            needs_resync: Arc::new(AtomicBool::new(false)),
            startup_warning: Arc::new(RwLock::new(warning)),
            send_lock: Arc::new(tokio::sync::Mutex::new(())),
            event_tx: event_tx.clone(),
            notifier: notifier.clone(),
            statuses: Arc::new(RwLock::new(RemoteSessionStatuses::default())),
            session_tasks_memo: Arc::new(Mutex::new(HashMap::new())),
            session_state_memo: Arc::new(Mutex::new(HashMap::new())),
        };

        bridge.refresh_busy_sessions().await;
        let (ws_ready_tx, ws_ready_rx) = tokio::sync::oneshot::channel();
        bridge.spawn_ws_listener(config.clone(), event_tx, notifier, Some(ws_ready_tx));
        // Wait briefly for the initial WebSocket upgrade so immediate callers
        // (such as `luna exec` posting a prompt right after connecting) cannot
        // miss early `TurnFinished`/`TurnFailed` events broadcast before the
        // server subscribes this socket.
        let _ = tokio::time::timeout(Duration::from_secs(3), ws_ready_rx).await;
        Some(bridge)
    }

    pub fn take_startup_warning(&self) -> Option<String> {
        self.startup_warning.write().ok().and_then(|mut g| g.take())
    }

    pub fn take_resync(&self) -> bool {
        self.needs_resync.swap(false, Ordering::SeqCst)
    }

    pub fn emit_local_turn_failed(&self, session_id: &str, error: String) {
        if let Ok(mut guard) = self.statuses.write() {
            guard.busy.remove(session_id);
            guard.needs_attention.remove(session_id);
        }
        let _ = self.event_tx.send(AppEvent::TurnFailed {
            session_id: session_id.to_string(),
            error,
        });
        self.notifier.notify_one();
    }

    pub fn mark_session_busy(&self, session_id: &str) {
        if let Ok(mut guard) = self.statuses.write() {
            guard.busy.insert(session_id.to_string());
            guard.unread_done.remove(session_id);
        }
        self.notifier.notify_one();
    }

    pub fn is_session_busy(&self, session_id: &str) -> bool {
        self.statuses
            .read()
            .map(|g| g.busy.contains(session_id))
            .unwrap_or(false)
    }

    pub fn has_unread_done(&self, session_id: &str) -> bool {
        self.statuses
            .read()
            .map(|g| g.unread_done.contains(session_id))
            .unwrap_or(false)
    }

    pub fn needs_attention(&self, session_id: &str) -> bool {
        self.statuses
            .read()
            .map(|g| g.needs_attention.contains(session_id))
            .unwrap_or(false)
    }

    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub fn has_any_busy(&self) -> bool {
        self.statuses
            .read()
            .map(|g| !g.busy.is_empty())
            .unwrap_or(false)
    }

    pub fn set_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.active_session.write() {
            *guard = session_id.to_string();
        }
        if let Ok(mut guard) = self.statuses.write() {
            guard.unread_done.remove(session_id);
        }
    }

    fn auth_headers(&self) -> (String, String) {
        let base = self
            .base_url
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "http://127.0.0.1:3080".to_string());
        let tok = self
            .local_token
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        (base, tok)
    }

    fn spawn_ws_listener(
        &self,
        config: Config,
        event_tx: mpsc::UnboundedSender<AppEvent>,
        notifier: Arc<Notify>,
        mut ready_tx: Option<tokio::sync::oneshot::Sender<()>>,
    ) {
        let base_url = self.base_url.clone();
        let local_token = self.local_token.clone();
        let active_session = self.active_session.clone();
        let runtime_dir = self.runtime_dir.clone();
        let needs_resync = self.needs_resync.clone();
        let statuses = self.statuses.clone();

        tokio::spawn(async move {
            let mut has_connected_once = false;
            // One warning per bridge is enough: a schema mismatch repeats for every event.
            let warned_unparseable = std::sync::atomic::AtomicBool::new(false);
            loop {
                let (base, tok) = {
                    let b = base_url.read().map(|g| g.clone()).unwrap_or_default();
                    let t = local_token.read().map(|g| g.clone()).unwrap_or_default();
                    (b, t)
                };
                let ws_base = base
                    .replacen("https://", "wss://", 1)
                    .replacen("http://", "ws://", 1);
                let ws_url = format!("{ws_base}/api/ws");

                let req = url::Url::parse(&ws_url).ok().and_then(|u| {
                    let host = match u.port() {
                        Some(p) => format!("{}:{p}", u.host_str().unwrap_or("127.0.0.1")),
                        None => u.host_str().unwrap_or("127.0.0.1").to_string(),
                    };
                    tokio_tungstenite::tungstenite::http::Request::builder()
                        .uri(ws_url.as_str())
                        .header("Host", host)
                        .header("X-Luna-Local-Token", tok.as_str())
                        .header(
                            "Sec-WebSocket-Key",
                            tokio_tungstenite::tungstenite::handshake::client::generate_key(),
                        )
                        .header("Sec-WebSocket-Version", "13")
                        .header("Connection", "Upgrade")
                        .header("Upgrade", "websocket")
                        .body(())
                        .ok()
                });

                if let Some(req) = req {
                    match tokio_tungstenite::connect_async(req).await {
                        Ok((mut stream, _)) => {
                            if let Some(tx) = ready_tx.take() {
                                let _ = tx.send(());
                            }
                            if has_connected_once {
                                needs_resync.store(true, Ordering::SeqCst);
                                notifier.notify_one();
                            }
                            has_connected_once = true;
                            // Bounded reads + client ping: a silent drop (Wi-Fi
                            // loss, suspend) leaves TCP half-open with no error
                            // and no FIN, so an unbounded `stream.next()` would
                            // wait forever and completions would never arrive.
                            // A read timeout means the link is dead: break out
                            // and let the reconnect loop below re-dial + resync.
                            let mut last_ping = std::time::Instant::now();
                            loop {
                                if last_ping.elapsed() >= WS_PING_INTERVAL {
                                    last_ping = std::time::Instant::now();
                                    if stream
                                        .send(tokio_tungstenite::tungstenite::Message::Ping(
                                            Vec::new().into(),
                                        ))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                let msg = match tokio::time::timeout(WS_READ_TIMEOUT, stream.next())
                                    .await
                                {
                                    Ok(Some(Ok(msg))) => msg,
                                    Ok(Some(Err(_))) | Ok(None) => break,
                                    Err(_elapsed) => break,
                                };
                                if matches!(
                                    msg,
                                    tokio_tungstenite::tungstenite::Message::Pong(_)
                                        | tokio_tungstenite::tungstenite::Message::Ping(_)
                                ) {
                                    continue;
                                }
                                if let tokio_tungstenite::tungstenite::Message::Text(txt) = msg {
                                    if let Ok(evt) = serde_json::from_str::<AppEvent>(&txt) {
                                        let current_sid = active_session
                                            .read()
                                            .map(|g| g.clone())
                                            .unwrap_or_default();
                                        let status_changed = statuses
                                            .write()
                                            .map(|mut g| g.apply_event(&evt, &current_sid))
                                            .unwrap_or(false);
                                        if evt.session_id() == current_sid {
                                            if event_tx.send(evt).is_err() {
                                                return;
                                            }
                                            notifier.notify_one();
                                        } else if status_changed {
                                            notifier.notify_one();
                                        }
                                    } else if serde_json::from_str::<serde_json::Value>(&txt)
                                        .ok()
                                        .and_then(|v| {
                                            v.get("kind")
                                                .and_then(|k| k.as_str())
                                                .map(|s| s == "resync")
                                        })
                                        .unwrap_or(false)
                                    {
                                        needs_resync.store(true, Ordering::SeqCst);
                                        notifier.notify_one();
                                    } else {
                                        // A payload this build cannot parse is a daemon/TUI schema
                                        // mismatch, and dropping it silently used to look like the
                                        // feature itself was broken. Say it once, with the fix.
                                        if !warned_unparseable.swap(true, Ordering::SeqCst) {
                                            tracing::warn!(
                                                "luna web sent an event this build cannot decode; \
                                                 restart the daemon (`luna web --stop`) so both sides \
                                                 run the same version"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            tracing::debug!("WebBridge WS connect failed for {ws_url}: {err}");
                        }
                    }
                }

                if event_tx.is_closed() {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                if let Some((new_base, new_tok)) = discover_running_web(&config) {
                    if let Ok(mut b) = base_url.write() {
                        *b = new_base;
                    }
                    if let Ok(mut t) = local_token.write() {
                        *t = new_tok;
                    }
                } else if let Some(new_tok) = read_local_token(&runtime_dir) {
                    if let Ok(mut t) = local_token.write() {
                        *t = new_tok;
                    }
                }
            }
        });
    }

    pub async fn fetch_active_turn(&self, session_id: &str) -> Option<RemoteActiveTurn> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/active");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<RemoteActiveTurn>().await.ok()
    }

    pub async fn fetch_command_bans(&self, session_id: &str) -> Option<Vec<String>> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/bans");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let value = resp.json::<serde_json::Value>().await.ok()?;
        Some(
            value
                .get("bans")
                .and_then(|v| v.as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        )
    }

    pub async fn ban_command(
        &self,
        session_id: &str,
        command: &str,
    ) -> Result<Vec<String>, String> {
        self.mutate_command_ban(session_id, command, "ban").await
    }

    pub async fn unban_command(
        &self,
        session_id: &str,
        command: &str,
    ) -> Result<Vec<String>, String> {
        self.mutate_command_ban(session_id, command, "unban").await
    }

    async fn mutate_command_ban(
        &self,
        session_id: &str,
        command: &str,
        action: &str,
    ) -> Result<Vec<String>, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/bans/{action}");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&serde_json::json!({ "command": command }))
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("command ban request failed: {}", resp.status()));
        }
        let value = resp
            .json::<serde_json::Value>()
            .await
            .map_err(|e| format!("invalid response: {e}"))?;
        Ok(value
            .get("bans")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn fetch_session_tasks(&self, session_id: &str) -> Option<Vec<SubagentTaskRecord>> {
        let now = Instant::now();
        if let Ok(guard) = self.session_tasks_memo.lock() {
            if let Some((cached_at, cached)) = guard.get(session_id) {
                if now.duration_since(*cached_at) < Duration::from_millis(400) {
                    return Some(cached.clone());
                }
            }
        }
        #[derive(Deserialize)]
        struct TasksPayload {
            #[serde(default)]
            subagents: Vec<SubagentTaskRecord>,
        }
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/tasks");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let tasks = resp.json::<TasksPayload>().await.ok().map(|p| p.subagents);
        if let Some(tasks_ref) = &tasks {
            if let Ok(mut guard) = self.session_tasks_memo.lock() {
                let _ = guard.insert(session_id.to_string(), (Instant::now(), tasks_ref.clone()));
            }
        }
        tasks
    }

    fn invalidate_session_tasks_memo(&self, session_id: &str) {
        if let Ok(mut guard) = self.session_tasks_memo.lock() {
            guard.remove(session_id);
        }
    }

    pub async fn refresh_busy_sessions(&self) {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/heartbeat");
        let Ok(resp) = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
        else {
            return;
        };
        if !resp.status().is_success() {
            return;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            return;
        };
        let Some(ids) = json.get("busy_session_ids").and_then(|v| v.as_array()) else {
            return;
        };
        if let Ok(mut guard) = self.statuses.write() {
            guard.busy = ids
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        }
    }

    pub async fn send_message(
        &self,
        session_id: &str,
        message: String,
        images: Vec<String>,
        mode: &str,
    ) -> Result<(), String> {
        let _send_guard = self.send_lock.lock().await;
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/send");
        let body = serde_json::json!({
            "message": message,
            "images": if images.is_empty() { None } else { Some(images) },
            "mode": mode,
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        Ok(())
    }

    /// POST the bypass toggle to the daemon (where recovery actually runs in web-only
    /// mode — the TUI process's own flag would be invisible to it).
    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn toggle_opencode_free_bypass(&self) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// GET the bypass state from the daemon (footer indicator + slash disarm check).
    pub async fn get_opencode_free_bypass(&self) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// POST an explicit bypass arm/disarm to the daemon. Setup arms with
    /// `set(true)` only after verify+confirm — never via toggle.
    pub async fn set_opencode_free_bypass(&self, armed: bool) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass/set");
        let body = serde_json::json!({ "armed": armed });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// POST the post-IP-reset response-watch timeout (seconds) to the daemon.
    pub async fn set_opencode_free_bypass_timeout(
        &self,
        secs: u64,
    ) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass/timeout");
        let body = serde_json::json!({ "post_reset_timeout_secs": secs });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// POST read-only device details (name/model, serial, state, mobile-data)
    /// for the setup confirmation popup.
    pub async fn inspect_bypass_device(&self, serial: &str) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass/inspect");
        let body = serde_json::json!({ "serial": serial });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// POST the bypass device connect+verify to the daemon (setup flow step 3).
    pub async fn connect_bypass_device(&self, serial: &str) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass/connect");
        let body = serde_json::json!({ "serial": serial });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// POST the USB→TCP/IP enable step (guide Done): switch the USB device to
    /// wireless debugging and connect to its Wi-Fi address.
    pub async fn enable_bypass_tcpip(&self) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass/enable-tcpip");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// GET the adb devices the daemon sees, for the bypass setup picker.
    pub async fn list_bypass_devices(&self) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass/devices");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// GET whether mobile data is on, per the daemon's configured device.
    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn bypass_mobile_data(&self) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/opencode-free/bypass/mobile-data");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("luna web returned {status}: {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// POST a Ctrl+D detach request to the daemon session: its running
    /// terminal tool (same process as the daemon) detaches to the background.
    pub async fn request_job_detach(&self, session_id: &str) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/jobs/detach");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("detach failed ({status}): {text}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    pub async fn set_session_mode(&self, session_id: &str, mode: &str) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/mode");
        let body = serde_json::json!({ "mode": mode });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("set mode failed ({status}): {text}"));
        }
        Ok(())
    }

    pub async fn compact_session(&self, session_id: &str) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/compact");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("compact failed ({status}): {text}"));
        }
        Ok(())
    }

    /// Per-call outcomes of the most recent assistant turn, for headless
    /// drivers that must report `denied`/`is_error` like the local path did.
    /// Pairs transcript tool results (`is_error`) with their call names via
    /// the preceding assistant message's `tool_calls`. Best-effort: empty on
    /// any decode failure.
    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn fetch_last_turn_tool_outcomes(
        &self,
        session_id: &str,
    ) -> Vec<(String, bool, String)> {
        let Ok(transcript) = self.fetch_transcript(session_id).await else {
            return Vec::new();
        };
        let Some(messages) = transcript.as_array() else {
            return Vec::new();
        };
        // Find the last assistant message carrying tool_calls.
        let mut call_names: Vec<(String, String)> = Vec::new();
        for msg in messages.iter().rev() {
            if msg.get("role").and_then(|v| v.as_str()) == Some("assistant") {
                if let Some(calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                    if !calls.is_empty() {
                        call_names = calls
                            .iter()
                            .map(|c| {
                                (
                                    c.get("id")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    c.get("name")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                )
                            })
                            .collect();
                        break;
                    }
                }
            }
        }
        if call_names.is_empty() {
            return Vec::new();
        }
        let mut outcomes: Vec<(String, bool, String)> = Vec::new();
        for msg in messages.iter().rev() {
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role != "tool" {
                if role == "assistant" {
                    break;
                }
                continue;
            }
            let cid = msg
                .get("tool_call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = call_names
                .iter()
                .find(|(id, _)| *id == cid)
                .map(|(_, n)| n.clone())
                .unwrap_or_default();
            let is_error = msg
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let content = msg
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            outcomes.push((name, is_error, content));
        }
        outcomes.reverse();
        outcomes
    }

    pub async fn interrupt_turn(&self, session_id: &str) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/interrupt");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("interrupt failed: {}", resp.status()));
        }
        Ok(())
    }

    pub async fn set_session_model(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/models/default");
        let body = serde_json::json!({
            "provider": provider,
            "model": model,
            "scope": "session",
            "session_id": session_id,
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("set model failed: {}", resp.status()));
        }
        Ok(())
    }

    /// Set a model with explicit scope/target (session|global ×
    /// session|default|compact|bgsaver|approval) via `/api/models/default`.
    pub async fn set_model_scoped(
        &self,
        session_id: Option<&str>,
        provider: &str,
        model: &str,
        scope: &str,
        target: &str,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/models/default");
        let body = serde_json::json!({
            "provider": provider,
            "model": model,
            "scope": scope,
            "target": target,
            "session_id": session_id,
        });
        let resp = self
            .client
            .post(&url)
            .header("X-LUNA-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("set model failed ({status}): {text}"));
        }
        Ok(())
    }

    /// Point the session's compaction at `provider`/`model` on the `luna web` runtime.
    ///
    /// The TUI persists the choice itself (session row or config); this only rebinds the runtime
    /// that actually folds `/compact`, whose compaction client was bound when the session was
    /// prepared. Without it the picker changed this process's agent and nothing else.
    pub async fn set_session_compaction_model(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
        is_global: bool,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/compaction-model");
        let body = serde_json::json!({
            "provider": provider,
            "model": model,
            "scope": if is_global { "global" } else { "session" },
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("set background model failed ({status}): {text}"));
        }
        Ok(())
    }

    pub async fn set_session_approvals(
        &self,
        session_id: &str,
        level: harness_core::ApprovalLevel,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/approvals");
        let body = serde_json::json!({
            "level": level.as_str(),
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("set approvals failed: {}", resp.status()));
        }
        Ok(())
    }

    pub async fn set_session_config(
        &self,
        session_id: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/config");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("set session config failed ({status}): {text}"));
        }
        // Older daemons answer 200 with an empty body; treat that as success.
        Ok(resp
            .json::<serde_json::Value>()
            .await
            .unwrap_or(serde_json::Value::Null))
    }

    pub async fn set_session_tui_output(
        &self,
        session_id: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/tui-output");
        let body = serde_json::json!({ "enabled": enabled });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("set tui output failed: {}", resp.status()));
        }
        Ok(())
    }

    pub async fn fetch_session_state(&self, session_id: &str) -> Result<serde_json::Value, String> {
        if let Ok(guard) = self.session_state_memo.lock() {
            if let Some((at, value)) = guard.get(session_id) {
                if at.elapsed() < std::time::Duration::from_millis(250) {
                    return Ok(value.clone());
                }
            }
        }
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/state");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("fetch session state failed: {}", resp.status()));
        }
        let value = resp
            .json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode session state: {e}"))?;
        if let Ok(mut guard) = self.session_state_memo.lock() {
            guard.insert(session_id.to_string(), (Instant::now(), value.clone()));
        }
        Ok(value)
    }

    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn fetch_transcript(&self, session_id: &str) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/transcript");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("fetch transcript failed: {}", resp.status()));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode transcript: {e}"))
    }

    pub async fn control_subagent(
        &self,
        session_id: &str,
        task_id: &str,
        action: &str,
        text: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/tasks/{task_id}/control");
        let body = serde_json::json!({
            "action": action,
            "text": text,
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("subagent control failed ({status}): {text}"));
        }
        let value = resp
            .json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode subagent control response: {e}"))?;
        self.invalidate_session_tasks_memo(session_id);
        Ok(value)
    }

    pub async fn kill_subagent_or_job(
        &self,
        session_id: &str,
        task_id: &str,
        kind: &str,
    ) -> Result<bool, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/tasks/{task_id}/kill");
        let body = serde_json::json!({ "kind": kind });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("kill task failed: {}", resp.status()));
        }
        let killed = resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v.get("killed").and_then(|k| k.as_bool()))
            .ok_or_else(|| "kill task response missing killed".to_string())?;
        self.invalidate_session_tasks_memo(session_id);
        Ok(killed)
    }

    pub async fn fetch_jobs(&self, session_id: &str) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/jobs");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("fetch jobs failed: {}", resp.status()));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode jobs: {e}"))
    }

    /// Fetch background jobs as typed summaries (drawer Shell/Terminals tabs).
    pub async fn fetch_job_summaries(
        &self,
        session_id: &str,
    ) -> Option<Vec<harness_core::tasks::JobSummary>> {
        let v = self.fetch_jobs(session_id).await.ok()?;
        let jobs = v.get("jobs")?;
        serde_json::from_value(jobs.clone()).ok()
    }

    pub async fn poll_job(
        &self,
        session_id: &str,
        job_id: &str,
        tail_lines: usize,
    ) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url =
            format!("{base}/api/sessions/{session_id}/jobs/{job_id}/poll?tail_lines={tail_lines}");
        let resp = self
            .client
            .get(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("poll job failed ({status}): {text}"));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode job poll: {e}"))
    }

    pub async fn kill_job(&self, session_id: &str, job_id: &str) -> Result<bool, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/jobs/{job_id}/kill");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("kill job failed: {}", resp.status()));
        }
        resp.json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v.get("killed").and_then(|k| k.as_bool()))
            .ok_or_else(|| "kill job response missing killed".to_string())
    }

    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn send_job_input(
        &self,
        session_id: &str,
        job_id: &str,
        input: &str,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/jobs/{job_id}/input");
        let body = serde_json::json!({ "input": input });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("send job input failed ({status}): {text}"));
        }
        Ok(())
    }

    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn set_workspace(
        &self,
        path: Option<&str>,
        scope: Option<&str>,
        reset: bool,
    ) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/workspace");
        let body = serde_json::json!({
            "path": path,
            "scope": scope,
            "reset": if reset { Some(true) } else { None },
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("set workspace failed ({status}): {text}"));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode workspace response: {e}"))
    }

    pub async fn create_session(&self) -> Result<String, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("create session failed ({status}): {text}"));
        }
        let v = resp
            .json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode create session: {e}"))?;
        v.get("id")
            .or_else(|| v.get("session_id"))
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .ok_or_else(|| "create session response missing id".to_string())
    }

    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn delete_session(&self, session_id: &str) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}");
        let resp = self
            .client
            .delete(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("delete session failed: {}", resp.status()));
        }
        Ok(())
    }

    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn rename_session(&self, session_id: &str, name: &str) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/rename");
        let body = serde_json::json!({ "name": name });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("rename session failed: {}", resp.status()));
        }
        Ok(())
    }

    pub async fn fork_session(&self, session_id: &str) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/fork");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("fork session failed: {}", resp.status()));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode fork session: {e}"))
    }

    pub async fn set_session_reasoning(
        &self,
        session_id: &str,
        effort: Option<String>,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/reasoning");
        let body = serde_json::json!({ "effort": effort });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("set reasoning failed ({status}): {text}"));
        }
        Ok(())
    }

    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn summarize_session(&self, session_id: &str) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/summarize");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("summarize failed ({status}): {text}"));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode summarize: {e}"))
    }

    pub async fn remember_session(&self, session_id: &str) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/remember");
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("remember failed ({status}): {text}"));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode remember: {e}"))
    }

    pub async fn set_memory_scope(
        &self,
        session_id: &str,
        project: Option<&str>,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/memory-scope");
        let body = serde_json::json!({ "project": project });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("set memory scope failed ({status}): {text}"));
        }
        Ok(())
    }

    #[allow(dead_code)] // test-only / unused in prod clippy --all-targets
    pub async fn run_worker(
        &self,
        session_id: &str,
        worker_name: &str,
        task: String,
        images: Vec<String>,
    ) -> Result<serde_json::Value, String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/worker");
        let body = serde_json::json!({
            "worker_name": worker_name,
            "task": task,
            "images": if images.is_empty() { None } else { Some(images) },
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("run worker failed ({status}): {text}"));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| format!("decode worker response: {e}"))
    }

    pub async fn resolve_approval(
        &self,
        session_id: &str,
        request_id: &str,
        decision: harness_core::ApprovalDecision,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/approval");
        let body = match decision {
            harness_core::ApprovalDecision::Run => serde_json::json!({
                "request_id": request_id,
                "decision": "run",
            }),
            harness_core::ApprovalDecision::RunWithArguments(arguments) => serde_json::json!({
                "request_id": request_id,
                "decision": "run_with_args",
                "arguments": arguments,
            }),
            harness_core::ApprovalDecision::DenyWithFeedback(feedback) => serde_json::json!({
                "request_id": request_id,
                "decision": "deny_with_feedback",
                "feedback": feedback,
            }),
            harness_core::ApprovalDecision::Deny => serde_json::json!({
                "request_id": request_id,
                "decision": "deny",
            }),
        };
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("approval failed: {}", resp.status()));
        }
        Ok(())
    }

    pub async fn resolve_clarify(
        &self,
        session_id: &str,
        request_id: &str,
        response: harness_core::ClarifyResponse,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/clarify");
        let answers: Vec<serde_json::Value> = response
            .answers
            .into_iter()
            .map(|a| {
                serde_json::json!({
                    "question": a.question,
                    "answer": a.answer,
                    "choice_index": a.choice_index,
                })
            })
            .collect();
        let body = serde_json::json!({
            "request_id": request_id,
            "answers": answers,
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("clarify failed: {}", resp.status()));
        }
        Ok(())
    }

    pub async fn resolve_sudo(
        &self,
        session_id: &str,
        request_id: &str,
        password: Option<String>,
    ) -> Result<(), String> {
        let (base, tok) = self.auth_headers();
        let url = format!("{base}/api/sessions/{session_id}/sudo");
        let body = serde_json::json!({
            "request_id": request_id,
            "password": password,
        });
        let resp = self
            .client
            .post(&url)
            .header("X-Luna-Local-Token", tok)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("failed to reach luna web: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("sudo failed: {}", resp.status()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_session_statuses_track_background_busy_attention_and_done() {
        let mut statuses = RemoteSessionStatuses::default();

        assert!(statuses.apply_event(
            &AppEvent::TurnStarted {
                session_id: "s_bg".to_string(),
                query: "work".to_string(),
            },
            "s_active",
        ));
        assert!(statuses.busy.contains("s_bg"));
        assert!(!statuses.unread_done.contains("s_bg"));

        assert!(statuses.apply_event(
            &AppEvent::ApprovalRequested {
                request_id: "req1".to_string(),
                session_id: "s_bg".to_string(),
                request: harness_core::ApprovalRequest::default(),
            },
            "s_active",
        ));
        assert!(statuses.needs_attention.contains("s_bg"));

        assert!(statuses.apply_event(
            &AppEvent::ApprovalResolved {
                request_id: "req1".to_string(),
                session_id: "s_bg".to_string(),
            },
            "s_active",
        ));
        assert!(!statuses.needs_attention.contains("s_bg"));

        assert!(statuses.apply_event(
            &AppEvent::TurnFinished {
                session_id: "s_bg".to_string(),
                reply: "done".to_string(),
                duration_ms: 10,
                prompt_tokens: 1,
                completion_tokens: 1,
                cached_tokens: 0,
                model_calls: 1,
                model_retries: 0,
                handoff: None,
                replayed: None,
            },
            "s_active",
        ));
        assert!(!statuses.busy.contains("s_bg"));
        assert!(statuses.unread_done.contains("s_bg"));
    }
}
