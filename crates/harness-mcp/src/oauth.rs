//! OAuth 2.0 / 2.1 token management for remote MCP servers.
//!
//! Supports:
//! - `client_credentials` grant
//! - `refresh_token` grant
//! - Authorization Code + PKCE (`S256`) URL generation & token exchange
//! - RFC 9728 Protected Resource Metadata and RFC 8414 Authorization Server Metadata discovery
//! - In-memory caching with expiry safety margin and optional mode-0600 disk cache

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use harness_core::config::McpOAuthConfig;
use harness_core::HarnessError;
use rand::RngCore;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use url::Url;

/// Refresh tokens slightly before they expire so mid-call expiration does not cause unnecessary 401s.
const EXPIRY_SAFETY_MARGIN_SECS: u64 = 60;

/// Random byte length for PKCE verifiers (32 bytes -> 43 base64url chars, matching RFC 7636).
const PKCE_VERIFIER_BYTES: usize = 32;

/// Random byte length for OAuth `state` values.
const OAUTH_STATE_BYTES: usize = 16;

/// Cached OAuth token set persisted optionally to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedToken {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub token_type: Option<String>,
    /// Unix epoch seconds when this token expires (`None` if server omitted `expires_in`).
    #[serde(default)]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub scope: Option<String>,
}

impl CachedToken {
    pub fn is_fresh(&self, now_secs: u64) -> bool {
        match self.expires_at {
            Some(exp) => exp.saturating_sub(EXPIRY_SAFETY_MARGIN_SECS) > now_secs,
            None => true,
        }
    }
}

/// Discovered OAuth authorization server metadata (RFC 8414 subset).
#[derive(Debug, Clone, Deserialize)]
pub struct AuthorizationServerMetadata {
    pub issuer: Option<String>,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    #[serde(default)]
    pub code_challenge_methods_supported: Vec<String>,
}

/// Discovered RFC 9728 protected resource metadata subset.
#[derive(Debug, Clone, Deserialize)]
pub struct ProtectedResourceMetadata {
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
}

/// PKCE challenge pair generated for an Authorization Code flow.
#[derive(Debug, Clone)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub method: &'static str,
    pub state: String,
}

impl PkceChallenge {
    pub fn generate() -> Self {
        let mut verifier_bytes = [0u8; PKCE_VERIFIER_BYTES];
        let mut state_bytes = [0u8; OAUTH_STATE_BYTES];
        let mut rng = rand::thread_rng();
        rng.fill_bytes(&mut verifier_bytes);
        rng.fill_bytes(&mut state_bytes);

        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = URL_SAFE_NO_PAD.encode(state_bytes);

        Self {
            verifier,
            challenge,
            method: "S256",
            state,
        }
    }
}

/// Build an OAuth 2.1 Authorization Code + PKCE authorization URL.
pub fn build_authorization_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    scopes: &[String],
    pkce: &PkceChallenge,
    resource: Option<&str>,
) -> Result<String, HarnessError> {
    let mut url = Url::parse(authorization_endpoint)
        .map_err(|e| HarnessError::ConfigurationError(format!("invalid authorization_url: {e}")))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("response_type", "code");
        pairs.append_pair("client_id", client_id);
        pairs.append_pair("redirect_uri", redirect_uri);
        pairs.append_pair("code_challenge", &pkce.challenge);
        pairs.append_pair("code_challenge_method", pkce.method);
        pairs.append_pair("state", &pkce.state);
        if !scopes.is_empty() {
            pairs.append_pair("scope", &scopes.join(" "));
        }
        if let Some(res) = resource.map(str::trim).filter(|s| !s.is_empty()) {
            pairs.append_pair("resource", res);
        }
    }
    Ok(url.to_string())
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_else(|_| Duration::from_secs(0))
        .as_secs()
}

/// Derive origin (`scheme://host[:port]`) for well-known metadata lookups.
fn origin_of(raw_url: &str) -> Result<String, HarnessError> {
    let parsed = Url::parse(raw_url)
        .map_err(|e| HarnessError::ConfigurationError(format!("invalid URL '{raw_url}': {e}")))?;
    let host = parsed.host_str().ok_or_else(|| {
        HarnessError::ConfigurationError(format!("URL missing host: '{raw_url}'"))
    })?;
    let mut origin = format!("{}://{host}", parsed.scheme());
    if let Some(port) = parsed.port() {
        origin.push_str(&format!(":{port}"));
    }
    Ok(origin)
}

