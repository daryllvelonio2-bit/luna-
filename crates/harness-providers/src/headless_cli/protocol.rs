//! Pure protocol framing & parsing for all three documented headless stdio protocols:
//! - `agy acp --stdio` (Agent Client Protocol JSON-RPC 2.0)
//! - `claude -p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool stdio`
//! - `codex app-server` (JSON-RPC 2.0)

use harness_core::StreamEvent;
use serde_json::{json, Value};

use super::HeadlessDriver;

/// One permission prompt received from a headless CLI asking Luna to allow/deny a tool call.
#[derive(Debug, Clone)]
pub struct CliPermissionRequest {
    pub driver: HeadlessDriver,
    pub request_id: Value,
    pub tool_name: String,
    pub title: String,
    pub arguments: Value,
    pub raw_options: Vec<String>,
}

/// Host decision sent back over stdio to the waiting CLI process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliPermissionDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

/// Parsed inbound message from one line of CLI stdout.
#[derive(Debug, Clone)]
pub enum InboundFrame {
    /// Text / reasoning / tool progress mapped straight to Luna's `StreamEvent`.
    Event(StreamEvent),
    /// Bidirectional permission request Luna must answer before the CLI runs the tool.
    PermissionRequest(CliPermissionRequest),
    /// JSON-RPC response matching one of our outbound requests (`id`).
    Response {
        id: u64,
        result: Option<Value>,
        error: Option<Value>,
    },
    /// Active turn completed cleanly.
    TurnDone { remote_session_id: Option<String> },
    /// Non-fatal informational or ignored frame.
    Ignore,
}

/// Build an outbound JSON-RPC 2.0 `initialize` frame for `agy acp` or `codex app-server`.
pub fn build_initialize_frame(driver: HeadlessDriver, req_id: u64) -> Value {
    match driver {
        HeadlessDriver::Agy => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": { "name": "luna", "version": env!("CARGO_PKG_VERSION") },
                "clientCapabilities": {}
            }
        }),
        HeadlessDriver::Codex => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "initialize",
            "params": {
                "clientInfo": { "name": "luna", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        HeadlessDriver::Claude => Value::Null,
    }
}

/// Build a JSON-RPC permission response answering [`CliPermissionRequest`].
pub fn build_permission_response(
    req: &CliPermissionRequest,
    decision: CliPermissionDecision,
) -> Value {
    match req.driver {
        HeadlessDriver::Agy => {
            let outcome = match decision {
                CliPermissionDecision::AllowOnce => {
                    let opt = req
                        .raw_options
                        .iter()
                        .find(|o| o.contains("allow_once") || o.contains("allow"))
                        .cloned()
                        .unwrap_or_else(|| "allow_once".to_string());
                    json!({ "outcome": "selected", "optionId": opt })
                }
                CliPermissionDecision::AllowAlways => {
                    let opt = req
                        .raw_options
                        .iter()
                        .find(|o| o.contains("allow_always") || o.contains("always"))
                        .cloned()
                        .unwrap_or_else(|| "allow_always".to_string());
                    json!({ "outcome": "selected", "optionId": opt })
                }
                CliPermissionDecision::Deny => {
                    json!({ "outcome": "cancelled" })
                }
            };
            json!({
                "jsonrpc": "2.0",
                "id": req.request_id,
                "result": { "outcome": outcome }
            })
        }
        HeadlessDriver::Codex => {
            let verdict = match decision {
                CliPermissionDecision::AllowOnce => "accept",
                CliPermissionDecision::AllowAlways => "acceptForSession",
                CliPermissionDecision::Deny => "decline",
            };
            json!({
                "jsonrpc": "2.0",
                "id": req.request_id,
                "result": { "decision": verdict }
            })
        }
        HeadlessDriver::Claude => {
            let body = match decision {
                CliPermissionDecision::AllowOnce | CliPermissionDecision::AllowAlways => {
                    json!({
                        "behavior": "allow",
                        "updatedInput": req.arguments
                    })
                }
                CliPermissionDecision::Deny => {
                    json!({
                        "behavior": "deny",
                        "message": "Denied by Luna approval policy"
                    })
                }
            };
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": req.request_id,
                    "response": body
                }
            })
        }
    }
}

/// Parse one stdout JSON line from `driver`.
pub fn parse_inbound_line(driver: HeadlessDriver, line: &str) -> InboundFrame {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return InboundFrame::Ignore;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return InboundFrame::Ignore;
    };
    match driver {
        HeadlessDriver::Agy => parse_agy_acp(&val),
        HeadlessDriver::Codex => parse_codex_app(&val),
        HeadlessDriver::Claude => parse_claude_stream(&val),
    }
}

