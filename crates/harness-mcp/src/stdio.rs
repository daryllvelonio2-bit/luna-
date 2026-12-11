use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::{timeout, Duration};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::types::{JsonRpcRequest, JsonRpcResponse, McpToolInfo};
use harness_core::HarnessError;

/// Largest single line read from a server. A server that never sends `\n` must not be able
/// to grow the client's memory without bound while the read loop waits for one.
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

pub struct McpStdioClient {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    cwd: Option<PathBuf>,
    startup_timeout: Duration,
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    reader: Mutex<BufReader<ChildStdout>>,
    next_id: AtomicU64,
    call_timeout: Duration,
    io_lock: Mutex<()>,
    /// Set when the child is killed (timeout, EOF, write failure, cancellation). The next
    /// call respawns and re-initializes instead of queueing behind a dead pipe for the
    /// full call timeout forever — the previous behaviour, where one wedged server made
    /// every later call pay the whole timeout.
    dead: AtomicBool,
}

/// The stdio command for an MCP server, with its args, environment and working directory.
fn mcp_command(
    program: &str,
    args: &[&str],
    env: &BTreeMap<String, String>,
    cwd: Option<&Path>,
) -> Command {
    let mut cmd = Command::new(program);
    cmd.kill_on_drop(true);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    // `env` is layered over the inherited environment, not substituted for
    // it: a server that needs PATH or HOME still finds them.
    if !env.is_empty() {
        cmd.envs(env.iter());
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd
}

/// Spawn the server process and capture its stdio handles.
fn spawn_child_process(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: Option<&Path>,
) -> Result<(Child, ChildStdin, ChildStdout), HarnessError> {
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut cmd = mcp_command(command, &arg_refs, env, cwd);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        // npm and yarn install their shims as `.cmd`/`.bat`, which `CreateProcess` does not
        // resolve from a bare name. Retrying through the command interpreter keeps an MCP
        // server configured as `npx` working on Windows; a real `.exe` is still spawned
        // directly, so its signal and stdio behaviour is unchanged.
        #[cfg(windows)]
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut fallback = mcp_command("cmd", &["/C", command], env, cwd);
            fallback.args(&arg_refs);
            fallback.spawn().map_err(|e| {
                HarnessError::Io(format!("Failed to spawn MCP server '{}': {}", command, e))
            })?
        }
        Err(e) => {
            return Err(HarnessError::Io(format!(
                "Failed to spawn MCP server '{}': {}",
                command, e
            )))
        }
    };

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| HarnessError::Io("Failed to capture MCP stdin".to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| HarnessError::Io("Failed to capture MCP stdout".to_string()))?;
    Ok((child, stdin, stdout))
}

impl McpStdioClient {
    pub async fn spawn(
        command: &str,
        args: &[&str],
        env: &BTreeMap<String, String>,
        cwd: Option<&Path>,
        startup_timeout_secs: u64,
        call_timeout_secs: u64,
    ) -> Result<Arc<Self>, HarnessError> {
        info!(
            "Spawning MCP stdio server: '{}' with args {:?}",
            command, args
        );

        let args_owned: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (child, stdin, stdout) = spawn_child_process(command, &args_owned, env, cwd)?;

        let client = Arc::new(Self {
            command: command.to_string(),
            args: args_owned,
            env: env.clone(),
            cwd: cwd.map(Path::to_path_buf),
            startup_timeout: Duration::from_secs(startup_timeout_secs),
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            reader: Mutex::new(BufReader::new(stdout)),
            next_id: AtomicU64::new(1),
            call_timeout: Duration::from_secs(call_timeout_secs),
            io_lock: Mutex::new(()),
            dead: AtomicBool::new(false),
        });

        let init_fut = client.initialize();
        match timeout(Duration::from_secs(startup_timeout_secs), init_fut).await {
            Ok(res) => res?,
            Err(_) => {
                return Err(HarnessError::ToolExecutionFailed {
                    tool: "mcp_initialize".to_string(),
                    reason: format!(
                        "MCP server '{}' initialize timed out after {}s",
                        command, startup_timeout_secs
                    ),
                });
            }
        }
        Ok(client)
    }

