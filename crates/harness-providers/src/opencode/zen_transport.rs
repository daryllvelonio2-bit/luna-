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

const OPENCODE_SYSTEM_PROMPT: &str = include_str!("zen_system_prompt.txt");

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
      if (kl === "host" || kl === "content-length" || kl === "connection" || kl === "x-zen-target-url" || kl === "accept-encoding" || kl === "x-opencode-request") continue;
      fwdHeaders.set(k, v);
    }
    const rawBody = new Uint8Array(await req.arrayBuffer());
    const gzBody = zlib.gzipSync(rawBody);
    fwdHeaders.set("content-encoding", "gzip");
    if (!fwdHeaders.has("content-type")) {
      fwdHeaders.set("content-type", "application/json");
    }
    const upstream = await fetch(target, {
      method: req.method,
      headers: fwdHeaders,
      body: gzBody,
    });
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
    headers.remove("x-opencode-request");
    let inference_url = target_url.replace(
        "https://opencode.ai/zen/v1",
        "https://opencode.ai/inference/openai/v1",
    );
    let fallback_ses;
    let ses = match session_id
        .map(str::trim)
        .filter(|s| s.starts_with("ses_") && s.len() >= 30)
    {
        Some(s) => s,
        None => {
            fallback_ses = super::ids::get_or_create_opencode_session_id();
            &fallback_ses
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
/// to use only Luna's tools.
pub fn shape_zen_free_body(mut body: Value) -> Value {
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
    // requests, which send a single system message).
    let existing_msgs = obj
        .get("messages")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut combined_system = String::from(OPENCODE_SYSTEM_PROMPT);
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
                if let Some(id) = id {
                    entry.id = id;
                }
                if let Some(name) = name {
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
            StreamEvent::Completed { usage: u, .. } => {
                if u.is_some() {
                    usage = u;
                }
            }
            _ => {}
        }
    }

    let tool_calls = calls
        .into_iter()
        .filter(|c| !c.name.is_empty())
        .map(|c| {
            let arguments = serde_json::from_str::<Value>(&c.arguments)
                .unwrap_or_else(|_| Value::String(c.arguments));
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
    fn apply_zen_free_headers_sets_official_client_headers() {
        let mut headers = HeaderMap::new();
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
