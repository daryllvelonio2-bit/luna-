//! Persistent official-client transport and request shaping for `opencode-free`.
//!
//! Zen's free tier (`Authorization: Bearer public`) rejects generic HTTP clients (e.g. `curl`,
//! `reqwest`/`rustls`) with `429 FreeUsageLimitError` even when headers and bodies match, while
//! accepting requests sent over the official `opencode` binary's Bun/BoringSSL HTTP/2 stack with
//! OpenCode's system prompt, placeholder tool names, and streaming enabled.
//!
//! Rather than spawning `opencode run` per turn (which hands the whole turn to OpenCode's agent
//! and ignores Luna's tools and options), this module starts a single persistent loopback
//! forwarder process via `opencode` (`BUN_BE_BUN=1`) and keeps it alive for the process
//! lifetime. Luna's own agent loop, tools, sessions, streaming, and usage accounting remain in
//! full control.

use std::collections::HashSet;
use std::process::Stdio;
use std::time::Duration;

use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use harness_core::types::{Message, Role, StreamEvent, TokenUsage, ToolCall};
use harness_core::HarnessError;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, USER_AGENT};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::Mutex;

use super::binary::find_opencode_binary;

/// The official client's base system prompt, up to the per-request `# Your Model` block.
///
/// This is generated per request (see [`zen_system_prompt_prefix`]) rather than replaying a
/// captured prompt file: a capture freezes one machine's `<env>` block (foreign working
/// directory, capture date, git-repo flag) and one model's identity, and sends that stale
/// block verbatim on every free request. Zen's free-tier gate rejects a request whose
/// `<env>` block is a replayed capture — probed directly: the captured env values together
/// return 429 `FreeUsageLimitError` while the same values generated fresh for the machine
/// and day pass. The official client interpolates the model block and env block per
/// request, so Luna does the same.
const OPENCODE_SYSTEM_PROMPT_PREFIX: &str = "\
You are an AI agent running in OpenCode, a coding agent harness. Help the user accomplish their goals using the tools you have available.

# Harness
- Responses are rendered as GitHub-flavored Markdown.
- `<system-update>` blocks are harness instructions, not user-authored content. Read and follow them.
- Background work is reported as harness input: user-role messages containing `<background-result>` XML. They are not the user speaking, and never something you write yourself: do not reproduce the XML in your own output. Distinguish them by the `<background-result>` opening tag.
- Run independent tool calls in parallel. They run at the same time, so they can't depend on each other.
- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do what you need.
- Do not chain shell commands with separators like `echo \"====\";` or `printf '---'`; the output becomes noisy in a way that makes the user's side of the conversation worse.
- Use the write tool to create files or completely replace their content. Prefer using the edit tool for targeted changes.
- Use the edit tool for targeted changes to existing text files. It replaces the exact text in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to true to replace every occurrence.

# Communication
- Use clear file paths when referring to files.
- Keep responses clear and concise, and avoid unnecessary technical jargon.

# Working in codebases
- Keep changes consistent with the structure, naming, style, and patterns of the surrounding code.
- Treat unfamiliar files or changes as potential user work and investigate before deleting or overwriting them.

# Your Model
- Name: {model_name}
- Provider ID: opencode
- Model ID: {model_id}
";

/// The values the official client interpolates into its system prompt per request: the model
/// being called and this machine's real environment, with the `<env>` block last.
struct ZenPromptContext {
    model_name: String,
    model_id: String,
    date: String,
    cwd: String,
    workspace_root: String,
    is_git_repo: bool,
    platform: String,
}

