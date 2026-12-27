//! Legacy MCP HTTP+SSE transport (`2024-11-05` specification).
//!
//! Opens a persistent `GET` SSE connection, waits for `event: endpoint` to discover the POST
//! message endpoint, routes `event: message` JSON-RPC replies to pending callers by request `id`,
//! and shuts down its background reader cleanly on drop.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use harness_core::HarnessError;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, StatusCode};
use serde_json::json;
use tokio::sync::{oneshot, Mutex};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use url::Url;

use crate::http::{extract_rpc_result, parse_list};
use crate::oauth::OAuthTokenManager;
use crate::types::{
    format_prompt_arguments, format_tool_call_result, JsonRpcNotification, JsonRpcRequest,
    JsonRpcResponse, McpPromptInfo, McpPromptResult, McpResourceContent, McpResourceInfo,
    McpResourceTemplateInfo, McpServerCapabilities, McpToolInfo,
};

const MCP_SSE_PROTOCOL_VERSION: &str = "2024-11-05";

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<JsonRpcResponse>>>>;

pub struct McpSseClient {
    name: String,
    sse_url: String,
    message_url: String,
    http: Client,
    extra_headers: BTreeMap<String, String>,
    oauth: Option<Arc<OAuthTokenManager>>,
    pending: PendingMap,
    capabilities: Mutex<McpServerCapabilities>,
    next_id: AtomicU64,
    call_timeout: Duration,
    shutdown: CancellationToken,
}

impl Drop for McpSseClient {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl McpSseClient {
    #[allow(clippy::too_many_arguments)]
    pub async fn connect(
        name: String,
        sse_url: String,
        headers: BTreeMap<String, String>,
        oauth: Option<Arc<OAuthTokenManager>>,
        http: Client,
        startup_timeout_secs: u64,
        call_timeout_secs: u64,
    ) -> Result<Arc<Self>, HarnessError> {
        info!("Connecting MCP SSE server '{name}' at {sse_url}");
        let base_url = Url::parse(&sse_url).map_err(|e| {
            HarnessError::ConfigurationError(format!("invalid MCP SSE URL '{sse_url}': {e}"))
        })?;
        let startup_timeout = Duration::from_secs(startup_timeout_secs);

        let mut req_headers = build_base_headers(&headers, oauth.as_ref()).await?;
        req_headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));

        let resp = timeout(
            startup_timeout,
            http.get(&sse_url).headers(req_headers).send(),
        )
        .await
        .map_err(|_| HarnessError::ToolExecutionFailed {
            tool: "mcp_initialize".to_string(),
            reason: format!(
                "MCP SSE server '{name}' connection timed out after {startup_timeout_secs}s"
            ),
        })?
        .map_err(|e| HarnessError::Io(format!("MCP SSE connect failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(HarnessError::ToolExecutionFailed {
                tool: "mcp_initialize".to_string(),
                reason: format!("MCP SSE server '{name}' returned HTTP {status}: {body}"),
            });
        }

