//! Unified MCP client dispatching across stdio, Streamable HTTP, and legacy SSE transports.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use harness_core::config::{expand_tilde, McpServerConfig, McpSettings, McpTransportKind};
use harness_core::HarnessError;
use reqwest::Client;
use tokio_util::sync::CancellationToken;

use crate::http::McpStreamableHttpClient;
use crate::oauth::OAuthTokenManager;
use crate::sse::McpSseClient;
use crate::stdio::McpStdioClient;
use crate::types::{
    McpPromptInfo, McpPromptResult, McpResourceContent, McpResourceInfo, McpResourceTemplateInfo,
    McpServerCapabilities, McpToolInfo,
};

/// Transport-agnostic handle for one connected MCP server.
pub enum McpClient {
    Stdio(Arc<McpStdioClient>),
    StreamableHttp(Arc<McpStreamableHttpClient>),
    Sse(Arc<McpSseClient>),
}

impl McpClient {
    pub fn from_stdio(client: Arc<McpStdioClient>) -> Arc<Self> {
        Arc::new(Self::Stdio(client))
    }

    pub fn from_http(client: Arc<McpStreamableHttpClient>) -> Arc<Self> {
        Arc::new(Self::StreamableHttp(client))
    }

    pub fn from_sse(client: Arc<McpSseClient>) -> Arc<Self> {
        Arc::new(Self::Sse(client))
    }

    pub fn transport_label(&self) -> &'static str {
        match self {
            Self::Stdio(_) => "stdio",
            Self::StreamableHttp(_) => "streamable_http",
            Self::Sse(_) => "sse",
        }
    }

    pub async fn capabilities(&self) -> McpServerCapabilities {
        match self {
            Self::Stdio(c) => c.capabilities().await,
            Self::StreamableHttp(c) => c.capabilities().await,
            Self::Sse(c) => c.capabilities().await,
        }
    }

    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, HarnessError> {
        match self {
            Self::Stdio(c) => c.list_tools().await,
            Self::StreamableHttp(c) => c.list_tools().await,
            Self::Sse(c) => c.list_tools().await,
        }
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
        match self {
            Self::Stdio(c) => c.call_tool_cancelled(name, arguments, cancel).await,
            Self::StreamableHttp(c) => c.call_tool_cancelled(name, arguments, cancel).await,
            Self::Sse(c) => c.call_tool_cancelled(name, arguments, cancel).await,
        }
    }

    pub async fn list_resources(&self) -> Result<Vec<McpResourceInfo>, HarnessError> {
        match self {
            Self::Stdio(c) => c.list_resources().await,
            Self::StreamableHttp(c) => c.list_resources().await,
            Self::Sse(c) => c.list_resources().await,
        }
    }

    pub async fn list_resource_templates(
        &self,
    ) -> Result<Vec<McpResourceTemplateInfo>, HarnessError> {
        match self {
            Self::Stdio(c) => c.list_resource_templates().await,
            Self::StreamableHttp(c) => c.list_resource_templates().await,
            Self::Sse(c) => c.list_resource_templates().await,
        }
    }

    pub async fn read_resource(
        &self,
        uri: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<McpResourceContent>, HarnessError> {
        match self {
            Self::Stdio(c) => c.read_resource(uri, cancel).await,
            Self::StreamableHttp(c) => c.read_resource(uri, cancel).await,
            Self::Sse(c) => c.read_resource(uri, cancel).await,
        }
    }

    pub async fn list_prompts(&self) -> Result<Vec<McpPromptInfo>, HarnessError> {
        match self {
            Self::Stdio(c) => c.list_prompts().await,
            Self::StreamableHttp(c) => c.list_prompts().await,
            Self::Sse(c) => c.list_prompts().await,
        }
    }

    pub async fn get_prompt(
        &self,
        name: &str,
        arguments: &BTreeMap<String, String>,
        cancel: Option<&CancellationToken>,
    ) -> Result<McpPromptResult, HarnessError> {
        match self {
            Self::Stdio(c) => c.get_prompt(name, arguments, cancel).await,
            Self::StreamableHttp(c) => c.get_prompt(name, arguments, cancel).await,
            Self::Sse(c) => c.get_prompt(name, arguments, cancel).await,
        }
    }

    pub async fn close(&self) {
        if let Self::StreamableHttp(c) = self {
            c.close_session().await;
        }
    }
}

/// Build a shared HTTP client bounded by the MCP call timeout.
fn build_http_client(timeout_secs: u64) -> Result<Client, HarnessError> {
    Client::builder()
        .connect_timeout(Duration::from_secs(timeout_secs.min(30)))
        .build()
        .map_err(|e| HarnessError::Io(format!("failed to build MCP HTTP client: {e}")))
}

/// Connect to one configured MCP server using its declared transport and optional OAuth settings.
pub async fn connect_mcp_server(
    server: &McpServerConfig,
    settings: &McpSettings,
) -> Result<Arc<McpClient>, HarnessError> {
    match server.transport {
        McpTransportKind::Stdio => {
            let args: Vec<&str> = server.args.iter().map(String::as_str).collect();
            let cwd = server
                .cwd
                .as_ref()
                .map(|dir| PathBuf::from(expand_tilde(&dir.to_string_lossy())));
            let client = McpStdioClient::spawn(
                &server.command,
                &args,
                &server.env,
                cwd.as_deref(),
                settings.startup_timeout_secs,
                settings.call_timeout_secs,
            )
            .await?;
            Ok(McpClient::from_stdio(client))
        }
        McpTransportKind::StreamableHttp => {
            let url = server
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    HarnessError::ConfigurationError(format!(
                        "mcp server '{}' uses streamable_http transport without a url",
                        server.name
                    ))
                })?
                .to_string();
            let http = build_http_client(settings.startup_timeout_secs)?;
            let oauth = server
                .oauth
                .clone()
                .map(|cfg| OAuthTokenManager::new(cfg, url.clone(), http.clone()));
            let client = McpStreamableHttpClient::connect(
                server.name.clone(),
                url,
                server.headers.clone(),
                oauth,
                http,
                settings.startup_timeout_secs,
                settings.call_timeout_secs,
            )
            .await?;
            Ok(McpClient::from_http(client))
        }
        McpTransportKind::Sse => {
            let url = server
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    HarnessError::ConfigurationError(format!(
                        "mcp server '{}' uses sse transport without a url",
                        server.name
                    ))
                })?
                .to_string();
            let http = build_http_client(settings.startup_timeout_secs)?;
            let oauth = server
                .oauth
                .clone()
                .map(|cfg| OAuthTokenManager::new(cfg, url.clone(), http.clone()));
            let client = McpSseClient::connect(
                server.name.clone(),
                url,
                server.headers.clone(),
                oauth,
                http,
                settings.startup_timeout_secs,
                settings.call_timeout_secs,
            )
            .await?;
            Ok(McpClient::from_sse(client))
        }
    }
}