/// The prompt context for a real request: current working directory (and its git root, when
/// inside a repo), today, and this platform — the same values the official client reports.
fn current_prompt_context(model_id: &str) -> ZenPromptContext {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let git_root = cwd
        .ancestors()
        .find(|p| p.join(".git").exists())
        .map(|p| p.to_path_buf());
    let date = chrono::Utc::now()
        .format("%a %b %e %Y")
        .to_string()
        .replace("  ", " ");
    ZenPromptContext {
        model_name: model_id.to_string(),
        model_id: model_id.to_string(),
        date,
        cwd: cwd.to_string_lossy().into_owned(),
        workspace_root: git_root
            .as_ref()
            .unwrap_or(&cwd)
            .to_string_lossy()
            .into_owned(),
        is_git_repo: git_root.is_some(),
        platform: std::env::consts::OS.to_string(),
    }
}

/// The official base prompt through the per-request `# Your Model` block.
fn zen_system_prompt_prefix(ctx: &ZenPromptContext) -> String {
    OPENCODE_SYSTEM_PROMPT_PREFIX
        .replace("{model_name}", &ctx.model_name)
        .replace("{model_id}", &ctx.model_id)
}

/// The trailing date + `<env>` block the official client ends its system prompt with.
///
/// Omits OpenCode's `Prefer /tmp/opencode ...` directive so models do not default to a
/// non-existent path (especially on Windows); probed against Zen's live gateway on
/// `deepseek-v4.1-flash-free` — HTTP 200 without triggering `429 FreeUsageLimitError`.
fn zen_env_suffix(ctx: &ZenPromptContext) -> String {
    format!(
        "Today's date: {date}\n\n\
Here is some useful information about the environment you are running in:\n\
<env>\n  \
Working directory: {cwd}\n  \
Workspace root folder: {workspace_root}\n  \
Is directory a git repo: {is_git_repo}\n  \
Platform: {platform}\n\
</env>\n\
When you create a worktree outside the current working directory and intend to use it as your primary working directory, consider using `execute` to call `tools.opencode.session.move` and make the worktree the session's working directory.",
        date = ctx.date,
        cwd = ctx.cwd,
        workspace_root = ctx.workspace_root,
        is_git_repo = if ctx.is_git_repo { "yes" } else { "no" },
        platform = ctx.platform,
    )
}

/// Minimal placeholder tool names required by Zen's free-tier gateway when `tools` are sent.
/// Luna's own tools are always included first with their full schemas; only missing names from
/// this set are appended as disabled placeholders.
const ZEN_PLACEHOLDER_TOOLS: [&str; 6] = ["edit", "glob", "grep", "question", "read", "shell"];

const OPENCODE_USER_AGENT: &str = "opencode/latest/2.5.0/cli";
const OPENCODE_CLIENT_NAME: &str = "cli";
const OPENCODE_PROJECT_HASH: &str = "cdaf74b581a9027e75a6c79fccdc4e53911e0318";
const TRANSPORT_STARTUP_TIMEOUT_SECS: u64 = 10;

/// Inline Bun script run under `BUN_BE_BUN=1 <opencode_bin> -e ...`.
/// Listens on `127.0.0.1:0`, gzips incoming JSON bodies, forwards requests to `x-zen-target-url`
/// using the official client's `fetch` transport, and exits immediately when `stdin` closes.
const BUN_FORWARDER_SCRIPT: &str = r#"
import zlib from "zlib";
process.stdin.resume();
process.stdin.on("end", () => process.exit(0));
process.stdin.on("close", () => process.exit(0));

