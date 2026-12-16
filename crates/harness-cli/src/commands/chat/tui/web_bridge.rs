//! Live bridge between the Terminal TUI and `luna web`.
//!
//! Routing TUI turns through `luna web` and subscribing to `/api/ws` makes
//! `luna web` the single execution host for active sessions, so a session
//! started in the TUI streams live in the web/mobile app and vice versa.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use futures_util::StreamExt;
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

#[derive(Clone)]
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
    let url = format!("{}/api/auth/status", base_url.trim_end_matches('/'));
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

    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "web",
        "--daemon-child",
        "--no-open",
        "--host",
        "127.0.0.1",
        "--port",
        "3080",
        "--ready-file",
    ])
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
        if std::env::var_os("LUNA_NO_WEB_DAEMON").is_some() {
            return None;
        }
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
        };

        bridge.refresh_busy_sessions().await;
        bridge.spawn_ws_listener(config.clone(), event_tx, notifier);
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
                    if let Ok((mut stream, _)) = tokio_tungstenite::connect_async(req).await {
                        if has_connected_once {
                            needs_resync.store(true, Ordering::SeqCst);
                            notifier.notify_one();
                        }
                        has_connected_once = true;
                        while let Some(msg) = stream.next().await {
                            let Ok(msg) = msg else {
                                break;
                            };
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

    pub async fn fetch_session_tasks(&self, session_id: &str) -> Option<Vec<SubagentTaskRecord>> {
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
        resp.json::<TasksPayload>().await.ok().map(|p| p.subagents)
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
            },
            "s_active",
        ));
        assert!(!statuses.busy.contains("s_bg"));
        assert!(statuses.unread_done.contains("s_bg"));
    }
}