/// Discover OAuth authorization server metadata from an MCP server URL using
/// RFC 9728 (`/.well-known/oauth-protected-resource`) and RFC 8414
/// (`/.well-known/oauth-authorization-server`).
pub async fn discover_metadata(
    http: &Client,
    mcp_server_url: &str,
) -> Result<AuthorizationServerMetadata, HarnessError> {
    let origin = origin_of(mcp_server_url)?;
    let prm_url = format!("{origin}/.well-known/oauth-protected-resource");
    let auth_server_origin = match http.get(&prm_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(prm) = resp.json::<ProtectedResourceMetadata>().await {
                prm.authorization_servers
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| origin.clone())
            } else {
                origin.clone()
            }
        }
        _ => origin.clone(),
    };

    let base = auth_server_origin.trim_end_matches('/');
    let meta_url = format!("{base}/.well-known/oauth-authorization-server");
    let resp = http.get(&meta_url).send().await.map_err(|e| {
        HarnessError::Io(format!(
            "OAuth metadata discovery failed at '{meta_url}': {e}"
        ))
    })?;
    if !resp.status().is_success() {
        return Err(HarnessError::ToolExecutionFailed {
            tool: "mcp_oauth_discovery".to_string(),
            reason: format!(
                "OAuth metadata endpoint '{meta_url}' returned HTTP {}",
                resp.status()
            ),
        });
    }
    resp.json::<AuthorizationServerMetadata>()
        .await
        .map_err(|e| {
            HarnessError::SerializationError(format!("invalid OAuth metadata at '{meta_url}': {e}"))
        })
}

/// Exchange an authorization code (with PKCE verifier) for an OAuth token.
pub async fn exchange_authorization_code(
    http: &Client,
    token_url: &str,
    client_id: &str,
    client_secret: Option<&str>,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<CachedToken, HarnessError> {
    let mut form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
        ("client_id", client_id.to_string()),
        ("code_verifier", code_verifier.to_string()),
    ];
    if let Some(secret) = client_secret.filter(|s| !s.is_empty()) {
        form.push(("client_secret", secret.to_string()));
    }
    post_token_form(http, token_url, &form, None).await
}

async fn post_token_form(
    http: &Client,
    token_url: &str,
    form: &[(&str, String)],
    fallback_refresh: Option<String>,
) -> Result<CachedToken, HarnessError> {
    let resp = http.post(token_url).form(form).send().await.map_err(|e| {
        HarnessError::Io(format!("OAuth token request to '{token_url}' failed: {e}"))
    })?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(HarnessError::ToolExecutionFailed {
            tool: "mcp_oauth_token".to_string(),
            reason: format!("OAuth token endpoint returned HTTP {status}: {body}"),
        });
    }
    let parsed: TokenEndpointResponse = resp
        .json()
        .await
        .map_err(|e| HarnessError::SerializationError(format!("invalid OAuth token JSON: {e}")))?;
    let now = unix_now_secs();
    Ok(CachedToken {
        access_token: parsed.access_token,
        refresh_token: parsed.refresh_token.or(fallback_refresh),
        token_type: parsed.token_type,
        expires_at: parsed.expires_in.map(|ttl| now.saturating_add(ttl)),
        scope: parsed.scope,
    })
}

/// Thread-safe OAuth token manager shared across all requests for one remote MCP server.
pub struct OAuthTokenManager {
    config: McpOAuthConfig,
    server_url: String,
    http: Client,
    cached: Mutex<Option<CachedToken>>,
    cache_path: Option<PathBuf>,
}

impl OAuthTokenManager {
    pub fn new(config: McpOAuthConfig, server_url: String, http: Client) -> Arc<Self> {
        let cache_path = config
            .token_cache_path
            .as_ref()
            .map(|p| PathBuf::from(harness_core::config::expand_tilde(&p.to_string_lossy())));
        let initial = load_initial_token(&config, cache_path.as_deref());
        Arc::new(Self {
            config,
            server_url,
            http,
            cached: Mutex::new(initial),
            cache_path,
        })
    }

    /// Return a valid Bearer token, refreshing or acquiring via configured grant if needed.
    pub async fn bearer_token(&self) -> Result<String, HarnessError> {
        let mut guard = self.cached.lock().await;
        let now = unix_now_secs();
        if let Some(tok) = guard.as_ref() {
            if tok.is_fresh(now) && !tok.access_token.is_empty() {
                return Ok(tok.access_token.clone());
            }
        }
        let refreshed = self.acquire_locked(guard.as_ref()).await?;
        let token = refreshed.access_token.clone();
        self.persist_token(&refreshed);
        *guard = Some(refreshed);
        Ok(token)
    }