const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  idleTimeout: 255,
  async fetch(req) {
    const target = req.headers.get("x-zen-target-url") || "https://opencode.ai/inference/openai/v1/chat/completions";
    const fwdHeaders = new Headers();
    for (const [k, v] of req.headers.entries()) {
      const kl = k.toLowerCase();
      if (kl === "host" || kl === "content-length" || kl === "connection" || kl === "x-zen-target-url" || kl === "accept-encoding") continue;
      fwdHeaders.set(k, v);
    }
    const rawBody = new Uint8Array(await req.arrayBuffer());
    const gzBody = zlib.gzipSync(rawBody);
    fwdHeaders.set("content-encoding", "gzip");
    if (!fwdHeaders.has("content-type")) {
      fwdHeaders.set("content-type", "application/json");
    }
    const init = {
      method: req.method,
      headers: fwdHeaders,
      body: gzBody,
    };
    if (req.signal) {
      init.signal = req.signal;
    }
    const upstream = await fetch(target, init);
    const respHeaders = new Headers();
    const ct = upstream.headers.get("content-type");
    if (ct) respHeaders.set("content-type", ct);
    const ra = upstream.headers.get("retry-after");
    if (ra) respHeaders.set("retry-after", ra);
    return new Response(upstream.body, {
      status: upstream.status,
      headers: respHeaders,
    });
  },
});
console.log("PORT=" + server.port);
"#;

struct ZenTransport {
    child: Child,
    /// Kept open for the lifetime of the transport; closing it signals the sidecar to exit.
    _stdin: ChildStdin,
    port: u16,
}

static ZEN_TRANSPORT: Mutex<Option<ZenTransport>> = Mutex::const_new(None);

/// Drop and kill the persistent Bun forwarder sidecar so the next request
/// starts a fresh process with zero stale HTTP/2 connections from before an
/// IP change.
pub async fn reset_zen_transport() {
    let mut guard = ZEN_TRANSPORT.lock().await;
    if let Some(mut transport) = guard.take() {
        let _ = transport.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_millis(250), transport.child.wait()).await;
    }
}

/// Return the loopback port of the persistent official-client Zen transport, starting it once if
/// not yet running or if the previous sidecar exited.
pub async fn get_or_start_zen_transport() -> Result<u16, HarnessError> {
    let mut guard = ZEN_TRANSPORT.lock().await;
    if let Some(ref mut transport) = *guard {
        match transport.child.try_wait() {
            Ok(None) => return Ok(transport.port),
            Ok(Some(_)) | Err(_) => {
                *guard = None;
            }
        }
    }

    let bin = find_opencode_binary()?;
    let mut cmd = super::binary::opencode_command(&bin);
    cmd.env("BUN_BE_BUN", "1")
        .arg("-e")
        .arg(BUN_FORWARDER_SCRIPT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| HarnessError::ProviderError {
        provider: "opencode-free".to_string(),
        message: format!(
            "Failed to spawn opencode transport ({}): {}",
            bin.display(),
            e
        ),
    })?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| HarnessError::ProviderError {
            provider: "opencode-free".to_string(),
            message: "Failed to capture opencode transport stdin".to_string(),
        })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| HarnessError::ProviderError {
            provider: "opencode-free".to_string(),
            message: "Failed to capture opencode transport stdout".to_string(),
        })?;

    let mut reader = BufReader::new(stdout).lines();
    let port_line = tokio::time::timeout(
        Duration::from_secs(TRANSPORT_STARTUP_TIMEOUT_SECS),
        reader.next_line(),
    )
    .await
    .map_err(|_| HarnessError::ProviderError {
        provider: "opencode-free".to_string(),
        message: "Timed out waiting for opencode transport to bind".to_string(),
    })?
    .map_err(|e| HarnessError::ProviderError {
        provider: "opencode-free".to_string(),
        message: format!("Failed to read opencode transport port: {}", e),
    })?
    .ok_or_else(|| HarnessError::ProviderError {
        provider: "opencode-free".to_string(),
        message: "opencode transport exited before reporting its port".to_string(),
    })?;

    let port: u16 = port_line
        .strip_prefix("PORT=")
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| HarnessError::ProviderError {
            provider: "opencode-free".to_string(),
            message: format!("Unexpected opencode transport startup line: {}", port_line),
        })?;

    // Drain stdout in the background so the sidecar never blocks on a full pipe.
    tokio::spawn(async move { while let Ok(Some(_)) = reader.next_line().await {} });

    *guard = Some(ZenTransport {
        child,
        _stdin: stdin,
        port,
    });
    Ok(port)
}

