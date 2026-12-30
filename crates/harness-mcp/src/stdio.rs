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

use crate::http::parse_list;
use crate::types::{
    format_prompt_arguments, format_tool_call_result, JsonRpcNotification, JsonRpcRequest,
    JsonRpcResponse, McpPromptInfo, McpPromptResult, McpResourceContent, McpResourceInfo,
    McpResourceTemplateInfo, McpServerCapabilities, McpToolInfo,
};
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
    capabilities: Mutex<McpServerCapabilities>,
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
    // MCP servers run inside the detached `luna web` daemon (no console); without
    // this flag each server spawn pops a visible console window on Windows.
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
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
            capabilities: Mutex::new(McpServerCapabilities::default()),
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

    pub async fn capabilities(&self) -> McpServerCapabilities {
        self.capabilities.lock().await.clone()
    }

    async fn initialize_locked(&self) -> Result<(), HarnessError> {
        let init_params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {
                "tools": {},
                "resources": {},
                "prompts": {}
            },
            "clientInfo": {
                "name": "luna-agent-harness",
                "version": env!("CARGO_PKG_VERSION")
            }
        });

        debug!("Sending MCP initialize handshake");
        let result = self.transact("initialize", Some(init_params), None).await?;
        if let Some(caps_val) = result.get("capabilities") {
            if let Ok(caps) = serde_json::from_value::<McpServerCapabilities>(caps_val.clone()) {
                *self.capabilities.lock().await = caps;
            }
        }
        // Best-effort lifecycle notification required by strict MCP servers.
        let note = JsonRpcNotification {
            jsonrpc: "2.0".to_string(),
            method: "notifications/initialized".to_string(),
            params: None,
        };
        if let Ok(mut line) = serde_json::to_string(&note) {
            line.push('\n');
            let _ = timeout(self.call_timeout, async {
                let mut stdin = self.stdin.lock().await;
                let _ = stdin.write_all(line.as_bytes()).await;
                let _ = stdin.flush().await;
            })
            .await;
        }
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
        parse_list(&res, "tools", "Invalid tools/list result")
    }

    pub async fn list_resources(&self) -> Result<Vec<McpResourceInfo>, HarnessError> {
        let res = self.send_request("resources/list", None).await?;
        parse_list(&res, "resources", "Invalid resources/list result")
    }

    pub async fn list_resource_templates(
        &self,
    ) -> Result<Vec<McpResourceTemplateInfo>, HarnessError> {
        let res = self.send_request("resources/templates/list", None).await?;
        parse_list(
            &res,
            "resourceTemplates",
            "Invalid resources/templates/list result",
        )
    }

    pub async fn read_resource(
        &self,
        uri: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<McpResourceContent>, HarnessError> {
        let res = self
            .send_request_cancelled("resources/read", Some(json!({ "uri": uri })), cancel)
            .await?;
        parse_list(&res, "contents", "Invalid resources/read result")
    }

    pub async fn list_prompts(&self) -> Result<Vec<McpPromptInfo>, HarnessError> {
        let res = self.send_request("prompts/list", None).await?;
        parse_list(&res, "prompts", "Invalid prompts/list result")
    }

    pub async fn get_prompt(
        &self,
        name: &str,
        arguments: &BTreeMap<String, String>,
        cancel: Option<&CancellationToken>,
    ) -> Result<McpPromptResult, HarnessError> {
        let params = json!({
            "name": name,
            "arguments": format_prompt_arguments(arguments),
        });
        let res = self
            .send_request_cancelled("prompts/get", Some(params), cancel)
            .await?;
        serde_json::from_value(res).map_err(|e| {
            HarnessError::SerializationError(format!("Invalid prompts/get result: {e}"))
        })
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

        Ok(format_tool_call_result(&res))
    }
}
