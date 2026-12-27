//! MCP Streamable HTTP transport (`2025-03-26` specification).
//!
//! Sends JSON-RPC requests as HTTP `POST` with `Accept: application/json, text/event-stream`,
//! tracks the server-assigned `Mcp-Session-Id` header, parses either plain JSON or SSE response
//! streams, refreshes OAuth tokens on `401`, and re-initializes once if a session expires (`404`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use harness_core::HarnessError;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, StatusCode};
use serde_json::json;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::oauth::OAuthTokenManager;
use crate::types::{
    format_prompt_arguments, format_tool_call_result, JsonRpcNotification, JsonRpcRequest,
    JsonRpcResponse, McpPromptInfo, McpPromptResult, McpResourceContent, McpResourceInfo,
    McpResourceTemplateInfo, McpServerCapabilities, McpToolInfo,
};

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const HEADER_MCP_SESSION_ID: &str = "mcp-session-id";
const HEADER_MCP_PROTOCOL_VERSION: &str = "mcp-protocol-version";
const MAX_HTTP_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub struct McpStreamableHttpClient {
    name: String,
    url: String,
    http: Client,
    extra_headers: BTreeMap<String, String>,
    oauth: Option<Arc<OAuthTokenManager>>,
    session_id: Mutex<Option<String>>,
    capabilities: Mutex<McpServerCapabilities>,
    next_id: AtomicU64,
    startup_timeout: Duration,
    call_timeout: Duration,
}