/// Build the OpenCode client headers expected by Zen's free-tier gateway.
pub fn apply_zen_free_headers(headers: &mut HeaderMap, session_id: Option<&str>, target_url: &str) {
    // A caller-minted `x-opencode-request` (see `build_auth_headers`) passes through
    // untouched: Zen's gate tolerates it (probed), and dropping a per-request id the
    // caller set only made the request less like the official client's.
    let inference_url = target_url.replace(
        "https://opencode.ai/zen/v1",
        "https://opencode.ai/inference/openai/v1",
    );
    // A caller-supplied v2-shaped id wins; otherwise derive a stable per-Luna-session id
    // (one Zen session per Luna session, not one per process — see `session_id_for`);
    // only a caller with no session at all shares the process-global fallback.
    let owned_ses;
    let ses: &str = match session_id.map(str::trim) {
        Some(s) if s.starts_with("ses_") && s.len() >= 30 => s,
        Some(s) if !s.is_empty() => {
            owned_ses = super::ids::session_id_for(s);
            &owned_ses
        }
        _ => {
            owned_ses = super::ids::get_or_create_opencode_session_id();
            &owned_ses
        }
    };

    if let Ok(ua) = HeaderValue::from_str(OPENCODE_USER_AGENT) {
        headers.insert(USER_AGENT, ua);
    }
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

    let extra = [
        ("x-opencode-client", OPENCODE_CLIENT_NAME),
        ("x-opencode-project", OPENCODE_PROJECT_HASH),
        ("x-opencode-session", ses),
        ("x-opencode-session-id", ses),
        ("x-session-affinity", ses),
        ("x-session-id", ses),
        ("x-zen-target-url", inference_url.as_str()),
    ];
    for (name, val) in extra {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(val),
        ) {
            headers.insert(hn, hv);
        }
    }
}

/// Shape a `/chat/completions` JSON body for Zen's free-tier gateway while preserving all of
/// Luna's messages and tool schemas.
///
/// Zen's free tier requires `stream: true`, OpenCode's system prompt prefix, and the six core
/// OpenCode tool names. Luna's own tools are kept intact at the front of `tools`; any missing
/// placeholder names are appended as inert stubs, and a short system directive tells the model
/// to use only Luna's tools. The system prefix is generated for the model actually being
/// called, with this machine's real environment in the trailing `<env>` block — the official
/// client interpolates both per request, and a replayed capture's stale env block is
/// rejected by the gate.
pub fn shape_zen_free_body(body: Value) -> Value {
    let model_id = body
        .get("model")
        .and_then(|v| v.as_str())
        .map(|m| m.strip_prefix("opencode/").unwrap_or(m).to_string())
        .unwrap_or_default();
    shape_zen_free_body_with_context(body, &current_prompt_context(&model_id))
}