        let mut stream = resp.bytes_stream().eventsource();
        let message_url = match timeout(startup_timeout, async {
            while let Some(item) = stream.next().await {
                match item {
                    Ok(event) if event.event == "endpoint" => {
                        let raw = event.data.trim();
                        if !raw.is_empty() {
                            return resolve_endpoint_url(&base_url, raw);
                        }
                    }
                    Ok(_) => continue,
                    Err(e) => {
                        return Err(HarnessError::Io(format!(
                            "MCP SSE endpoint stream error: {e}"
                        )));
                    }
                }
            }
            Err(HarnessError::Io(format!(
                "MCP SSE server '{name}' closed before advertising an endpoint"
            )))
        })
        .await
        {
            Ok(Ok(url)) => url,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(HarnessError::ToolExecutionFailed {
                    tool: "mcp_initialize".to_string(),
                    reason: format!(
                        "MCP SSE server '{name}' did not send endpoint within {startup_timeout_secs}s"
                    ),
                });
            }
        };

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let shutdown = CancellationToken::new();

        // Background task reads SSE events and routes JSON-RPC responses to waiting callers.
        {
            let pending = pending.clone();
            let shutdown = shutdown.clone();
            let server_name = name.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => break,
                        item = stream.next() => {
                            match item {
                                Some(Ok(event)) => {
                                    let data = event.data.trim();
                                    if data.is_empty() {
                                        continue;
                                    }
                                    if event.event == "endpoint" {
                                        debug!("ignoring subsequent MCP SSE endpoint event from '{server_name}'");
                                        continue;
                                    }
                                    if let Ok(rpc) = serde_json::from_str::<JsonRpcResponse>(data) {
                                        if let Some(id) = rpc.id {
                                            if let Some(tx) = pending.lock().await.remove(&id) {
                                                let _ = tx.send(rpc);
                                                continue;
                                            }
                                        }
                                        debug!("ignoring MCP SSE notification from '{server_name}': {data}");
                                    }
                                }
                                Some(Err(e)) => {
                                    warn!("MCP SSE reader error for '{server_name}': {e}");
                                    break;
                                }
                                None => {
                                    debug!("MCP SSE stream closed for '{server_name}'");
                                    break;
                                }
                            }
                        }
                    }
                }
                // Drop remaining senders so pending calls fail fast instead of hanging.
                pending.lock().await.clear();
            });
        }

        let client = Arc::new(Self {
            name,
            sse_url,
            message_url,
            http,
            extra_headers: headers,
            oauth,
            pending,
            capabilities: Mutex::new(McpServerCapabilities::default()),
            next_id: AtomicU64::new(1),
            call_timeout: Duration::from_secs(call_timeout_secs),
            shutdown,
        });

        match timeout(startup_timeout, client.initialize()).await {
            Ok(res) => res?,
            Err(_) => {
                return Err(HarnessError::ToolExecutionFailed {
                    tool: "mcp_initialize".to_string(),
                    reason: format!(
                        "MCP SSE server '{}' initialize timed out after {}s",
                        client.name, startup_timeout_secs
                    ),
                });
            }
        }

        Ok(client)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn url(&self) -> &str {
        &self.sse_url
    }

    pub async fn capabilities(&self) -> McpServerCapabilities {
        self.capabilities.lock().await.clone()
    }

    async fn initialize(&self) -> Result<(), HarnessError> {
        let init_params = json!({
            "protocolVersion": MCP_SSE_PROTOCOL_VERSION,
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
        let result = self
            .send_request("initialize", Some(init_params), None)
            .await?;
        if let Some(caps_val) = result.get("capabilities") {
            if let Ok(caps) = serde_json::from_value::<McpServerCapabilities>(caps_val.clone()) {
                *self.capabilities.lock().await = caps;
            }
        }
        let _ = self
            .send_notification("notifications/initialized", None)
            .await;
        Ok(())
    }

    async fn send_notification(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<(), HarnessError> {
        let mut headers = build_base_headers(&self.extra_headers, self.oauth.as_ref()).await?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let note = JsonRpcNotification {
            jsonrpc: "2.0".to_string(),
            method: method.to_string(),
            params,
        };
        let _ = self
            .http
            .post(&self.message_url)
            .headers(headers)
            .json(&note)
            .send()
            .await;
        Ok(())
    }

    async fn send_request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        cancel: Option<&CancellationToken>,
    ) -> Result<serde_json::Value, HarnessError> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(HarnessError::ToolExecutionFailed {
                tool: method.to_string(),
                reason: format!("MCP call to '{}' cancelled", self.name),
            });
        }

        let req_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(req_id, tx);

        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: req_id,
            method: method.to_string(),
            params,
        };

        let mut headers = match build_base_headers(&self.extra_headers, self.oauth.as_ref()).await {
            Ok(h) => h,
            Err(e) => {
                self.pending.lock().await.remove(&req_id);
                return Err(e);
            }
        };
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let post_res = self
            .http
            .post(&self.message_url)
            .headers(headers.clone())
            .json(&req)
            .send()
            .await;
        let resp = match post_res {
            Ok(r) if r.status() == StatusCode::UNAUTHORIZED && self.oauth.is_some() => {
                let Some(mgr) = &self.oauth else {
                    unreachable!();
                };
                match mgr.force_refresh().await {
                    Ok(tok) => {
                        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {tok}")) {
                            headers.insert(AUTHORIZATION, val);
                        }
                        self.http
                            .post(&self.message_url)
                            .headers(headers)
                            .json(&req)
                            .send()
                            .await
                            .map_err(|e| HarnessError::Io(format!("MCP SSE POST failed: {e}")))?
                    }
                    Err(e) => {
                        self.pending.lock().await.remove(&req_id);
                        return Err(e);
                    }
                }
            }
            Ok(r) => r,
            Err(e) => {
                self.pending.lock().await.remove(&req_id);
                return Err(HarnessError::Io(format!("MCP SSE POST failed: {e}")));
            }
        };

        if !resp.status().is_success() {
            self.pending.lock().await.remove(&req_id);
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(HarnessError::ToolExecutionFailed {
                tool: method.to_string(),
                reason: format!("MCP SSE message POST returned HTTP {status}: {body}"),
            });
        }

        let wait_res = match cancel {
            Some(token) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => {
                        self.pending.lock().await.remove(&req_id);
                        return Err(HarnessError::ToolExecutionFailed {
                            tool: method.to_string(),
                            reason: format!("MCP call to '{}' cancelled", self.name),
                        });
                    }
                    r = timeout(self.call_timeout, rx) => r,
                }
            }
            None => timeout(self.call_timeout, rx).await,
        };

        match wait_res {
            Ok(Ok(rpc)) => extract_rpc_result(rpc, method),
            Ok(Err(_)) => Err(HarnessError::Io(format!(
                "MCP SSE stream closed before replying to '{method}' on '{}'",
                self.name
            ))),
            Err(_) => {
                self.pending.lock().await.remove(&req_id);
                Err(HarnessError::ToolExecutionFailed {
                    tool: method.to_string(),
                    reason: format!(
                        "MCP SSE server '{}' timed out after {}s",
                        self.name,
                        self.call_timeout.as_secs()
                    ),
                })
            }
        }
    }

    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, HarnessError> {
        let res = self.send_request("tools/list", None, None).await?;
        parse_list(&res, "tools", "Invalid tools/list result")
    }

    pub async fn call_tool_cancelled(
        &self,
        name: &str,
        arguments: &serde_json::Value,
        cancel: Option<&CancellationToken>,
    ) -> Result<String, HarnessError> {
        let params = json!({ "name": name, "arguments": arguments });
        let res = self
            .send_request("tools/call", Some(params), cancel)
            .await?;
        Ok(format_tool_call_result(&res))
    }

    pub async fn list_resources(&self) -> Result<Vec<McpResourceInfo>, HarnessError> {
        let res = self.send_request("resources/list", None, None).await?;
        parse_list(&res, "resources", "Invalid resources/list result")
    }

    pub async fn list_resource_templates(
        &self,
    ) -> Result<Vec<McpResourceTemplateInfo>, HarnessError> {
        let res = self
            .send_request("resources/templates/list", None, None)
            .await?;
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
            .send_request("resources/read", Some(json!({ "uri": uri })), cancel)
            .await?;
        parse_list(&res, "contents", "Invalid resources/read result")
    }

    pub async fn list_prompts(&self) -> Result<Vec<McpPromptInfo>, HarnessError> {
        let res = self.send_request("prompts/list", None, None).await?;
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
            .send_request("prompts/get", Some(params), cancel)
            .await?;
        serde_json::from_value(res).map_err(|e| {
            HarnessError::SerializationError(format!("Invalid prompts/get result: {e}"))
        })
    }
}

