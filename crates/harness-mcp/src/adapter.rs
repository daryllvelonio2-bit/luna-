use async_trait::async_trait;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::client::McpClient;
use crate::types::McpToolInfo;
use harness_core::{HarnessError, Tool, ToolResult};

/// One tool advertised by an MCP server, presented to the harness as a `Tool`.
///
/// Two names matter and they are not the same string. The registry name is what
/// the model sees and what the harness uses to keep two servers apart
/// (`mcp__<server>__<tool>`); the remote name is what the server itself calls the
/// tool. A `tools/call` must carry the remote name — the server has never heard
/// of the namespace — so the two are kept side by side rather than derived from
/// one another.
pub struct McpToolAdapter {
    registry_name: String,
    info: McpToolInfo,
    client: Arc<McpClient>,
}

impl McpToolAdapter {
    /// Adapter that registers under the tool's own name.
    pub fn new(info: McpToolInfo, client: Arc<McpClient>) -> Self {
        let registry_name = info.name.clone();
        Self {
            registry_name,
            info,
            client,
        }
    }

    /// Adapter registered as `registry_name`, dispatching to `info.name`.
    pub fn namespaced(
        registry_name: impl Into<String>,
        info: McpToolInfo,
        client: Arc<McpClient>,
    ) -> Self {
        Self {
            registry_name: registry_name.into(),
            info,
            client,
        }
    }

    /// The name the MCP server knows this tool by.
    pub fn remote_name(&self) -> &str {
        &self.info.name
    }
}

#[async_trait]
impl Tool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.registry_name
    }

    fn description(&self) -> &str {
        self.info.description.as_deref().unwrap_or("MCP tool")
    }

    fn parameters(&self) -> serde_json::Value {
        self.info.input_schema.clone()
    }

    /// Fail closed: only tools the server explicitly annotates with `readOnlyHint: true`
    /// bypass the human approval gate and concurrent read-only batching.
    fn is_mutating(&self) -> bool {
        self.info.is_mutating()
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        match self
            .client
            .call_tool_cancelled(&self.info.name, arguments, Some(cancel_token))
            .await
        {
            Ok(output) => Ok(ToolResult::success(call_id, output)),
            Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
        }
    }
}

/// Read-only tool exposing `resources/list` (and templates) for one MCP server.
pub struct McpListResourcesTool {
    registry_name: String,
    server_name: String,
    client: Arc<McpClient>,
}

impl McpListResourcesTool {
    pub fn new(server_name: impl Into<String>, client: Arc<McpClient>) -> Self {
        let server_name = server_name.into();
        let registry_name = format!("mcp__{server_name}__list_resources");
        Self {
            registry_name,
            server_name,
            client,
        }
    }
}

#[async_trait]
impl Tool for McpListResourcesTool {
    fn name(&self) -> &str {
        &self.registry_name
    }

    fn description(&self) -> &str {
        "List resources and resource templates exposed by this MCP server."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(
        &self,
        call_id: &str,
        _arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let resources = self.client.list_resources().await;
        let templates = self
            .client
            .list_resource_templates()
            .await
            .unwrap_or_default();
        match resources {
            Ok(list) => {
                let payload = json!({
                    "server": self.server_name,
                    "resources": list,
                    "resourceTemplates": templates,
                });
                Ok(ToolResult::success(
                    call_id,
                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                ))
            }
            Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
        }
    }
}

/// Read-only tool exposing `resources/read` for one MCP server.
pub struct McpReadResourceTool {
    registry_name: String,
    client: Arc<McpClient>,
}

impl McpReadResourceTool {
    pub fn new(server_name: impl Into<String>, client: Arc<McpClient>) -> Self {
        let registry_name = format!("mcp__{}__read_resource", server_name.into());
        Self {
            registry_name,
            client,
        }
    }
}

#[async_trait]
impl Tool for McpReadResourceTool {
    fn name(&self) -> &str {
        &self.registry_name
    }

    fn description(&self) -> &str {
        "Read the content of an MCP resource by its URI."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "uri": { "type": "string", "description": "URI of the MCP resource to read" }
            },
            "required": ["uri"]
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let Some(uri) = arguments.get("uri").and_then(|v| v.as_str()) else {
            return Ok(ToolResult::error(
                call_id,
                "Missing required argument 'uri'",
            ));
        };
        match self.client.read_resource(uri, Some(cancel_token)).await {
            Ok(contents) => {
                let text_parts: Vec<String> = contents
                    .iter()
                    .map(|c| {
                        if let Some(t) = &c.text {
                            t.clone()
                        } else if let Some(b) = &c.blob {
                            format!("[binary blob {} bytes base64 for {}]", b.len(), c.uri)
                        } else {
                            format!("[empty resource {}]", c.uri)
                        }
                    })
                    .collect();
                Ok(ToolResult::success(call_id, text_parts.join("\n\n")))
            }
            Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
        }
    }
}