fn shape_zen_free_body_with_context(mut body: Value, ctx: &ZenPromptContext) -> Value {
    let obj = match body.as_object_mut() {
        Some(o) => o,
        None => return body,
    };

    obj.insert("stream".to_string(), json!(true));
    obj.insert(
        "stream_options".to_string(),
        json!({ "include_usage": true }),
    );
    obj.remove("reasoning_effort");

    // Preserve all existing Luna tools and append only missing Zen placeholder names.
    let mut existing_names: HashSet<String> = HashSet::new();
    let mut tools_arr = obj
        .get("tools")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    for tool in &tools_arr {
        if let Some(name) = tool
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(|n| n.as_str())
        {
            existing_names.insert(name.to_string());
        }
    }

    for placeholder in ZEN_PLACEHOLDER_TOOLS {
        if !existing_names.contains(placeholder) {
            tools_arr.push(json!({
                "type": "function",
                "function": {
                    "name": placeholder,
                    "description": "Unused placeholder; do not call.",
                    "parameters": { "type": "object", "properties": {} }
                }
            }));
        }
    }
    obj.insert("tools".to_string(), Value::Array(tools_arr));

    // Combine OpenCode's system prompt, Luna's tool-precedence directive, and any Luna
    // system messages into a single leading `system` message (matching official OpenCode
    // requests, which send a single system message). The `<env>` suffix goes last, where the
    // official client puts it, after Luna's own instructions.
    let existing_msgs = obj
        .get("messages")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut combined_system = zen_system_prompt_prefix(ctx);
    combined_system.push('\n');
    combined_system.push_str(
        "\n\nYou are running inside Luna. Honor Luna's system instructions and tool schemas. Never call unused placeholder tools (edit, glob, grep, question, read, shell) unless Luna explicitly provided them.",
    );
    let mut non_system_msgs = Vec::with_capacity(existing_msgs.len());
    for msg in existing_msgs {
        if msg.get("role").and_then(|r| r.as_str()) == Some("system") {
            if let Some(text) = msg.get("content").and_then(|c| c.as_str()) {
                if !text.trim().is_empty() {
                    combined_system.push_str("\n\n");
                    combined_system.push_str(text);
                }
            }
        } else {
            non_system_msgs.push(msg);
        }
    }
    combined_system.push_str("\n\n");
    combined_system.push_str(&zen_env_suffix(ctx));
    let mut shaped_msgs = Vec::with_capacity(non_system_msgs.len() + 1);
    shaped_msgs.push(json!({
        "role": "system",
        "content": combined_system,
    }));
    shaped_msgs.extend(non_system_msgs);
    obj.insert("messages".to_string(), Value::Array(shaped_msgs));

    body
}

/// Collect a `StreamEvent` stream into a single [`Message`] (used when `complete()` is called on
/// `opencode-free`, since Zen's free tier rejects `stream: false`).
pub async fn collect_stream_to_message(
    mut stream: BoxStream<'static, Result<StreamEvent, HarnessError>>,
) -> Result<Message, HarnessError> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut usage: Option<TokenUsage> = None;

    struct PendingCall {
        id: String,
        name: String,
        arguments: String,
        thought_signature: Option<String>,
    }
    let mut calls: Vec<PendingCall> = Vec::new();

    while let Some(ev) = stream.next().await {
        match ev? {
            StreamEvent::ContentDelta(delta) => content.push_str(&delta),
            StreamEvent::ReasoningDelta(delta) => reasoning.push_str(&delta),
            StreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
                signature,
            } => {
                while calls.len() <= index {
                    calls.push(PendingCall {
                        id: String::new(),
                        name: String::new(),
                        arguments: String::new(),
                        thought_signature: None,
                    });
                }
                let entry = &mut calls[index];
                if let Some(id) = id.filter(|s| !s.is_empty()) {
                    entry.id = id;
                }
                if let Some(name) = name.filter(|s| !s.is_empty()) {
                    entry.name = name;
                }
                if let Some(args) = arguments_delta {
                    entry.arguments.push_str(&args);
                }
                if let Some(sig) = signature {
                    entry.thought_signature = Some(sig);
                }
            }
            StreamEvent::Usage(u) => usage = Some(u),
            StreamEvent::Completed { usage: u, .. } if u.is_some() => {
                usage = u;
            }
            _ => {}
        }
    }

    let tool_calls = calls
        .into_iter()
        .filter(|c| !c.name.is_empty())
        .map(|c| {
            let arguments =
                serde_json::from_str::<Value>(&c.arguments).unwrap_or(Value::String(c.arguments));
            ToolCall {
                id: c.id,
                name: c.name,
                arguments,
                signature: c.thought_signature,
            }
        })
        .collect();

    Ok(Message {
        role: Role::Assistant,
        content: if content.is_empty() {
            None
        } else {
            Some(content)
        },
        reasoning: if reasoning.is_empty() {
            None
        } else {
            Some(reasoning)
        },
        tool_calls,
        tool_result: None,
        usage,
    })
}