async fn build_base_headers(
    extra: &BTreeMap<String, String>,
    oauth: Option<&Arc<OAuthTokenManager>>,
) -> Result<HeaderMap, HarnessError> {
    let mut map = HeaderMap::new();
    for (k, v) in extra {
        let hname = HeaderName::from_bytes(k.as_bytes()).map_err(|e| {
            HarnessError::ConfigurationError(format!("invalid MCP header name '{k}': {e}"))
        })?;
        let hval = HeaderValue::from_str(v).map_err(|e| {
            HarnessError::ConfigurationError(format!("invalid MCP header value for '{k}': {e}"))
        })?;
        map.insert(hname, hval);
    }
    if let Some(mgr) = oauth {
        let tok = mgr.bearer_token().await?;
        let val = HeaderValue::from_str(&format!("Bearer {tok}")).map_err(|e| {
            HarnessError::ConfigurationError(format!("invalid OAuth bearer token: {e}"))
        })?;
        map.insert(AUTHORIZATION, val);
    }
    Ok(map)
}

/// Resolve the server-advertised POST endpoint against the SSE base URL and require same-origin
/// so a malicious endpoint event cannot redirect bearer tokens to a different host.
pub(crate) fn resolve_endpoint_url(base: &Url, raw: &str) -> Result<String, HarnessError> {
    let resolved = base.join(raw).map_err(|e| {
        HarnessError::ConfigurationError(format!("invalid MCP SSE endpoint '{raw}': {e}"))
    })?;
    if !matches!(resolved.scheme(), "http" | "https") {
        return Err(HarnessError::ConfigurationError(format!(
            "MCP SSE endpoint must use http or https scheme (got '{}')",
            resolved.scheme()
        )));
    }
    if resolved.origin() != base.origin() {
        return Err(HarnessError::ConfigurationError(format!(
            "MCP SSE endpoint '{}' does not match base origin '{}'; refusing to forward credentials cross-origin",
            resolved,
            base.origin().ascii_serialization()
        )));
    }
    Ok(resolved.to_string())
}