/// Read-only tool exposing `prompts/list` for one MCP server.
pub struct McpListPromptsTool {
    registry_name: String,
    server_name: String,
    client: Arc<McpClient>,
}

impl McpListPromptsTool {
    pub fn new(server_name: impl Into<String>, client: Arc<McpClient>) -> Self {
        let server_name = server_name.into();
        let registry_name = format!("mcp__{server_name}__list_prompts");
        Self {
            registry_name,
            server_name,
            client,
        }
    }
}

#[async_trait]
impl Tool for McpListPromptsTool {
    fn name(&self) -> &str {
        &self.registry_name
    }

    fn description(&self) -> &str {
        "List prompt templates advertised by this MCP server."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(
        &self,
        call_id: &str,
        _arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        match self.client.list_prompts().await {
            Ok(prompts) => {
                let payload = json!({
                    "server": self.server_name,
                    "prompts": prompts,
                });
                Ok(ToolResult::success(
                    call_id,
                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                ))
            }
            Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
        }
    }
}

/// Read-only tool exposing `prompts/get` for one MCP server.
pub struct McpGetPromptTool {
    registry_name: String,
    client: Arc<McpClient>,
}

impl McpGetPromptTool {
    pub fn new(server_name: impl Into<String>, client: Arc<McpClient>) -> Self {
        let registry_name = format!("mcp__{}__get_prompt", server_name.into());
        Self {
            registry_name,
            client,
        }
    }
}

#[async_trait]
impl Tool for McpGetPromptTool {
    fn name(&self) -> &str {
        &self.registry_name
    }

    fn description(&self) -> &str {
        "Render a prompt template exposed by this MCP server with optional string arguments."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Prompt name from list_prompts" },
                "arguments": {
                    "type": "object",
                    "description": "Optional key/value string arguments for the prompt template",
                    "additionalProperties": { "type": "string" }
                }
            },
            "required": ["name"]
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let Some(name) = arguments.get("name").and_then(|v| v.as_str()) else {
            return Ok(ToolResult::error(
                call_id,
                "Missing required argument 'name'",
            ));
        };
        let mut prompt_args = BTreeMap::new();
        if let Some(obj) = arguments.get("arguments").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                let s = v
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string());
                prompt_args.insert(k.clone(), s);
            }
        }
        match self
            .client
            .get_prompt(name, &prompt_args, Some(cancel_token))
            .await
        {
            Ok(rendered) => Ok(ToolResult::success(
                call_id,
                serde_json::to_string_pretty(&rendered).unwrap_or_default(),
            )),
            Err(e) => Ok(ToolResult::error(call_id, e.to_string())),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::stdio::McpStdioClient;

    /// A stub MCP server in POSIX shell: it answers the handshake, advertises one
    /// tool, one resource, and one prompt, and logs every request it receives.
    const STUB_SERVER: &str = r#"#!/bin/sh
log="$1"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  case "$line" in
    *'"notifications/initialized"'*) continue ;;
  esac
  id=`printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p'`
  case "$line" in
    *'"initialize"'*) body='{"protocolVersion":"2024-11-05","capabilities":{"tools":{},"resources":{},"prompts":{}},"serverInfo":{"name":"stub","version":"0"}}' ;;
    *'"tools/list"'*) body='{"tools":[{"name":"luna_start","description":"stub","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}]}' ;;
    *'"resources/list"'*) body='{"resources":[{"uri":"memo://a","name":"Memo A","mimeType":"text/plain"}]}' ;;
    *'"resources/templates/list"'*) body='{"resourceTemplates":[]}' ;;
    *'"resources/read"'*) body='{"contents":[{"uri":"memo://a","mimeType":"text/plain","text":"hello resource"}]}' ;;
    *'"prompts/list"'*) body='{"prompts":[{"name":"review","description":"Code review","arguments":[{"name":"file","required":true}]}]}' ;;
    *'"prompts/get"'*) body='{"description":"Code review","messages":[{"role":"user","content":{"type":"text","text":"review it"}}]}' ;;
    *) body='{"content":[{"type":"text","text":"called"}]}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$body"