    /// Force a token refresh after a `401 Unauthorized` response.
    pub async fn force_refresh(&self) -> Result<String, HarnessError> {
        let mut guard = self.cached.lock().await;
        let refreshed = self.acquire_locked(guard.as_ref()).await?;
        let token = refreshed.access_token.clone();
        self.persist_token(&refreshed);
        *guard = Some(refreshed);
        Ok(token)
    }

    async fn resolve_token_url(&self) -> Result<String, HarnessError> {
        if let Some(url) = self
            .config
            .token_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(url.to_string());
        }
        let meta = discover_metadata(&self.http, &self.server_url).await?;
        meta.token_endpoint.ok_or_else(|| {
            HarnessError::ConfigurationError(format!(
                "OAuth metadata for '{}' did not advertise a token_endpoint",
                self.server_url
            ))
        })
    }

    async fn acquire_locked(
        &self,
        existing: Option<&CachedToken>,
    ) -> Result<CachedToken, HarnessError> {
        let refresh = existing
            .and_then(|t| t.refresh_token.clone())
            .or_else(|| self.config.refresh_token.clone())
            .filter(|s| !s.trim().is_empty());

        let grant = self
            .config
            .grant_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if refresh.is_some() {
                    "refresh_token"
                } else {
                    "client_credentials"
                }
            });

        let token_url = self.resolve_token_url().await?;
        match grant {
            "refresh_token" => {
                let rt = refresh.ok_or_else(|| {
                    HarnessError::ConfigurationError(
                        "OAuth refresh_token grant requires a refresh_token".to_string(),
                    )
                })?;
                let mut form = vec![
                    ("grant_type", "refresh_token".to_string()),
                    ("refresh_token", rt.clone()),
                ];
                if let Some(cid) = self.config.client_id.as_deref().filter(|s| !s.is_empty()) {
                    form.push(("client_id", cid.to_string()));
                }
                if let Some(secret) = self
                    .config
                    .client_secret
                    .as_deref()
                    .filter(|s| !s.is_empty())
                {
                    form.push(("client_secret", secret.to_string()));
                }
                if !self.config.scopes.is_empty() {
                    form.push(("scope", self.config.scopes.join(" ")));
                }
                post_token_form(&self.http, &token_url, &form, Some(rt)).await
            }
            "client_credentials" => {
                let client_id = self
                    .config
                    .client_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HarnessError::ConfigurationError(
                            "OAuth client_credentials grant requires client_id".to_string(),
                        )
                    })?;
                let client_secret = self
                    .config
                    .client_secret
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HarnessError::ConfigurationError(
                            "OAuth client_credentials grant requires client_secret".to_string(),
                        )
                    })?;
                let mut form = vec![
                    ("grant_type", "client_credentials".to_string()),
                    ("client_id", client_id.to_string()),
                    ("client_secret", client_secret.to_string()),
                ];
                if !self.config.scopes.is_empty() {
                    form.push(("scope", self.config.scopes.join(" ")));
                }
                post_token_form(&self.http, &token_url, &form, None).await
            }
            "authorization_code" => Err(HarnessError::ConfigurationError(
                "OAuth authorization_code grant has no valid cached token or refresh_token; complete the PKCE flow first and store the token in token_cache_path"
                    .to_string(),
            )),
            other => Err(HarnessError::ConfigurationError(format!(
                "Unsupported OAuth grant_type '{other}'"
            ))),
        }
    }

    fn persist_token(&self, token: &CachedToken) {
        let Some(path) = &self.cache_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(token) {
            if let Err(err) = harness_core::fsutil::write_private(path, &bytes) {
                tracing::warn!(
                    "failed to persist MCP OAuth token cache at '{}': {err}",
                    path.display()
                );
            }
        }
    }
}

fn load_initial_token(
    config: &McpOAuthConfig,
    cache_path: Option<&std::path::Path>,
) -> Option<CachedToken> {
    if let Some(path) = cache_path {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(cached) = serde_json::from_str::<CachedToken>(&raw) {
                return Some(cached);
            }
        }
    }
    if let Some(access_token) = config
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(CachedToken {
            access_token: access_token.to_string(),
            refresh_token: config.refresh_token.clone(),
            token_type: Some("Bearer".to_string()),
            expires_at: None,
            scope: None,
        });
    }
    None
}
