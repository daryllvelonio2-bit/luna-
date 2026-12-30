//! Pure-Rust stdio Language Server Protocol (LSP) client using `Content-Length` framing.
//!
//! Spawns one language server lazily per `(server_command, workspace_root)`, keeps an in-memory
//! version map for `didOpen`/`didChange`, caches pushed `textDocument/publishDiagnostics`
//! notifications, and routes JSON-RPC responses to waiting callers by request `id`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex, Notify};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use url::Url;

use crate::error::HarnessError;

/// Largest single LSP payload accepted to prevent a misbehaving server from exhausting memory.
const MAX_LSP_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// Maximum time allowed for the LSP `initialize` handshake.
const LSP_INITIALIZE_TIMEOUT_SECS: u64 = 20;

/// One normalized diagnostic entry returned by either an LSP server or the structural fallback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiagnosticItem {
    /// 1-indexed line number.
    pub line: usize,
    /// 1-indexed column number.
    pub character: usize,
    pub severity: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

type PendingRequests = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;
type DiagnosticsCache = Arc<Mutex<HashMap<String, (u64, Vec<DiagnosticItem>)>>>;

pub struct LspClient {
    command: String,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    pending: PendingRequests,
    diagnostics: DiagnosticsCache,
    diagnostics_seq: Arc<AtomicU64>,
    diagnostics_notify: Arc<Notify>,
    doc_versions: Mutex<HashMap<String, (i64, String)>>,
    next_id: AtomicU64,
    request_timeout: Duration,
    shutdown: CancellationToken,
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl LspClient {
    pub async fn spawn(
        command: &str,
        args: &[String],
        workspace_root: &Path,
        request_timeout_secs: u64,
    ) -> Result<Arc<Self>, HarnessError> {
        #[cfg(windows)]
        let mut cmd = {
            // Language servers run inside the detached `luna web` daemon (no console);
            // without this flag each server spawn pops a visible console window.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let is_script = Path::new(command).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat")
            });
            let mut cmd = if is_script {
                let mut cmd = Command::new("cmd");
                cmd.arg("/C").arg(command);
                cmd
            } else {
                Command::new(command)
            };
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd
        };
        #[cfg(not(windows))]
        let mut cmd = Command::new(command);
        cmd.kill_on_drop(true)
            .args(args)
            .current_dir(workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().map_err(|e| {
            HarnessError::Io(format!("failed to spawn LSP server '{command}': {e}"))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HarnessError::Io(format!("LSP '{command}' missing stdin")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HarnessError::Io(format!("LSP '{command}' missing stdout")))?;

        let pending: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: DiagnosticsCache = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics_seq = Arc::new(AtomicU64::new(0));
        let diagnostics_notify = Arc::new(Notify::new());
        let shutdown = CancellationToken::new();

        {
            let pending = pending.clone();
            let diagnostics = diagnostics.clone();
            let diag_seq = diagnostics_seq.clone();
            let notify = diagnostics_notify.clone();
            let shutdown = shutdown.clone();
            let server_name = command.to_string();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => break,
                        msg = read_lsp_message(&mut reader) => {
                            let Ok(Some(val)) = msg else {
                                break;
                            };
                            if let Some(id) = val.get("id").and_then(Value::as_u64) {
                                // Only treat messages without `method` as responses (ignore server->client requests).
                                if val.get("method").is_none() {
                                    if let Some(tx) = pending.lock().await.remove(&id) {
                                        let _ = tx.send(val);
                                    }
                                    continue;
                                }
                            }
                            if val.get("method").and_then(Value::as_str)
                                == Some("textDocument/publishDiagnostics")
                            {
                                if let Some(params) = val.get("params") {
                                    if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                                        let parsed = params
                                            .get("diagnostics")
                                            .and_then(Value::as_array)
                                            .map(|arr| parse_lsp_diagnostics(arr))
                                            .unwrap_or_default();
                                        let seq = diag_seq.fetch_add(1, Ordering::SeqCst) + 1;
                                        diagnostics.lock().await.insert(uri.to_string(), (seq, parsed));
                                        notify.notify_waiters();
                                    }
                                }
                            } else {
                                debug!("ignoring LSP notification from '{server_name}'");
                            }
                        }
                    }
                }
                pending.lock().await.clear();
            });
        }

        let client = Arc::new(Self {
            command: command.to_string(),
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            pending,
            diagnostics,
            diagnostics_seq,
            diagnostics_notify,
            doc_versions: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            request_timeout: Duration::from_secs(request_timeout_secs.max(1)),
            shutdown,
        });

        client.initialize(workspace_root).await?;
        Ok(client)
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    async fn initialize(&self, workspace_root: &Path) -> Result<(), HarnessError> {
        let root_uri = path_to_uri(workspace_root)?;
        let params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "capabilities": {
                "textDocument": {
                    "synchronization": {
                        "didSave": true,
                        "dynamicRegistration": false
                    },
                    "definition": { "linkSupport": false },
                    "references": {},
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                    "publishDiagnostics": {}
                },
                "workspace": {
                    "symbol": {}
                }
            },
            "workspaceFolders": [{
                "uri": root_uri,
                "name": workspace_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("workspace")
            }]
        });
        let init_timeout = Duration::from_secs(LSP_INITIALIZE_TIMEOUT_SECS);
        timeout(init_timeout, self.request("initialize", params, None))
            .await
            .map_err(|_| HarnessError::ToolExecutionFailed {
                tool: "lsp".to_string(),
                reason: format!(
                    "LSP server '{}' initialize timed out after {LSP_INITIALIZE_TIMEOUT_SECS}s",
                    self.command
                ),
            })??;
        self.notify("initialized", json!({})).await?;
        Ok(())
    }

    async fn send_payload(&self, payload: &Value) -> Result<(), HarnessError> {
        let body = serde_json::to_vec(payload)
            .map_err(|e| HarnessError::SerializationError(e.to_string()))?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(header.as_bytes())
            .await
            .map_err(|e| HarnessError::Io(format!("LSP write header failed: {e}")))?;
        stdin
            .write_all(&body)
            .await
            .map_err(|e| HarnessError::Io(format!("LSP write body failed: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| HarnessError::Io(format!("LSP flush failed: {e}")))?;
        Ok(())
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), HarnessError> {
        self.send_payload(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }))
        .await
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        cancel: Option<&CancellationToken>,
    ) -> Result<Value, HarnessError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        if let Err(e) = self
            .send_payload(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params
            }))
            .await
        {
            self.pending.lock().await.remove(&id);
            return Err(e);
        }

        let wait = match cancel {
            Some(token) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        self.pending.lock().await.remove(&id);
                        return Err(HarnessError::Cancelled);
                    }
                    r = timeout(self.request_timeout, rx) => r,
                }
            }
            None => timeout(self.request_timeout, rx).await,
        };

        let msg = match wait {
            Ok(Ok(m)) => m,
            Ok(Err(_)) => {
                return Err(HarnessError::Io(format!(
                    "LSP server '{}' closed before answering '{method}'",
                    self.command
                )));
            }
            Err(_) => {
                self.pending.lock().await.remove(&id);
                return Err(HarnessError::ToolExecutionFailed {
                    tool: "lsp".to_string(),
                    reason: format!(
                        "LSP server '{}' timed out on '{method}' after {}s",
                        self.command,
                        self.request_timeout.as_secs()
                    ),
                });
            }
        };

        if let Some(err) = msg.get("error") {
            let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("LSP error");
            return Err(HarnessError::ToolExecutionFailed {
                tool: "lsp".to_string(),
                reason: format!("LSP error {code}: {message}"),
            });
        }

        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Ensure the document is opened or updated in the language server.
    /// Returns `(uri, changed_or_opened, diagnostics_seq_before_send)`.
    pub async fn sync_document_tracked(
        &self,
        path: &Path,
        language_id: &str,
        text: &str,
    ) -> Result<(String, bool, u64), HarnessError> {
        let uri = path_to_uri(path)?;
        let before_seq = self.diagnostics_seq.load(Ordering::SeqCst);
        let mut versions = self.doc_versions.lock().await;
        if let Some((ver, last_text)) = versions.get_mut(&uri) {
            if last_text == text {
                return Ok((uri, false, before_seq));
            }
            *ver += 1;
            let next_ver = *ver;
            *last_text = text.to_string();
            drop(versions);
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": next_ver },
                    "contentChanges": [{ "text": text }]
                }),
            )
            .await?;
            self.notify(
                "textDocument/didSave",
                json!({ "textDocument": { "uri": uri } }),
            )
            .await?;
            Ok((uri, true, before_seq))
        } else {
            versions.insert(uri.clone(), (1, text.to_string()));
            drop(versions);
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id,
                        "version": 1,
                        "text": text
                    }
                }),
            )
            .await?;
            Ok((uri, true, before_seq))
        }
    }

    /// Ensure the document is opened or updated in the language server.
    pub async fn sync_document(
        &self,
        path: &Path,
        language_id: &str,
        text: &str,
    ) -> Result<String, HarnessError> {
        Ok(self.sync_document_tracked(path, language_id, text).await?.0)
    }

    /// Fetch diagnostics for `uri`, trying pull diagnostics first and falling back to waiting on
    /// pushed `publishDiagnostics` notifications newer than `after_seq` up to `wait_timeout`.
    pub async fn diagnostics_for(
        &self,
        uri: &str,
        wait_for_update: bool,
        after_seq: u64,
        wait_timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Vec<DiagnosticItem> {
        // Fast path: unchanged file with cached diagnostics already published.
        if !wait_for_update {
            if let Some((_, items)) = self.diagnostics.lock().await.get(uri) {
                return items.clone();
            }
        }

        // Prefer pull diagnostics (LSP 3.17) when the server answers cleanly.
        if let Ok(Ok(Value::Object(obj))) = timeout(
            wait_timeout,
            self.request(
                "textDocument/diagnostic",
                json!({ "textDocument": { "uri": uri } }),
                cancel,
            ),
        )
        .await
        {
            if let Some(items) = obj.get("items").and_then(Value::as_array) {
                return parse_lsp_diagnostics(items);
            }
        }

        // Wait up to `wait_timeout` for a publishDiagnostics notification newer than `after_seq`.
        let deadline = tokio::time::Instant::now() + wait_timeout;
        loop {
            let notified = self.diagnostics_notify.notified();
            if let Some((seq, items)) = self.diagnostics.lock().await.get(uri) {
                if *seq > after_seq || !wait_for_update {
                    return items.clone();
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match cancel {
                Some(token) => {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => break,
                        res = timeout(remaining, notified) => {
                            if res.is_err() {
                                break;
                            }
                        }
                    }
                }
                None => {
                    if timeout(remaining, notified).await.is_err() {
                        break;
                    }
                }
            }
        }
        self.diagnostics
            .lock()
            .await
            .get(uri)
            .map(|(_, items)| items.clone())
            .unwrap_or_default()
    }

    pub async fn shutdown(&self) {
        let _ = self.request("shutdown", Value::Null, None).await;
        let _ = self.notify("exit", Value::Null).await;
        self.shutdown.cancel();
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }
}

async fn read_lsp_message(
    reader: &mut BufReader<tokio::process::ChildStdout>,
) -> std::io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            if let Ok(len) = rest.trim().parse::<usize>() {
                content_length = Some(len);
            }
        }
    }
    let Some(len) = content_length else {
        return Ok(None);
    };
    if len > MAX_LSP_MESSAGE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("LSP message size {len} exceeds limit {MAX_LSP_MESSAGE_BYTES}"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let val = serde_json::from_slice(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(Some(val))
}

pub fn path_to_uri(path: &Path) -> Result<String, HarnessError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let abs = crate::fsutil::strip_verbatim(abs);
    Url::from_file_path(&abs)
        .map(|u| u.to_string())
        .map_err(|_| {
            HarnessError::Io(format!(
                "cannot convert path to file URI: {}",
                abs.display()
            ))
        })
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    Url::parse(uri).ok().and_then(|u| u.to_file_path().ok())
}

fn parse_lsp_diagnostics(arr: &[Value]) -> Vec<DiagnosticItem> {
    arr.iter()
        .filter_map(|item| {
            let start = item.pointer("/range/start")?;
            let line = start.get("line").and_then(Value::as_u64)? as usize + 1;
            let character = start.get("character").and_then(Value::as_u64)? as usize + 1;
            let severity = match item.get("severity").and_then(Value::as_u64).unwrap_or(1) {
                1 => "error",
                2 => "warning",
                3 => "info",
                _ => "hint",
            }
            .to_string();
            let message = item.get("message").and_then(Value::as_str)?.to_string();
            let code = item.get("code").map(|c| {
                c.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| c.to_string())
            });
            let source = item
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_string);
            Some(DiagnosticItem {
                line,
                character,
                severity,
                message,
                code,
                source,
            })
        })
        .collect()
}