fn parse_agy_acp(val: &Value) -> InboundFrame {
    let method = val.get("method").and_then(Value::as_str);
    if method == Some("session/request_permission") {
        let params = val.get("params").unwrap_or(&Value::Null);
        let tc = params.get("toolCall").unwrap_or(&Value::Null);
        let tool_name = tc
            .get("kind")
            .or_else(|| tc.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let title = tc
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&tool_name)
            .to_string();
        let arguments = tc.get("rawInput").cloned().unwrap_or(Value::Null);
        let raw_options = params
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|o| o.get("optionId").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        return InboundFrame::PermissionRequest(CliPermissionRequest {
            driver: HeadlessDriver::Agy,
            request_id: val.get("id").cloned().unwrap_or(Value::Null),
            tool_name,
            title,
            arguments,
            raw_options,
        });
    }

    if method == Some("session/update") {
        let update = val
            .get("params")
            .and_then(|p| p.get("update"))
            .unwrap_or(&Value::Null);
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        match kind {
            Some("agent_message_chunk") => {
                if let Some(text) = update
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(Value::as_str)
                {
                    return InboundFrame::Event(StreamEvent::ContentDelta(text.to_string()));
                }
            }
            Some("agent_thought_chunk") => {
                if let Some(text) = update
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(Value::as_str)
                {
                    return InboundFrame::Event(StreamEvent::ReasoningDelta(text.to_string()));
                }
            }
            Some("tool_call") => {
                let name = update
                    .get("title")
                    .or_else(|| update.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let arguments = update.get("rawInput").cloned().unwrap_or(json!({}));
                return InboundFrame::Event(StreamEvent::ToolExecuting { name, arguments });
            }
            Some("tool_call_update") => {
                let status = update.get("status").and_then(Value::as_str).unwrap_or("");
                if matches!(status, "completed" | "failed") {
                    let name = update
                        .get("title")
                        .or_else(|| update.get("toolCallId"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let output = update
                        .get("content")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(|c| c.get("content"))
                        .and_then(|c| c.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    return InboundFrame::Event(StreamEvent::ToolExecuted {
                        name,
                        output,
                        is_error: status == "failed",
                    });
                }
            }
            _ => {}
        }
        return InboundFrame::Ignore;
    }

    if let Some(id) = val.get("id").and_then(Value::as_u64) {
        return InboundFrame::Response {
            id,
            result: val.get("result").cloned(),
            error: val.get("error").cloned(),
        };
    }

    InboundFrame::Ignore
}

fn parse_codex_app(val: &Value) -> InboundFrame {
    let method = val.get("method").and_then(Value::as_str);
    if matches!(
        method,
        Some("item/commandExecution/requestApproval" | "item/fileChange/requestApproval")
    ) {
        let params = val.get("params").unwrap_or(&Value::Null);
        let is_cmd = method == Some("item/commandExecution/requestApproval");
        let tool_name = if is_cmd { "terminal" } else { "edit_file" }.to_string();
        let title = params
            .get("reason")
            .or_else(|| params.get("command"))
            .and_then(Value::as_str)
            .unwrap_or(&tool_name)
            .to_string();
        return InboundFrame::PermissionRequest(CliPermissionRequest {
            driver: HeadlessDriver::Codex,
            request_id: val.get("id").cloned().unwrap_or(Value::Null),
            tool_name,
            title,
            arguments: params.clone(),
            raw_options: vec!["accept".into(), "acceptForSession".into(), "decline".into()],
        });
    }

    match method {
        Some("item/agentMessage/delta") => {
            if let Some(delta) = val
                .get("params")
                .and_then(|p| p.get("delta"))
                .and_then(Value::as_str)
            {
                return InboundFrame::Event(StreamEvent::ContentDelta(delta.to_string()));
            }
        }
        Some("item/reasoning/summaryTextDelta") => {
            if let Some(delta) = val
                .get("params")
                .and_then(|p| p.get("delta"))
                .and_then(Value::as_str)
            {
                return InboundFrame::Event(StreamEvent::ReasoningDelta(delta.to_string()));
            }
        }
        Some("turn/completed") => {
            let sid = val
                .get("params")
                .and_then(|p| p.get("threadId"))
                .and_then(Value::as_str)
                .map(String::from);
            return InboundFrame::TurnDone {
                remote_session_id: sid,
            };
        }
        _ => {}
    }

    if let Some(id) = val.get("id").and_then(Value::as_u64) {
        return InboundFrame::Response {
            id,
            result: val.get("result").cloned(),
            error: val.get("error").cloned(),
        };
    }

    InboundFrame::Ignore
}

fn parse_claude_stream(val: &Value) -> InboundFrame {
    let kind = val.get("type").and_then(Value::as_str);
    match kind {
        Some("control_request") => {
            let req = val.get("request").unwrap_or(&Value::Null);
            if req.get("subtype").and_then(Value::as_str) == Some("can_use_tool") {
                let tool_name = req
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let arguments = req.get("input").cloned().unwrap_or(json!({}));
                return InboundFrame::PermissionRequest(CliPermissionRequest {
                    driver: HeadlessDriver::Claude,
                    request_id: val.get("request_id").cloned().unwrap_or(Value::Null),
                    title: tool_name.clone(),
                    tool_name,
                    arguments,
                    raw_options: vec!["allow".into(), "deny".into()],
                });
            }
        }
        Some("stream_event") => {
            let delta = val.get("event").and_then(|e| e.get("delta"));
            if let Some(d) = delta {
                if let Some(text) = d.get("text").and_then(Value::as_str) {
                    return InboundFrame::Event(StreamEvent::ContentDelta(text.to_string()));
                }
                if let Some(thinking) = d.get("thinking").and_then(Value::as_str) {
                    return InboundFrame::Event(StreamEvent::ReasoningDelta(thinking.to_string()));
                }
            }
        }
        Some("assistant") => {
            if let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            {
                for b in blocks {
                    if b.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(t) = b.get("text").and_then(Value::as_str) {
                            return InboundFrame::Event(StreamEvent::ContentDelta(t.to_string()));
                        }
                    }
                    if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                        let name = b
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let arguments = b.get("input").cloned().unwrap_or(json!({}));
                        return InboundFrame::Event(StreamEvent::ToolExecuting { name, arguments });
                    }
                }
            }
        }
        Some("result") => {
            let sid = val
                .get("session_id")
                .and_then(Value::as_str)
                .map(String::from);
            return InboundFrame::TurnDone {
                remote_session_id: sid,
            };
        }
        _ => {}
    }
    InboundFrame::Ignore
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_acp_message_and_permission_request() {
        let msg = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"hello"}}}}"#;
        match parse_inbound_line(HeadlessDriver::Agy, msg) {
            InboundFrame::Event(StreamEvent::ContentDelta(t)) => assert_eq!(t, "hello"),
            other => panic!("unexpected: {other:?}"),
        }

        let perm = r#"{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"toolCall":{"kind":"terminal","title":"Run ls","rawInput":{"command":"ls"}},"options":[{"optionId":"allow_once"},{"optionId":"reject_once"}]}}"#;
        match parse_inbound_line(HeadlessDriver::Agy, perm) {
            InboundFrame::PermissionRequest(req) => {
                assert_eq!(req.tool_name, "terminal");
                let resp = build_permission_response(&req, CliPermissionDecision::AllowOnce);
                assert_eq!(resp["id"], 7);
                assert_eq!(resp["result"]["outcome"]["optionId"], "allow_once");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_codex_app_server_delta_and_approval() {
        let delta =
            r#"{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"delta":"ok!"}}"#;
        match parse_inbound_line(HeadlessDriver::Codex, delta) {
            InboundFrame::Event(StreamEvent::ContentDelta(t)) => assert_eq!(t, "ok!"),
            other => panic!("unexpected: {other:?}"),
        }

        let approval = r#"{"jsonrpc":"2.0","id":3,"method":"item/commandExecution/requestApproval","params":{"command":"rm -rf tmp","reason":"clean up"}}"#;
        match parse_inbound_line(HeadlessDriver::Codex, approval) {
            InboundFrame::PermissionRequest(req) => {
                assert_eq!(req.tool_name, "terminal");
                let resp = build_permission_response(&req, CliPermissionDecision::Deny);
                assert_eq!(resp["result"]["decision"], "decline");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_claude_control_request_and_response() {
        let req_line = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"git status"}}}"#;
        match parse_inbound_line(HeadlessDriver::Claude, req_line) {
            InboundFrame::PermissionRequest(req) => {
                assert_eq!(req.tool_name, "Bash");
                let allow = build_permission_response(&req, CliPermissionDecision::AllowOnce);
                assert_eq!(allow["response"]["response"]["behavior"], "allow");
                let deny = build_permission_response(&req, CliPermissionDecision::Deny);
                assert_eq!(deny["response"]["response"]["behavior"], "deny");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}