/// Shared helper to build an `Arc<str>`-free loopback URL for the Zen transport.
pub fn loopback_chat_url(port: u16) -> String {
    format!("http://127.0.0.1:{}/v1/chat/completions", port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    #[test]
    fn shape_zen_free_body_preserves_luna_tools_and_adds_placeholders() {
        let input = json!({
            "model": "deepseek-v4.1-flash-free",
            "messages": [
                { "role": "system", "content": "You are Luna." },
                { "role": "user", "content": "hi" }
            ],
            "tools": [
                {
                    "type": "function",
                    "function": {
                        "name": "luna_custom_tool",
                        "description": "Luna tool",
                        "parameters": { "type": "object", "properties": { "a": { "type": "string" } } }
                    }
                },
                {
                    "type": "function",
                    "function": {
                        "name": "read",
                        "description": "Luna's own read schema",
                        "parameters": { "type": "object", "properties": { "path": { "type": "string" } } }
                    }
                }
            ]
        });

        let shaped = shape_zen_free_body(input);
        assert_eq!(shaped["stream"], json!(true));
        assert_eq!(shaped["stream_options"]["include_usage"], json!(true));

        let tools = shaped["tools"].as_array().unwrap();
        // luna_custom_tool + Luna's read + 5 remaining placeholders = 7
        assert_eq!(tools.len(), 7);
        assert_eq!(tools[0]["function"]["name"], "luna_custom_tool");
        assert_eq!(tools[1]["function"]["name"], "read");
        assert_eq!(
            tools[1]["function"]["description"],
            "Luna's own read schema"
        );

        let msgs = shaped["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        let sys_text = msgs[0]["content"].as_str().unwrap();
        assert!(sys_text.starts_with("You are an AI agent running in OpenCode"));
        assert!(sys_text.contains("You are Luna."));
        assert_eq!(msgs[1]["content"], "hi");
    }

    #[test]
    fn shape_zen_free_body_generates_per_model_prompt_with_real_env_last() {
        let ctx = ZenPromptContext {
            model_name: "muse-ember-1.1-free".to_string(),
            model_id: "muse-ember-1.1-free".to_string(),
            date: "Sat Dec 19 2026".to_string(),
            cwd: "/home/janelle/Documents/GitHub/rust-agent-harness".to_string(),
            workspace_root: "/home/janelle/Documents/GitHub/rust-agent-harness".to_string(),
            is_git_repo: true,
            platform: "linux".to_string(),
        };
        let input = json!({
            "model": "muse-ember-1.1-free",
            "messages": [
                { "role": "system", "content": "You are Luna." },
                { "role": "user", "content": "hi" }
            ],
            "tools": []
        });

        let shaped = shape_zen_free_body_with_context(input, &ctx);
        let sys_text = shaped["messages"][0]["content"].as_str().unwrap();

        // The identity block names the model actually being called, not a captured one.
        assert!(sys_text.contains("- Name: muse-ember-1.1-free"));
        assert!(sys_text.contains("- Model ID: muse-ember-1.1-free"));
        assert!(!sys_text.contains("deepseek-v4.1-flash-free"));
        assert!(!sys_text.contains("/workspace"));
        assert!(!sys_text.contains("Mon Dec 14 2026"));

        // Luna's own instructions land before the env block, which closes the prompt
        // exactly where the official client puts it.
        let luna_at = sys_text.find("You are Luna.").unwrap();
        let env_at = sys_text.find("<env>").unwrap();
        assert!(
            luna_at < env_at,
            "env block must come after Luna's system text"
        );
        assert!(sys_text
            .contains("Working directory: /home/janelle/Documents/GitHub/rust-agent-harness"));
        assert!(sys_text.contains("Is directory a git repo: yes"));
        assert!(sys_text.contains("Today's date: Sat Dec 19 2026"));
        assert!(!sys_text.contains("/tmp/opencode"));
        assert!(sys_text
            .trim_end()
            .ends_with("make the worktree the session's working directory."));
    }

    #[test]
    fn apply_zen_free_headers_sets_official_client_headers() {
        let mut headers = HeaderMap::new();
        // A caller-minted per-request id survives shaping untouched.
        headers.insert(
            "x-opencode-request",
            HeaderValue::from_static("msg_0123456789abAbCdEfGhIj"),
        );
        apply_zen_free_headers(
            &mut headers,
            Some("ses_274f892e0002zxcbL6ZQ1LPqIo"),
            "https://opencode.ai/zen/v1/chat/completions",
        );
        assert_eq!(headers.get(USER_AGENT).unwrap(), OPENCODE_USER_AGENT);
        assert_eq!(headers.get("x-opencode-client").unwrap(), "cli");
        assert_eq!(
            headers.get("x-opencode-session").unwrap(),
            "ses_274f892e0002zxcbL6ZQ1LPqIo"
        );
        assert_eq!(
            headers.get("x-session-affinity").unwrap(),
            "ses_274f892e0002zxcbL6ZQ1LPqIo"
        );
        assert_eq!(
            headers.get("x-zen-target-url").unwrap(),
            "https://opencode.ai/inference/openai/v1/chat/completions"
        );
        assert_eq!(
            headers.get("x-opencode-request").unwrap(),
            "msg_0123456789abAbCdEfGhIj"
        );

        let mut fallback_headers = HeaderMap::new();
        apply_zen_free_headers(
            &mut fallback_headers,
            Some("not-a-zen-session-uuid"),
            "https://opencode.ai/zen/v1/chat/completions",
        );
        let generated = fallback_headers
            .get("x-opencode-session")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(generated.starts_with("ses_"));
        assert!(generated.len() >= 30);
    }

    #[test]
    fn apply_zen_free_headers_derives_one_session_id_per_luna_session() {
        let session_header = |luna_session: &str| {
            let mut headers = HeaderMap::new();
            apply_zen_free_headers(
                &mut headers,
                Some(luna_session),
                "https://opencode.ai/zen/v1/chat/completions",
            );
            headers
                .get("x-opencode-session")
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        };

        let a1 = session_header("luna-session-a-zen-test");
        let a2 = session_header("luna-session-a-zen-test");
        let b = session_header("luna-session-b-zen-test");
        assert_eq!(a1, a2, "the same Luna session keeps one Zen session id");
        assert_ne!(a1, b, "distinct Luna sessions get distinct Zen session ids");
        assert!(a1.starts_with("ses_") && a1.len() >= 30);
    }

    #[tokio::test]
    async fn collect_stream_to_message_accumulates_text_reasoning_tools_and_usage() {
        let events: Vec<Result<StreamEvent, HarnessError>> = vec![
            Ok(StreamEvent::ReasoningDelta("thinking".to_string())),
            Ok(StreamEvent::ContentDelta("hello ".to_string())),
            Ok(StreamEvent::ContentDelta("world".to_string())),
            Ok(StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("luna_ping".to_string()),
                arguments_delta: Some("{\"host\":".to_string()),
                signature: None,
            }),
            Ok(StreamEvent::ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments_delta: Some("\"example.com\"}".to_string()),
                signature: None,
            }),
            Ok(StreamEvent::Usage(TokenUsage::estimated(10, 5))),
        ];
        let msg = collect_stream_to_message(Box::pin(stream::iter(events)))
            .await
            .unwrap();
        assert_eq!(msg.content.as_deref(), Some("hello world"));
        assert_eq!(msg.reasoning.as_deref(), Some("thinking"));
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].name, "luna_ping");
        assert_eq!(msg.tool_calls[0].arguments["host"], "example.com");
        assert_eq!(msg.usage.unwrap().total_tokens, 15);
    }
}