impl McpStreamableHttpClient {
    #[allow(clippy::too_many_arguments)]
    pub async fn connect(
        name: String,
        url: String,
        headers: BTreeMap<String, String>,
        oauth: Option<Arc<OAuthTokenManager>>,
        http: Client,
        startup_timeout_secs: u64,
        call_timeout_secs: u64,
    ) -> Result<Arc<Self>, HarnessError> {
        info!("Connecting MCP Streamable HTTP server '{name}' at {url}");
        let client = Arc::new(Self {
            name,
            url,
            http,
            extra_headers: headers,
            oauth,
            session_id: Mutex::new(None),
            capabilities: Mutex::new(McpServerCapabilities::default()),
            next_id: AtomicU64::new(1),
            startup_timeout: Duration::from_secs(startup_timeout_secs),
            call_timeout: Duration::from_secs(call_timeout_secs),
        });

        match timeout(client.startup_timeout, client.initialize()).await {
            Ok(res) => res?,
            Err(_) => {
                return Err(HarnessError::ToolExecutionFailed {
                    tool: "mcp_initialize".to_string(),
                    reason: format!(
                        "MCP HTTP server '{}' initialize timed out after {}s",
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
        &self.url
    }

    pub async fn capabilities(&self) -> McpServerCapabilities {
        self.capabilities.lock().await.clone()
    }

    async fn build_headers(&self, bearer: Option<&str>) -> Result<HeaderMap, HarnessError> {
        let mut map = HeaderMap::new();
        map.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        map.insert(
            HeaderName::from_static(HEADER_MCP_PROTOCOL_VERSION),
            HeaderValue::from_static(MCP_PROTOCOL_VERSION),
        );
        if let Some(sid) = self.session_id.lock().await.as_deref() {
            if let Ok(val) = HeaderValue::from_str(sid) {
                map.insert(HeaderName::from_static(HEADER_MCP_SESSION_ID), val);
            }
        }
        for (k, v) in &self.extra_headers {
            let hname = HeaderName::from_bytes(k.as_bytes()).map_err(|e| {
                HarnessError::ConfigurationError(format!("invalid MCP header name '{k}': {e}"))
            })?;
            let hval = HeaderValue::from_str(v).map_err(|e| {
                HarnessError::ConfigurationError(format!("invalid MCP header value for '{k}': {e}"))
            })?;
            map.insert(hname, hval);
        }
        if let Some(tok) = bearer {
            let val = HeaderValue::from_str(&format!("Bearer {tok}")).map_err(|e| {
                HarnessError::ConfigurationError(format!("invalid OAuth bearer token: {e}"))
            })?;
            map.insert(AUTHORIZATION, val);
        }
        Ok(map)
    }

    async fn initialize(&self) -> Result<(), HarnessError> {
        let init_params = json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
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
            .send_request_inner("initialize", Some(init_params), None, false)
            .await?;
        if let Some(caps_val) = result.get("capabilities") {
            if let Ok(caps) = serde_json::from_value::<McpServerCapabilities>(caps_val.clone()) {
                *self.capabilities.lock().await = caps;
            }
        }
        // Best-effort notification required by the MCP lifecycle spec.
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
        let bearer = match &self.oauth {
            Some(mgr) => Some(mgr.bearer_token().await?),
            None => None,
        };
        let headers = self.build_headers(bearer.as_deref()).await?;
        let note = JsonRpcNotification {
            jsonrpc: "2.0".to_string(),
            method: method.to_string(),
            params,
        };
        let _ = self
            .http
            .post(&self.url)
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
        self.send_request_inner(method, params, cancel, true).await
    }

    async fn send_request_inner(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        cancel: Option<&CancellationToken>,
        allow_session_retry: bool,
    ) -> Result<serde_json::Value, HarnessError> {
        let mut refreshed_oauth = false;
        let mut reinitialized_session = false;

        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(HarnessError::ToolExecutionFailed {
                    tool: method.to_string(),
                    reason: format!("MCP call to '{}' cancelled", self.name),
                });
            }

            let bearer = match &self.oauth {
                Some(mgr) => {
                    if refreshed_oauth {
                        Some(mgr.force_refresh().await?)
                    } else {
                        Some(mgr.bearer_token().await?)
                    }
                }
                None => None,
            };
            let req_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let req = JsonRpcRequest {
                jsonrpc: "2.0".to_string(),
                id: req_id,
                method: method.to_string(),
                params: params.clone(),
            };
            let headers = self.build_headers(bearer.as_deref()).await?;

            let send_fut = self.http.post(&self.url).headers(headers).json(&req).send();
            let resp = match cancel {
                Some(token) => {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => {
                            return Err(HarnessError::ToolExecutionFailed {
                                tool: method.to_string(),
                                reason: format!("MCP call to '{}' cancelled", self.name),
                            });
                        }
                        res = timeout(self.call_timeout, send_fut) => {
                            res.map_err(|_| self.timeout_error(method))?
                                .map_err(|e| HarnessError::Io(format!("MCP HTTP POST failed: {e}")))?
                        }
                    }
                }
                None => timeout(self.call_timeout, send_fut)
                    .await
                    .map_err(|_| self.timeout_error(method))?
                    .map_err(|e| HarnessError::Io(format!("MCP HTTP POST failed: {e}")))?,
            };

            // Capture server-assigned session ID if returned.
            if let Some(sid) = resp
                .headers()
                .get(HEADER_MCP_SESSION_ID)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                *self.session_id.lock().await = Some(sid.to_string());
            }

            let status = resp.status();
            if status == StatusCode::UNAUTHORIZED && self.oauth.is_some() && !refreshed_oauth {
                debug!(
                    "MCP server '{}' returned 401; refreshing OAuth token",
                    self.name
                );
                refreshed_oauth = true;
                continue;
            }
            if status == StatusCode::NOT_FOUND
                && allow_session_retry
                && !reinitialized_session
                && self.session_id.lock().await.is_some()
            {
                debug!(
                    "MCP server '{}' session expired (404); re-initializing",
                    self.name
                );
                *self.session_id.lock().await = None;
                reinitialized_session = true;
                Box::pin(self.initialize()).await?;
                continue;
            }
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(HarnessError::ToolExecutionFailed {
                    tool: method.to_string(),
                    reason: format!(
                        "MCP HTTP server '{}' returned HTTP {status}: {body}",
                        self.name
                    ),
                });
            }

            let content_type = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();

            if content_type.contains("text/event-stream") {
                return self.read_sse_response(resp, req_id, method, cancel).await;
            }

            let bytes = resp
                .bytes()
                .await
                .map_err(|e| HarnessError::Io(format!("failed reading MCP HTTP body: {e}")))?;
            if bytes.len() > MAX_HTTP_RESPONSE_BYTES {
                return Err(HarnessError::ToolExecutionFailed {
                    tool: method.to_string(),
                    reason: format!(
                        "MCP HTTP response exceeded {} byte limit",
                        MAX_HTTP_RESPONSE_BYTES
                    ),
                });
            }
            let rpc: JsonRpcResponse = serde_json::from_slice(&bytes).map_err(|e| {
                HarnessError::SerializationError(format!("invalid MCP JSON-RPC response: {e}"))
            })?;
            return extract_rpc_result(rpc, method);
        }
    }