    /// Kill the child and mark the client dead; the next call respawns it. Used on any
    /// transaction failure that can desync the pipe (timeout, EOF, write error, cancel,
    /// oversized line): after those, a late reply could be mistaken for the next call's.
    async fn kill_child(&self) {
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
        self.dead.store(true, Ordering::Relaxed);
    }

    /// Spawn a fresh child and re-run the handshake. Caller must hold `io_lock`.
    async fn respawn_locked(&self) -> Result<(), HarnessError> {
        let (child, stdin, stdout) =
            spawn_child_process(&self.command, &self.args, &self.env, self.cwd.as_deref())?;
        *self.child.lock().await = child;
        *self.stdin.lock().await = stdin;
        *self.reader.lock().await = BufReader::new(stdout);
        self.dead.store(false, Ordering::Relaxed);
        match timeout(self.startup_timeout, self.initialize_locked()).await {
            Ok(res) => res,
            Err(_) => {
                self.kill_child().await;
                Err(HarnessError::ToolExecutionFailed {
                    tool: "mcp_initialize".to_string(),
                    reason: format!(
                        "MCP server '{}' initialize timed out after {}s",
                        self.command,
                        self.startup_timeout.as_secs()
                    ),
                })
            }
        }
    }

    pub async fn initialize(&self) -> Result<(), HarnessError> {
        let _io_guard = self.io_lock.lock().await;
        self.initialize_locked().await
    }

