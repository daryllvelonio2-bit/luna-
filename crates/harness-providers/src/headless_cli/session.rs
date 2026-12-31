//! Persistent warm subprocess session for one `(driver, session_id, cwd)`.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::stream::{unfold, BoxStream};
use futures_util::StreamExt;
use harness_core::{HarnessError, StreamEvent};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

use super::protocol::{
    build_initialize_frame, build_permission_response, parse_inbound_line, InboundFrame,
};
use super::{request_host_permission, HeadlessDriver, WarmPool};

struct ActiveTurn {
    tx: mpsc::UnboundedSender<Result<StreamEvent, HarnessError>>,
    luna_session_id: String,
    prompt_req_id: Option<u64>,
    pending_hashes: Vec<u64>,
    reply_buf: String,
}

fn cli_err(driver: HeadlessDriver, message: impl Into<String>) -> HarnessError {
    HarnessError::ProviderError {
        provider: driver.provider_id().to_string(),
        message: message.into(),
    }
}

type PendingRpcMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, HarnessError>>>>>;

pub struct WarmSession {
    driver: HeadlessDriver,
    alive: Arc<AtomicBool>,
    next_id: AtomicU64,
    stdin_tx: mpsc::UnboundedSender<String>,
    pending_rpc: PendingRpcMap,
    active_turn: Arc<Mutex<Option<ActiveTurn>>>,
    remote_session_id: Arc<Mutex<Option<String>>>,
    current_model: Arc<Mutex<Option<String>>>,
    turn_lock: AsyncMutex<()>,
    child: AsyncMutex<Option<Child>>,
}