    async fn read_sse_response(
        &self,
        resp: reqwest::Response,
        req_id: u64,
        method: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<serde_json::Value, HarnessError> {
        let mut stream = resp.bytes_stream().eventsource();
        let deadline = tokio::time::Instant::now() + self.call_timeout;
        let mut bytes_seen = 0usize;

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(self.timeout_error(method));
            }

            let next = match cancel {
                Some(token) => {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => {
                            return Err(HarnessError::ToolExecutionFailed {
                                tool: method.to_string(),
                                reason: format!("MCP call to '{}' cancelled", self.name),
                            });
                        }
                        item = timeout(remaining, stream.next()) => item,
                    }
                }
                None => timeout(remaining, stream.next()).await,
            };

            match next {
                Err(_) => return Err(self.timeout_error(method)),
                Ok(None) => {
                    return Err(HarnessError::Io(format!(
                        "MCP SSE response stream from '{}' ended before reply to request {req_id}",
                        self.name
                    )));
                }
                Ok(Some(Err(err))) => {
                    return Err(HarnessError::Io(format!(
                        "MCP SSE stream error from '{}': {err}",
                        self.name
                    )));
                }
                Ok(Some(Ok(event))) => {
                    bytes_seen = bytes_seen.saturating_add(event.data.len());
                    if bytes_seen > MAX_HTTP_RESPONSE_BYTES {
                        return Err(HarnessError::ToolExecutionFailed {
                            tool: method.to_string(),
                            reason: format!(
                                "MCP SSE response exceeded {} byte limit",
                                MAX_HTTP_RESPONSE_BYTES
                            ),
                        });
                    }
                    let data = event.data.trim();
                    if data.is_empty() {
                        continue;
                    }
                    if let Ok(rpc) = serde_json::from_str::<JsonRpcResponse>(data) {
                        if rpc.id == Some(req_id) {
                            return extract_rpc_result(rpc, method);
                        }
                        debug!("ignoring MCP SSE notification/non-matching message: {data}");
                    }
                }
            }
        }
    }

    fn timeout_error(&self, method: &str) -> HarnessError {
        HarnessError::ToolExecutionFailed {
            tool: method.to_string(),
            reason: format!(
                "MCP HTTP server '{}' timed out after {}s",
                self.name,
                self.call_timeout.as_secs()
            ),
        }
    }

    pub async fn close_session(&self) {
        let sid = self.session_id.lock().await.take();
        let Some(sid) = sid else {
            return;
        };
        let mut headers = HeaderMap::new();
        if let Ok(val) = HeaderValue::from_str(&sid) {
            headers.insert(HeaderName::from_static(HEADER_MCP_SESSION_ID), val);
        }
        if let Some(mgr) = &self.oauth {
            if let Ok(tok) = mgr.bearer_token().await {
                if let Ok(val) = HeaderValue::from_str(&format!("Bearer {tok}")) {
                    headers.insert(AUTHORIZATION, val);
                }
            }
        }
        let _ = self.http.delete(&self.url).headers(headers).send().await;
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

pub(crate) fn extract_rpc_result(
    rpc: JsonRpcResponse,
    method: &str,
) -> Result<serde_json::Value, HarnessError> {
    if let Some(err) = rpc.error {
        return Err(HarnessError::ToolExecutionFailed {
            tool: method.to_string(),
            reason: format!("MCP error {}: {}", err.code, err.message),
        });
    }
    Ok(rpc.result.unwrap_or(serde_json::Value::Null))
}

pub(crate) fn parse_list<T: serde::de::DeserializeOwned>(
    res: &serde_json::Value,
    field: &str,
    err_label: &str,
) -> Result<Vec<T>, HarnessError> {
    let arr = res
        .get(field)
        .and_then(|v| v.as_array())
        .ok_or_else(|| HarnessError::SerializationError(err_label.to_string()))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let parsed: T = serde_json::from_value(item.clone())
            .map_err(|e| HarnessError::SerializationError(e.to_string()))?;
        out.push(parsed);
    }
    Ok(out)
}