    async fn initialize_locked(&self) -> Result<(), HarnessError> {
        let init_params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {
                "tools": {}
            },
            "clientInfo": {
                "name": "luna-agent-harness",
                "version": "0.1.0"
            }
        });

        debug!("Sending MCP initialize handshake");
        self.transact("initialize", Some(init_params), None).await?;
        Ok(())
    }

    async fn send_request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, HarnessError> {
        self.send_request_cancelled(method, params, None).await
    }

    async fn send_request_cancelled(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        cancel: Option<&CancellationToken>,
    ) -> Result<serde_json::Value, HarnessError> {
        // Guard the entire request-response transaction so concurrent tool calls
        // cannot interleave writes and misroute read lines.
        let _io_guard = self.io_lock.lock().await;
        if self.dead.load(Ordering::Relaxed) {
            self.respawn_locked().await?;
        }
        self.transact(method, params, cancel).await
    }

    fn timeout_error(&self, method: &str) -> HarnessError {
        HarnessError::ToolExecutionFailed {
            tool: method.to_string(),
            reason: format!(
                "MCP server '{}' timed out after {}s",
                self.command,
                self.call_timeout.as_secs()
            ),
        }
    }

    /// One request/response transaction. Caller must hold `io_lock`. Any failure that can
    /// desync the pipe kills the child and marks the client dead (see `kill_child`).
    async fn transact(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        cancel: Option<&CancellationToken>,
    ) -> Result<serde_json::Value, HarnessError> {
        if cancel.is_some_and(|t| t.is_cancelled()) {
            self.kill_child().await;
            return Err(HarnessError::ToolExecutionFailed {
                tool: method.to_string(),
                reason: format!("MCP call to '{}' cancelled", self.command),
            });
        }

        let req_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: req_id,
            method: method.to_string(),
            params,
        };

        let mut line = serde_json::to_string(&req)
            .map_err(|e| HarnessError::SerializationError(e.to_string()))?;
        line.push('\n');

        // The write is inside the call budget too: a server that stops reading its stdin
        // must not wedge `io_lock` (and every later call) forever.
        let write_result = timeout(self.call_timeout, async {
            let mut stdin = self.stdin.lock().await;
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await
        })
        .await;
        match write_result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                self.kill_child().await;
                return Err(HarnessError::Io(e.to_string()));
            }
            Err(_) => {
                self.kill_child().await;
                return Err(self.timeout_error(method));
            }
        }

        let start = tokio::time::Instant::now();
        let mut line_bytes: Vec<u8> = Vec::new();
        loop {
            if cancel.is_some_and(|t| t.is_cancelled()) {
                self.kill_child().await;
                return Err(HarnessError::ToolExecutionFailed {
                    tool: method.to_string(),
                    reason: format!("MCP call to '{}' cancelled", self.command),
                });
            }
            let remaining = self.call_timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                self.kill_child().await;
                return Err(self.timeout_error(method));
            }

            // Read one capped line via fill_buf so a newline-less flood cannot grow the
            // buffer without bound waiting for a terminator that never comes.
            let fill = {
                let mut reader = self.reader.lock().await;
                match timeout(remaining, reader.fill_buf()).await {
                    Ok(Ok(buf)) => {
                        if buf.is_empty() {
                            None
                        } else if let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                            let chunk: Vec<u8> = buf[..=pos].to_vec();
                            reader.consume(pos + 1);
                            Some(chunk)
                        } else {
                            let chunk: Vec<u8> = buf.to_vec();
                            let n = chunk.len();
                            reader.consume(n);
                            Some(chunk)
                        }
                    }
                    Ok(Err(e)) => {
                        self.kill_child().await;
                        return Err(HarnessError::Io(e.to_string()));
                    }
                    Err(_) => {
                        self.kill_child().await;
                        return Err(self.timeout_error(method));
                    }
                }
            };

            let Some(chunk) = fill else {
                self.kill_child().await;
                return Err(HarnessError::Io(
                    "MCP server closed stdout unexpectedly".to_string(),
                ));
            };
            line_bytes.extend_from_slice(&chunk);
            let complete = chunk.ends_with(b"\n");
            if line_bytes.len() > MAX_LINE_BYTES {
                self.kill_child().await;
                return Err(HarnessError::ToolExecutionFailed {
                    tool: method.to_string(),
                    reason: format!(
                        "MCP server '{}' sent a line over the {} byte cap",
                        self.command, MAX_LINE_BYTES
                    ),
                });
            }
            if !complete {
                continue;
            }

            let response_line = String::from_utf8_lossy(&line_bytes).into_owned();
            let trimmed = response_line.trim();
            line_bytes.clear();
            if trimmed.is_empty() {
                continue;
            }

            if let Ok(resp) = serde_json::from_str::<JsonRpcResponse>(trimmed) {
                if resp.id == Some(req_id) {
                    if let Some(err) = resp.error {
                        return Err(HarnessError::ToolExecutionFailed {
                            tool: method.to_string(),
                            reason: format!("MCP error {}: {}", err.code, err.message),
                        });
                    }
                    return Ok(resp.result.unwrap_or(serde_json::Value::Null));
                }
                debug!(
                    "ignoring non-matching or notification MCP message: {}",
                    trimmed
                );
            } else {
                debug!("ignoring unparseable MCP stdout line: {}", trimmed);
            }
        }
    }

    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, HarnessError> {
        let res = self.send_request("tools/list", None).await?;
        let tools_val = res.get("tools").and_then(|t| t.as_array()).ok_or_else(|| {
            HarnessError::SerializationError("Invalid tools/list result".to_string())
        })?;

        let mut tools = Vec::new();
        for t in tools_val {
            let tool: McpToolInfo = serde_json::from_value(t.clone())
                .map_err(|e| HarnessError::SerializationError(e.to_string()))?;
            tools.push(tool);
        }
        Ok(tools)
    }

    pub async fn call_tool(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, HarnessError> {
        self.call_tool_cancelled(name, arguments, None).await
    }

    pub async fn call_tool_cancelled(
        &self,
        name: &str,
        arguments: &serde_json::Value,
        cancel: Option<&CancellationToken>,
    ) -> Result<String, HarnessError> {
        let params = json!({
            "name": name,
            "arguments": arguments,
        });

        let res = self
            .send_request_cancelled("tools/call", Some(params), cancel)
            .await?;

        // Extract content array or text
        if let Some(content) = res.get("content").and_then(|c| c.as_array()) {
            let mut parts = Vec::new();
            for item in content {
                if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                    parts.push(text);
                }
            }
            Ok(parts.join("\n"))
        } else {
            Ok(serde_json::to_string_pretty(&res).unwrap_or_default())
        }
    }
}