impl WarmSession {
    pub async fn spawn(
        driver: HeadlessDriver,
        binary: &Path,
        cwd: &Path,
        model: Option<&str>,
        effort: Option<&str>,
        resume_id: Option<&str>,
    ) -> Result<Self, HarnessError> {
        let mut cmd = build_command(driver, binary, model, effort);
        cmd.current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            cli_err(
                driver,
                format!(
                    "failed to launch {} ({}): {e}",
                    driver.display_name(),
                    binary.display()
                ),
            )
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| cli_err(driver, "headless CLI missing stdin pipe"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| cli_err(driver, "headless CLI missing stdout pipe"))?;
        let stderr = child.stderr.take();

        let alive = Arc::new(AtomicBool::new(true));
        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        let pending_rpc: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let active_turn: Arc<Mutex<Option<ActiveTurn>>> = Arc::new(Mutex::new(None));
        let remote_session_id: Arc<Mutex<Option<String>>> =
            Arc::new(Mutex::new(resume_id.map(String::from)));

        // Writer task
        let alive_w = alive.clone();
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = stdin_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    alive_w.store(false, Ordering::SeqCst);
                    break;
                }
            }
        });

        // Stderr drain (logged for diagnostics)
        if let Some(err_stream) = stderr {
            let dname = driver.provider_id();
            tokio::spawn(async move {
                let mut reader = BufReader::new(err_stream).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if !line.trim().is_empty() {
                        tracing::debug!(driver = dname, stderr = %line, "headless CLI stderr");
                    }
                }
            });
        }

        // Stdout reader task
        let alive_r = alive.clone();
        let rpc_r = pending_rpc.clone();
        let turn_r = active_turn.clone();
        let remote_r = remote_session_id.clone();
        let stdin_r = stdin_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                match parse_inbound_line(driver, &line) {
                    InboundFrame::Event(ev) => {
                        if let Some(active) =
                            turn_r.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                        {
                            if let StreamEvent::ContentDelta(ref text) = ev {
                                active.reply_buf.push_str(text);
                            }
                            let _ = active.tx.send(Ok(ev));
                        }
                    }
                    InboundFrame::PermissionRequest(req) => {
                        // Never block the stdout reader while Luna's approval modal is open.
                        let stdin_p = stdin_r.clone();
                        tokio::spawn(async move {
                            let decision = request_host_permission(req.clone()).await;
                            let resp = build_permission_response(&req, decision);
                            let _ = stdin_p.send(resp.to_string());
                        });
                    }
                    InboundFrame::Response { id, result, error } => {
                        let waiter = rpc_r.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        if let Some(tx) = waiter {
                            if let Some(err) = error {
                                let _ = tx.send(Err(cli_err(
                                    driver,
                                    format!("{} RPC error: {err}", driver.display_name()),
                                )));
                            } else {
                                let _ = tx.send(Ok(result.unwrap_or(Value::Null)));
                            }
                        } else {
                            // If this response completed an active `session/prompt` RPC, close the turn stream.
                            let mut guard = turn_r.lock().unwrap_or_else(|e| e.into_inner());
                            if guard.as_ref().and_then(|t| t.prompt_req_id) == Some(id) {
                                if let Some(turn) = guard.take() {
                                    if let Some(err) = error {
                                        let _ = turn.tx.send(Err(cli_err(
                                            driver,
                                            format!("{} error: {err}", driver.display_name()),
                                        )));
                                    } else {
                                        WarmPool::global().commit_synced_context(
                                            driver,
                                            &turn.luna_session_id,
                                            turn.pending_hashes,
                                            &turn.reply_buf,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    InboundFrame::TurnDone {
                        remote_session_id: sid,
                    } => {
                        let finished = turn_r.lock().unwrap_or_else(|e| e.into_inner()).take();
                        if let Some(turn) = finished {
                            if let Some(s) = sid {
                                *remote_r.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(s.clone());
                                WarmPool::global().record_remote_session_id(
                                    driver,
                                    &turn.luna_session_id,
                                    s,
                                );
                            }
                            WarmPool::global().commit_synced_context(
                                driver,
                                &turn.luna_session_id,
                                turn.pending_hashes,
                                &turn.reply_buf,
                            );
                        } else if let Some(s) = sid {
                            *remote_r.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
                        }
                    }
                    InboundFrame::Ignore => {}
                }
            }
            alive_r.store(false, Ordering::SeqCst);
            let mut waiting = rpc_r.lock().unwrap_or_else(|e| e.into_inner());
            for (_, tx) in waiting.drain() {
                let _ = tx.send(Err(cli_err(
                    driver,
                    format!("{} process exited", driver.display_name()),
                )));
            }
            let _ = turn_r.lock().unwrap_or_else(|e| e.into_inner()).take();
        });

        let session = Self {
            driver,
            alive,
            next_id: AtomicU64::new(1),
            stdin_tx,
            pending_rpc,
            active_turn,
            remote_session_id,
            current_model: Arc::new(Mutex::new(None)),
            turn_lock: AsyncMutex::new(()),
            child: AsyncMutex::new(Some(child)),
        };

        // Perform handshake during warm-up so the first prompt executes immediately.
        if matches!(driver, HeadlessDriver::Agy | HeadlessDriver::Codex) {
            let init_id = session.next_id.fetch_add(1, Ordering::SeqCst);
            let init_frame = build_initialize_frame(driver, init_id);
            let _ = session.rpc_call(init_id, init_frame).await?;
        }
        if driver == HeadlessDriver::Agy {
            let new_id = session.next_id.fetch_add(1, Ordering::SeqCst);
            let cwd_str = cwd.to_string_lossy().to_string();
            let frame = if let Some(rid) = resume_id {
                json!({
                    "jsonrpc": "2.0",
                    "id": new_id,
                    "method": "session/load",
                    "params": { "sessionId": rid, "cwd": cwd_str, "mcpServers": [] }
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": new_id,
                    "method": "session/new",
                    "params": { "cwd": cwd_str, "mcpServers": [] }
                })
            };
            if let Ok(res) = session.rpc_call(new_id, frame).await {
                if let Some(sid) = res.get("sessionId").and_then(Value::as_str) {
                    *session
                        .remote_session_id
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(sid.to_string());
                }
                if let Some(cur) = res
                    .get("models")
                    .and_then(|m| m.get("currentModelId"))
                    .and_then(Value::as_str)
                {
                    *session
                        .current_model
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(cur.to_string());
                }
                if let Some(arr) = res
                    .get("models")
                    .and_then(|m| m.get("availableModels"))
                    .and_then(Value::as_array)
                {
                    let ids: Vec<String> = arr
                        .iter()
                        .filter_map(|item| item.get("modelId").and_then(Value::as_str))
                        .map(String::from)
                        .collect();
                    WarmPool::global().record_discovered_models(HeadlessDriver::Agy, ids);
                }
            }
        } else if driver == HeadlessDriver::Codex {
            let tid = session.next_id.fetch_add(1, Ordering::SeqCst);
            let cwd_str = cwd.to_string_lossy().to_string();
            let frame = if let Some(rid) = resume_id {
                json!({
                    "jsonrpc": "2.0",
                    "id": tid,
                    "method": "thread/resume",
                    "params": { "threadId": rid }
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": tid,
                    "method": "thread/start",
                    "params": { "cwd": cwd_str, "model": model }
                })
            };
            if let Ok(res) = session.rpc_call(tid, frame).await {
                if let Some(sid) = res
                    .get("thread")
                    .and_then(|t| t.get("id"))
                    .or_else(|| res.get("threadId"))
                    .and_then(Value::as_str)
                {
                    *session
                        .remote_session_id
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(sid.to_string());
                }
            }
        }

        Ok(session)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn rpc_call(&self, id: u64, frame: Value) -> Result<Value, HarnessError> {
        let (tx, rx) = oneshot::channel();
        self.pending_rpc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        self.stdin_tx
            .send(frame.to_string())
            .map_err(|_| cli_err(self.driver, "headless CLI stdin closed"))?;
        tokio::time::timeout(std::time::Duration::from_secs(30), rx)
            .await
            .map_err(|_| {
                cli_err(
                    self.driver,
                    format!(
                        "{} timed out waiting for handshake",
                        self.driver.display_name()
                    ),
                )
            })?
            .map_err(|_| cli_err(self.driver, "headless CLI RPC channel dropped"))?
    }

    pub async fn send_turn(
        &self,
        prompt: String,
        pending_hashes: Vec<u64>,
        model: Option<String>,
        _effort: Option<String>,
        luna_session_id: String,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let _guard = self.turn_lock.lock().await;
        let (tx, rx) = mpsc::unbounded_channel();
        let remote_id = self
            .remote_session_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        let (frame, prompt_req_id) = match self.driver {
            HeadlessDriver::Agy => {
                let sid = remote_id.unwrap_or_else(|| luna_session_id.clone());
                if let Some(ref target_model) = model {
                    let needs_switch = self
                        .current_model
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_deref()
                        != Some(target_model.as_str());
                    if needs_switch && !target_model.trim().is_empty() {
                        let sm_id = self.next_id.fetch_add(1, Ordering::SeqCst);
                        let sm_frame = json!({
                            "jsonrpc": "2.0",
                            "id": sm_id,
                            "method": "session/set_model",
                            "params": {
                                "sessionId": sid,
                                "modelId": target_model
                            }
                        });
                        if self.rpc_call(sm_id, sm_frame).await.is_ok() {
                            *self.current_model.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(target_model.clone());
                        }
                    }
                }
                let id = self.next_id.fetch_add(1, Ordering::SeqCst);
                let f = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/prompt",
                    "params": {
                        "sessionId": sid,
                        "prompt": [{ "type": "text", "text": prompt }]
                    }
                });
                (f, Some(id))
            }
            HeadlessDriver::Codex => {
                let id = self.next_id.fetch_add(1, Ordering::SeqCst);
                let sid = remote_id.unwrap_or_else(|| luna_session_id.clone());
                let mut params = json!({
                    "threadId": sid,
                    "input": [{ "type": "text", "text": prompt }]
                });
                if let Some(m) = model {
                    params["model"] = json!(m);
                }
                let f = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "turn/start",
                    "params": params
                });
                (f, None)
            }
            HeadlessDriver::Claude => {
                let f = json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": prompt
                    }
                });
                (f, None)
            }
        };

        *self.active_turn.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveTurn {
            tx,
            luna_session_id,
            prompt_req_id,
            pending_hashes,
            reply_buf: String::new(),
        });

        self.stdin_tx
            .send(frame.to_string())
            .map_err(|_| cli_err(self.driver, "headless CLI stdin closed"))?;

        Ok(unfold(
            rx,
            |mut r| async move { r.recv().await.map(|item| (item, r)) },
        )
        .boxed())
    }

    pub async fn shutdown(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
        }
    }
}

fn build_command(
    driver: HeadlessDriver,
    binary: &Path,
    model: Option<&str>,
    effort: Option<&str>,
) -> Command {
    let ext = binary
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut cmd = if cfg!(windows) && ext == "ps1" {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
        c.arg(binary);
        c
    } else if cfg!(windows) && (ext == "cmd" || ext == "bat") {
        let mut c = Command::new("cmd");
        c.arg("/C");
        c.arg(binary);
        c
    } else {
        Command::new(binary)
    };

    #[cfg(windows)]
    {
        // Win32 creation flag: suppress the visible console window Windows would
        // otherwise allocate for the child when Luna has no console of its own.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    match driver {
        HeadlessDriver::Agy => {
            cmd.args(["acp", "--stdio"]);
        }
        HeadlessDriver::Claude => {
            cmd.args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-prompt-tool",
                "stdio",
            ]);
            if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
                cmd.args(["--model", m]);
            }
            if let Some(e) = effort.filter(|s| !s.trim().is_empty()) {
                cmd.args(["--effort", e]);
            }
        }
        HeadlessDriver::Codex => {
            cmd.arg("app-server");
        }
    }

    cmd
}