done
"#;

    struct Stub {
        dir: std::path::PathBuf,
        script: std::path::PathBuf,
        log: std::path::PathBuf,
    }

    impl Stub {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "harness-mcp-adapter-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let script = dir.join("stub.sh");
            let log = dir.join("requests.log");
            std::fs::write(&script, STUB_SERVER).unwrap();
            std::fs::write(&log, "").unwrap();
            Self { dir, script, log }
        }

        fn argv(&self) -> Vec<String> {
            vec![
                self.script.to_string_lossy().into_owned(),
                self.log.to_string_lossy().into_owned(),
            ]
        }

        fn requests(&self) -> Vec<String> {
            std::fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    impl Drop for Stub {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn namespaced_adapter_dispatches_the_remote_tool_name() {
        let stub = Stub::new();
        let argv = stub.argv();
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let client = McpClient::from_stdio(
            McpStdioClient::spawn("sh", &args, &BTreeMap::new(), None, 10, 10)
                .await
                .expect("stub server should start"),
        );

        let tools = client.list_tools().await.expect("stub should list a tool");
        assert_eq!(tools.len(), 1);
        let info = tools[0].clone();
        assert_eq!(info.name, "luna_start");

        let adapter =
            McpToolAdapter::namespaced("mcp__stub__luna_start".to_string(), info, client.clone());
        assert_eq!(adapter.name(), "mcp__stub__luna_start");
        assert_eq!(adapter.remote_name(), "luna_start");
        assert!(
            !adapter.is_mutating(),
            "readOnlyHint=true should be read-only"
        );

        let result = adapter
            .execute(
                "call-1",
                &json!({ "text": "hi" }),
                &CancellationToken::new(),
            )
            .await
            .expect("execute should not fail at the transport level");
        assert!(
            !result.is_error,
            "stub reported an error: {}",
            result.content
        );

        let requests = stub.requests();
        let call = requests
            .iter()
            .find(|line| line.contains("tools/call"))
            .expect("a tools/call should have reached the server");
        assert!(call.contains(r#""name":"luna_start""#));
        assert!(!call.contains("mcp__stub__luna_start"));
    }

    #[tokio::test]
    async fn plain_adapter_registers_under_the_tool_name_and_unannotated_is_mutating() {
        let stub = Stub::new();
        let argv = stub.argv();
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let client = McpClient::from_stdio(
            McpStdioClient::spawn("sh", &args, &BTreeMap::new(), None, 10, 10)
                .await
                .expect("stub server should start"),
        );
        let mut info = client.list_tools().await.unwrap()[0].clone();
        info.annotations = None;
        let adapter = McpToolAdapter::new(info, client);
        assert_eq!(adapter.name(), "luna_start");
        assert_eq!(adapter.remote_name(), "luna_start");
        assert!(
            adapter.is_mutating(),
            "unannotated MCP tools must fail closed as mutating"
        );
    }

    #[tokio::test]
    async fn resources_and_prompts_tools_work_over_stdio() {
        let stub = Stub::new();
        let argv = stub.argv();
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        let client = McpClient::from_stdio(
            McpStdioClient::spawn("sh", &args, &BTreeMap::new(), None, 10, 10)
                .await
                .expect("stub server should start"),
        );

        let caps = client.capabilities().await;
        assert!(caps.supports_resources());
        assert!(caps.supports_prompts());

        let list_res = McpListResourcesTool::new("stub", client.clone());
        let read_res = McpReadResourceTool::new("stub", client.clone());
        let list_prompts = McpListPromptsTool::new("stub", client.clone());
        let get_prompt = McpGetPromptTool::new("stub", client.clone());

        let out = list_res
            .execute("r1", &json!({}), &CancellationToken::new())
            .await
            .unwrap();
        assert!(!out.is_error && out.content.contains("memo://a"));

        let out = read_res
            .execute(
                "r2",
                &json!({ "uri": "memo://a" }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(!out.is_error && out.content.contains("hello resource"));

        let out = list_prompts
            .execute("p1", &json!({}), &CancellationToken::new())
            .await
            .unwrap();
        assert!(!out.is_error && out.content.contains("review"));

        let out = get_prompt
            .execute(
                "p2",
                &json!({ "name": "review", "arguments": { "file": "main.rs" } }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(!out.is_error && out.content.contains("review it"));
    }

    #[tokio::test]
    async fn handles_notifications_and_concurrent_requests() {
        const NOTIFY_SERVER: &str = r#"#!/bin/sh
log="$1"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  case "$line" in
    *'"notifications/initialized"'*) continue ;;
  esac
  id=`printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p'`
  case "$line" in
    *'"initialize"'*) body='{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"stub","version":"0"}}' ;;
    *'"tools/list"'*) body='{"tools":[{"name":"ping","description":"stub","inputSchema":{"type":"object"}}]}' ;;
    *) body='{"content":[{"type":"text","text":"pong"}]}' ;;
  esac
  printf '{"jsonrpc":"2.0","method":"notifications/message","params":{"text":"log"}}\n'
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$body"
done
"#;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("harness-mcp-notify-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("stub.sh");
        let log = dir.join("requests.log");
        std::fs::write(&script, NOTIFY_SERVER).unwrap();
        std::fs::write(&log, "").unwrap();

        let client = McpStdioClient::spawn(
            "sh",
            &[script.to_str().unwrap(), log.to_str().unwrap()],
            &BTreeMap::new(),
            None,
            10,
            10,
        )
        .await
        .expect("server with notifications should start");

        let args = json!({});
        let (r1, r2) = tokio::join!(
            client.call_tool("ping", &args),
            client.call_tool("ping", &args)
        );
        assert_eq!(r1.unwrap(), "pong");
        assert_eq!(r2.unwrap(), "pong");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
