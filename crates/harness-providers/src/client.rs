use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use std::sync::Arc;
use tracing::{debug, warn};

use crate::auth::CredentialManager;
use crate::catalog::{resolve_descriptor, AuthHeaderFormat};
use crate::discovery::ModelDiscovery;
use crate::thought_signature;
use harness_core::{
    config::ProviderOverride, CompletionOptions, HarnessError, Message, ModelCapabilities,
    ModelProvider, ReasoningEffort, Role, StreamEvent, TokenUsage, ToolCall, ToolDefinition,
};

/// A usage block normalized into the crate's one shape, whichever way the route spelled it.
///
/// OpenAI-shaped usage (OpenAI, Gemini's compatible route, DeepSeek, most aggregators) carries the
/// cache read in `prompt_tokens_details.cached_tokens`, already *inside* `prompt_tokens`. Anthropic
/// puts `cache_read_input_tokens` *beside* the input count, so the prompt the model saw is their
/// sum. Absent from both means zero: a provider that says nothing about caching is not credited
/// with a cache hit, because a hit is a discount and inventing one understates a bill.
fn token_usage_from(usage: &serde_json::Value) -> TokenUsage {
    let prompt_tokens = usage
        .get("prompt_tokens")
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as u32;
    let completion_tokens = usage
        .get("completion_tokens")
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as u32;
    let total_tokens = usage
        .get("total_tokens")
        .and_then(|value| value.as_u64())
        .unwrap_or(0) as u32;

    if let Some(cached) = usage
        .get("prompt_tokens_details")
        .and_then(|details| details.get("cached_tokens"))
        .and_then(|value| value.as_u64())
    {
        return TokenUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cached_tokens: (cached as u32).min(prompt_tokens),
        };
    }

    match usage
        .get("cache_read_input_tokens")
        .and_then(|value| value.as_u64())
    {
        Some(cached) => TokenUsage::with_separate_cache(
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cached as u32,
        ),
        None => TokenUsage {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cached_tokens: 0,
        },
    }
}

/// Extract the stream events carried by one OpenAI-compatible SSE chunk. A single chunk can
/// hold reasoning, visible text and a tool-call fragment at the same time, so every field is
/// examined instead of returning on the first hit.
fn delta_events(parsed: &serde_json::Value) -> Vec<Result<StreamEvent, HarnessError>> {
    use StreamEvent as E;

    let mut events = Vec::new();

    if let Some(error_events) = error_delta_events(parsed) {
        return error_events;
    }

    if let Some(choices) = parsed.get("choices").and_then(|c| c.as_array()) {
        for choice in choices {
            append_choice_events(choice, &mut events);
        }
    }

    if let Some(usage) = parsed.get("usage").filter(|u| !u.is_null()) {
        events.push(Ok(E::Completed {
            finish_reason: None,
            usage: Some(token_usage_from(usage)),
        }));
    }

    events
}

/// The error an SSE chunk carries, if it carries one at all.
fn error_delta_events(
    parsed: &serde_json::Value,
) -> Option<Vec<Result<StreamEvent, HarnessError>>> {
    let err_val = parsed.get("error")?;
    let msg = if let Some(m) = err_val.get("message").and_then(|m| m.as_str()) {
        m.to_string()
    } else {
        err_val.to_string()
    };
    let code = err_val.get("code").and_then(|c| c.as_u64()).unwrap_or(0);
    if code == 429
        || msg.to_lowercase().contains("exhausted")
        || msg.to_lowercase().contains("quota")
        || msg.to_lowercase().contains("rate limit")
    {
        Some(vec![Err(HarnessError::RateLimited {
            provider: "model".to_string(),
            retry_after_secs: Some(10),
        })])
    } else if code == 503 || msg.to_lowercase().contains("overloaded") {
        Some(vec![Err(HarnessError::ProviderError {
            provider: "model".to_string(),
            message: format!("Model is overloaded (503): {}", msg),
        })])
    } else {
        Some(vec![Err(HarnessError::ProviderError {
            provider: "model".to_string(),
            message: msg,
        })])
    }
}

/// The free-limit recovery hook: awaited inline by the send path the moment Zen answers
/// the free-limit shape. Returns `true` when the IP actually changed and the original
/// request should be re-sent at once (no message is injected); `false` to fall through
/// to the normal bounded retries.
pub type QuotaHitHook = std::sync::Arc<
    dyn Fn(String, Option<String>) -> futures_util::future::BoxFuture<'static, bool> + Send + Sync,
>;

/// Expand one `choices` entry into the events its delta carries.
fn append_choice_events(
    choice: &serde_json::Value,
    events: &mut Vec<Result<StreamEvent, HarnessError>>,
) {
    use StreamEvent as E;

    let Some(delta) = choice.get("delta") else {
        return;
    };

    // `reasoning_content` is the NVIDIA/DeepSeek/wider-compat spelling; `reasoning` is
    // what some gateways send instead.
    for key in ["reasoning_content", "reasoning"] {
        if let Some(text) = delta.get(key).and_then(|r| r.as_str()) {
            if !text.is_empty() {
                events.push(Ok(E::ReasoningDelta(text.to_string())));
            }
        }
    }

    // `reasoning_details` is the OpenRouter/Zen spelling: an array of typed blocks.
    // Plaintext blocks carry `text` (or a `summary` array of them) and are real
    // reasoning. Encrypted blocks (`reasoning.encrypted`) carry ciphertext in `data` —
    // no readable text exists — but their arrival still proves the model is thinking, so
    // surface ThinkingEncrypted to start the TUI's thinking indicator instead of leaving
    // the turn looking dead until content appears.
    if let Some(details) = delta.get("reasoning_details").and_then(|d| d.as_array()) {
        let mut saw_encrypted = false;
        for detail in details {
            let kind = detail.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if kind == "reasoning.encrypted" {
                saw_encrypted = true;
                continue;
            }
            if let Some(text) = detail.get("text").and_then(|t| t.as_str()) {
                if !text.is_empty() {
                    events.push(Ok(E::ReasoningDelta(text.to_string())));
                }
            }
            if let Some(summary) = detail.get("summary").and_then(|s| s.as_array()) {
                for part in summary {
                    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                        if !text.is_empty() {
                            events.push(Ok(E::ReasoningDelta(text.to_string())));
                        }
                    }
                }
            }
        }
        if saw_encrypted
            && !events
                .iter()
                .any(|e| matches!(e, Ok(E::ReasoningDelta(t)) if !t.is_empty()))
        {
            events.push(Ok(E::ThinkingEncrypted));
        }
    }

    if let Some(text) = delta.get("content").and_then(|c| c.as_str()) {
        if !text.is_empty() {
            events.push(Ok(E::ContentDelta(text.to_string())));
        }
    }

    if let Some(calls) = delta.get("tool_calls").and_then(|t| t.as_array()) {
        for (position, call) in calls.iter().enumerate() {
            events.push(Ok(tool_call_delta(call, position)));
        }
    }

    if let Some(reason) = choice.get("finish_reason").and_then(|r| r.as_str()) {
        events.push(Ok(E::Completed {
            finish_reason: Some(reason.to_string()),
            usage: None,
        }));
    }
}

fn tool_call_delta(call: &serde_json::Value, position: usize) -> StreamEvent {
    let index = call
        .get("index")
        .and_then(|i| i.as_u64())
        .map(|i| i as usize)
        .unwrap_or(position);
    // APmix (Hy4.1 Flash Free) repeats the header chunk with `name:""` on every
    // argument fragment (probed live 2026-12-30). An empty name/id therefore
    // means "no change", never an overwrite — normalize it to `None` here so
    // no accumulator can clobber the real name with "".
    StreamEvent::ToolCallDelta {
        index,
        id: call
            .get("id")
            .and_then(|i| i.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        name: call
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(|n| n.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        arguments_delta: call
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(|a| a.as_str())
            .map(|s| s.to_string()),
        // Gemini's OpenAI-compatible route carries the call's thought signature in
        // an `extra_content` extension; every other provider simply has none.
        signature: thought_signature::signature_from_tool_call(call),
    }
}

/// A `reqwest` client for one provider, with the per-provider timeout the config resolved
/// (`providers.<id>.timeout_secs`, default `catalog::DEFAULT_TIMEOUT_SECS`).
/// Connection setup is not the model's turn: it must fail long before the request timeout.
const HTTP_CONNECT_TIMEOUT_SECS: u64 = 30;
/// Keep pooled connections warm between the rounds of one turn, but do not hold an idle socket
/// open for an entire session.
const HTTP_KEEPALIVE_SECS: u64 = 15;
const HTTP_POOL_IDLE_SECS: u64 = 15;
/// Bound idle pooled connections per host so long-lived multi-session daemons do not accumulate
/// unbounded sockets and TLS state across idle providers.
const HTTP_MAX_IDLE_PER_HOST: usize = 4;

pub fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client, HarnessError> {
    build_http_client_pool(timeout_secs, HTTP_POOL_IDLE_SECS)
}

/// Return a process-wide shared `reqwest::Client` keyed by `(effective_timeout_secs, pool_idle_secs)`.
///
/// Reuses the TLS root-certificate store, rustls config, and bounded connection pool across all
/// sessions, subagents, compaction clients, and probes. Passing `pool_idle_secs = 0` (the Zen free
/// route) still disables connection reuse completely because `pool_max_idle_per_host(0)` and
/// `pool_idle_timeout(0)` apply to every request issued on that client.
pub fn shared_http_client(
    timeout_secs: u64,
    pool_idle_secs: u64,
) -> Result<reqwest::Client, HarnessError> {
    static CLIENTS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(u64, u64), reqwest::Client>>,
    > = std::sync::OnceLock::new();
    let effective_timeout = if timeout_secs == 0 {
        crate::catalog::DEFAULT_TIMEOUT_SECS
    } else {
        timeout_secs
    };
    let cache = CLIENTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(client) = map.get(&(effective_timeout, pool_idle_secs)) {
        return Ok(client.clone());
    }
    let client = build_http_client_pool(effective_timeout, pool_idle_secs)?;
    map.insert((effective_timeout, pool_idle_secs), client.clone());
    Ok(client)
}

/// HTTP client with a configurable idle-pool timeout. The Zen free route uses
/// `pool_idle_secs = 0` (no connection reuse): after a bypass data toggle the
/// public IP changes, and a pooled connection opened before the toggle rides
/// a dead NAT mapping — the resend reuses it, writes into the void, and hangs
/// until the 600s client timeout. Fresh connection per request costs one
/// TLS handshake (~100–300ms) against multi-second model calls.
pub fn build_http_client_pool(
    timeout_secs: u64,
    pool_idle_secs: u64,
) -> Result<reqwest::Client, HarnessError> {
    reqwest::Client::builder()
        .user_agent("luna-harness/0.1.0")
        // Honour `providers.<id>.timeout_secs` as configured. Anything below 600 used to be raised
        // to 600, so a provider set to 30 seconds could hold a session — and a scheduled task — for
        // ten minutes while a stalled route said nothing. Only 0 (unset or invalid) keeps the
        // catalog default rather than becoming a one-second timeout.
        .timeout(std::time::Duration::from_secs(if timeout_secs == 0 {
            crate::catalog::DEFAULT_TIMEOUT_SECS
        } else {
            timeout_secs
        }))
        .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .tcp_keepalive(Some(std::time::Duration::from_secs(HTTP_KEEPALIVE_SECS)))
        .pool_idle_timeout(Some(std::time::Duration::from_secs(pool_idle_secs)))
        .pool_max_idle_per_host(if pool_idle_secs == 0 {
            0
        } else {
            HTTP_MAX_IDLE_PER_HOST
        })
        .build()
        .map_err(|error| {
            HarnessError::ConfigurationError(format!("failed to build the HTTP client: {}", error))
        })
}

/// Hard cap on a buffered response body. Provider JSON (completions, model lists) is
/// single-digit MB at most; anything beyond this is a misbehaving gateway, and reading it
/// whole with `resp.text()`/`resp.json()` would happily OOM the process on an endless or
/// gigantic body.
pub(crate) const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Cap for error-body excerpts interpolated into error strings.
pub(crate) const MAX_ERROR_BODY_CHARS: usize = 8192;

/// Read a response body up to `cap` bytes, truncating (and dropping the connection) beyond
/// it instead of accumulating without bound.
pub(crate) async fn read_body_capped(
    mut resp: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, reqwest::Error> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len() + chunk.len() > cap {
            break;
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Read and JSON-parse a response body under the same cap as [`read_body_capped`].
pub(crate) async fn read_json_capped(
    resp: reqwest::Response,
    cap: usize,
) -> Result<serde_json::Value, String> {
    let bytes = read_body_capped(resp, cap)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Truncate an error-body excerpt to [`MAX_ERROR_BODY_CHARS`] chars with a visible marker.
pub(crate) fn cap_error_text(mut text: String) -> String {
    if text.chars().count() > MAX_ERROR_BODY_CHARS {
        text = text.chars().take(MAX_ERROR_BODY_CHARS).collect();
        text.push_str("…[truncated]");
    }
    text
}

/// How many times one request may be re-sent with another credential before the provider's
/// error is handed back to the caller.
///
/// This is only a backstop, not the real budget: every failover retires the distinct key that
/// just failed, so the loop makes progress on every iteration and ends when no usable key is
/// left. The cap just has to stay above the number of DISTINCT keys in a pool that can all be
/// spent at once — a pooled quota provider (TokenHarbor: several accounts exhausted in the same
/// 7-day window, plus duplicate rows for the same key) burnt four keys before reaching a live
/// one, and a cap of 4 handed the caller a rate-limit error with live keys still untried.
const MAX_CREDENTIAL_FAILOVER_ATTEMPTS: usize = 16;

/// How many times the Zen free route rotates its session id and re-sends after a 503
/// before the error is handed back. Three fresh affinity backends are enough to escape a
/// single unavailable one; more would just hammer a genuinely down upstream.
const MAX_ZEN_SESSION_ROTATIONS: usize = 3;

/// A failed send (connect reset, DNS, route gone — e.g. the device's IP changed under it
/// mid-turn) as the retryable provider error it is. The message wording matters:
/// `HarnessError::is_retryable` keys on substrings, and reqwest's own display text
/// ("error sending request for url …") matches none of them, so a dropped connection
/// used to fail the turn outright for the user to resend by hand. Naming it a transport
/// error makes the core loop's automatic retry engage instead.
fn transport_error(provider: &str, e: &reqwest::Error) -> HarnessError {
    HarnessError::ProviderError {
        provider: provider.to_string(),
        message: format!("transport error: {e}"),
    }
}

/// How long a 429 says to wait, from the response itself.
///
/// The header is the provider's own statement about its limiter, so it beats any guess. A
/// provider that sends none — or one that sends an HTTP date instead of a delay — gets the
/// conservative default: waiting too long costs seconds, waiting too short costs the account.
fn retry_after_secs(resp: &reqwest::Response) -> Option<u64> {
    const DEFAULT_RETRY_AFTER_SECS: u64 = 30;
    let header = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok());

    // The header is either a delay in seconds or an HTTP date. Only the numeric form is
    // actionable here. The cap is a day, not minutes: Zen's free-limit reset is hours away
    // (`retryAfterMs` in the tens of thousands of seconds), and clamping that to 600s made
    // the caller wake up, re-acquire a credential, and re-hit a quota that had not reset —
    // up to the core loop's retry limit, every time.
    match header.and_then(|value| value.trim().parse::<u64>().ok()) {
        Some(seconds) => Some(seconds.clamp(1, 86_400)),
        None => Some(DEFAULT_RETRY_AFTER_SECS),
    }
}

/// Whether a rejection body is Zen's free-tier limit shape. The gateway returns this same
/// error for a genuinely spent free allowance and for a request it refuses for other
/// reasons. The allowance is metered per network (public IP), so the identical request
/// re-sent from a fresh IP succeeds — which is why this shape retries (below) instead of
/// failing the turn at once: the user resetting their connection during the retry window
/// is the common way out, and Shiina's mobile app already recovers exactly that way.
/// Whether this client rides the Zen free route whose attempts the IP ledger counts.
fn is_zen_free_route(provider_id: &str) -> bool {
    provider_id.eq_ignore_ascii_case("opencode-free")
}

fn is_free_usage_limit_body(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("freeusagelimiterror") || lower.contains("free usage limit")
}

/// The retryable rate-limit error for a Zen free-limit rejection.
///
/// It carries **no stated wait**: the retry timing for this route is driven by the
/// public IP actually changing (see `quota_recovery`), not by any clock — the provider's
/// stated reset is hours away and must never park the turn. The core loop's fixed wait
/// (see `harness_core::agent::retry_delay_secs`) still applies to its own bounded
/// retries; this error just adds nothing on top of it.
fn free_usage_limit_error(provider: &str, _retry_after_secs: Option<u64>) -> HarnessError {
    HarnessError::RateLimited {
        provider: provider.to_string(),
        retry_after_secs: None,
    }
}

fn request_url(base_url: &str, query_param: Option<String>) -> String {
    let mut url = format!("{}/chat/completions", base_url);
    if let Some(q) = query_param {
        url = format!("{}?{}", url, q);
    }
    url
}

/// If a 400 comes back and `reasoning_effort` was included, retry once without it for models that
/// do not support it.
async fn retry_without_reasoning_effort(
    client: &reqwest::Client,
    url: &str,
    headers: &HeaderMap,
    body: &mut serde_json::Value,
    resp: &mut reqwest::Response,
) {
    if resp.status().as_u16() == 400 && body.get("reasoning_effort").is_some() {
        if let Some(map) = body.as_object_mut() {
            map.remove("reasoning_effort");
        }
        if let Ok(retry_resp) = client
            .post(url)
            .headers(headers.clone())
            .json(&*body)
            .send()
            .await
        {
            *resp = retry_resp;
        }
    }
}

/// The reply's reasoning and visible text, with `<think>` blocks lifted out of the text when the
/// route does not report reasoning separately.
fn reasoning_and_content(msg_val: &serde_json::Value) -> (Option<String>, Option<String>) {
    let mut reasoning = msg_val
        .get("reasoning_content")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());

    let mut content = msg_val
        .get("content")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string());

    if reasoning.is_none() {
        if let Some(c) = &content {
            if let Some(start) = c.find("<think>") {
                // Search after the opening tag: a close tag earlier in the text (quoted by
                // the model, or mangled by a gateway) must not slice backwards and panic.
                if let Some(rel_end) = c[start + 7..].find("</think>") {
                    let end = start + 7 + rel_end;
                    let think_text = c[start + 7..end].trim().to_string();
                    let rest = format!("{}{}", &c[..start], &c[end + 8..])
                        .trim()
                        .to_string();
                    if !think_text.is_empty() {
                        reasoning = Some(think_text);
                    }
                    content = if rest.is_empty() { None } else { Some(rest) };
                }
            }
        }
    }

    (reasoning, content)
}

/// The events one SSE `data:` payload holds.
fn sse_data_events(data: &str) -> Vec<Result<StreamEvent, HarnessError>> {
    if data == "[DONE]" {
        return vec![Ok(StreamEvent::Completed {
            finish_reason: Some("stop".to_string()),
            usage: None,
        })];
    }
    match serde_json::from_str::<serde_json::Value>(data) {
        Ok(parsed) => delta_events(&parsed),
        Err(e) => vec![Err(HarnessError::SerializationError(format!(
            "Failed to parse SSE JSON: {}",
            e
        )))],
    }
}

pub struct GenericProviderClient {
    provider_id: String,
    base_url: String,
    auth_format: AuthHeaderFormat,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    http_client: reqwest::Client,
    default_model: String,
    session_id: Option<String>,
    /// Per-IP attempt accounting for the Zen free route; `None` records nothing.
    ip_store: Option<Arc<dyn harness_core::usage::IpSegmentStore>>,
    /// Called synchronously when Zen answers the free-limit shape, so the runtime can
    /// start the IP-reset recovery cycle without the client knowing about recovery.
    on_quota_hit: Option<QuotaHitHook>,
    /// `provider`/`model` asked to describe an image when this client's model turns out not to
    /// accept one. Empty means no fallback: an image rejection surfaces as an error.
    image_fallback: Option<(String, String)>,
    /// Set once a request has been rejected for carrying an image, so later turns describe the
    /// images up front instead of paying a rejection round trip every time.
    images_must_be_described: std::sync::atomic::AtomicBool,
    /// One description per pasted image, so a replayed screenshot is described once per process.
    image_descriptions: std::sync::Mutex<std::collections::HashMap<u64, String>>,
}

impl GenericProviderClient {
    /// `overrides` is the resolved `providers.<id>.*` config; the catalog supplies whatever the
    /// user left unset. An unknown provider id is an error rather than a fallback to another
    /// vendor's endpoint — see `catalog::resolve_descriptor`.
    pub fn new(
        provider_id: impl Into<String>,
        default_model: impl Into<String>,
        cred_manager: Arc<CredentialManager>,
        discovery: Arc<ModelDiscovery>,
        overrides: Option<&ProviderOverride>,
    ) -> Result<Self, HarnessError> {
        let p_id = provider_id.into();
        // No provider chosen yet: the session still opens (an empty id is what a first run looks
        // like), and `/model` replaces this client before any turn is sent. A turn that runs
        // first explains how to pick one instead of failing on a credential lookup for "".
        if p_id.trim().is_empty() {
            return Ok(Self {
                provider_id: p_id,
                base_url: String::new(),
                auth_format: AuthHeaderFormat::Bearer,
                cred_manager,
                discovery,
                http_client: shared_http_client(
                    crate::catalog::DEFAULT_TIMEOUT_SECS,
                    HTTP_POOL_IDLE_SECS,
                )?,
                default_model: default_model.into(),
                session_id: None,
                ip_store: None,
                on_quota_hit: None,
                image_fallback: None,
                images_must_be_described: std::sync::atomic::AtomicBool::new(false),
                image_descriptions: std::sync::Mutex::new(std::collections::HashMap::new()),
            });
        }
        let fallback = discovery.get_override(&p_id);
        let effective_override = overrides.or(fallback.as_ref());
        let descriptor = resolve_descriptor(&p_id, effective_override)?;
        // The free route's public IP changes under it whenever bypass toggles
        // mobile data; pooled connections ride the dead pre-toggle NAT mapping
        // and hang the resend. No reuse on this route (see build_http_client_pool).
        let http_client = if is_zen_free_route(&p_id) {
            shared_http_client(descriptor.timeout_secs, 0)?
        } else {
            shared_http_client(descriptor.timeout_secs, HTTP_POOL_IDLE_SECS)?
        };

        Ok(Self {
            provider_id: p_id,
            base_url: descriptor.default_base_url,
            auth_format: descriptor.auth_header_format,
            cred_manager,
            discovery,
            http_client,
            default_model: default_model.into(),
            session_id: None,
            ip_store: None,
            on_quota_hit: None,
            image_fallback: None,
            images_must_be_described: std::sync::atomic::AtomicBool::new(false),
            image_descriptions: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// Use `provider`/`model` to describe an image when this client's model rejects one.
    pub fn with_image_fallback(mut self, provider: Option<String>, model: Option<String>) -> Self {
        self.image_fallback = provider.zip(model);
        self
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// Record Zen free-route attempts per public IP through `store` (the usage ledger).
    pub fn with_ip_segment_store(
        mut self,
        store: Option<Arc<dyn harness_core::usage::IpSegmentStore>>,
    ) -> Self {
        self.ip_store = store;
        self
    }

    /// Register the free-limit callback: invoked with (segment_key, ip) the moment Zen
    /// answers the free-limit shape on this route.
    pub fn with_quota_hit_callback(mut self, callback: Option<QuotaHitHook>) -> Self {
        self.on_quota_hit = callback;
        self
    }

    /// Record one free-route attempt on the current IP segment. Best-effort: accounting
    /// never fails a turn, and with no detected IP the attempt is simply not segmented.
    /// Returns the segment key used, when one was recorded. Hard gate: only the
    /// `opencode-free` route records — every other provider returns immediately.
    async fn record_ip_attempt(
        &self,
        outcome: harness_core::usage::IpAttemptOutcome,
    ) -> Option<String> {
        if !is_zen_free_route(&self.provider_id) {
            return None;
        }
        let store = self.ip_store.as_ref()?;
        let key = crate::ip_segment::current_segment_key(&self.http_client).await?;
        if let Err(error) = store
            .record_ip_attempt(&key, outcome, &chrono::Utc::now().to_rfc3339())
            .await
        {
            tracing::warn!("could not record IP segment usage ({error})");
            return None;
        }
        Some(key)
    }

    /// Record a free-limit hit, then **await** the recovery hook (toggle + IP-change
    /// verify). Returns `true` when the hook says the IP changed and the caller should
    /// re-send the original request at once. Hard gate: a client that is not literally
    /// `opencode-free` never records IP attempts and never fires the hook — the whole
    /// bypass/IP-ledger feature is scoped to that one route, every other provider is
    /// untouched.
    async fn note_quota_hit(&self) -> bool {
        if !is_zen_free_route(&self.provider_id) {
            return false;
        }
        let key = self
            .record_ip_attempt(harness_core::usage::IpAttemptOutcome::QuotaHit)
            .await;
        let Some(callback) = self.on_quota_hit.as_ref() else {
            return false;
        };
        let ip = crate::ip_segment::detect_public_ip(&self.http_client).await;
        let segment = key.unwrap_or_else(|| {
            ip.as_deref()
                .map(crate::ip_segment::segment_key)
                .unwrap_or_default()
        });
        callback(segment, ip).await
    }

    pub fn set_session_id(&mut self, session_id: Option<String>) {
        self.session_id = session_id;
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Builds the auth headers for one request and returns the secret that was used, so a failing
    /// request can tell the [`CredentialManager`] *which* credential to retire.
    async fn build_auth_headers(
        &self,
    ) -> Result<(HeaderMap, Option<String>, SecretString), HarnessError> {
        let secret = match &self.session_id {
            Some(sid) => {
                self.cred_manager
                    .acquire_credential_for_session(&self.provider_id, sid)
                    .await?
            }
            None => {
                self.cred_manager
                    .acquire_credential(&self.provider_id)
                    .await?
            }
        };
        let api_key = secret.expose_secret().to_string();

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let mut query_param = None;

        match self.auth_format.clone() {
            AuthHeaderFormat::Bearer => {
                let token = if self.provider_id == "antigravity" || self.provider_id == "agy" {
                    crate::antigravity::extract_bearer_token(&api_key).0
                } else if self.provider_id.starts_with("opencode") {
                    if api_key.trim().is_empty() {
                        "public".to_string()
                    } else {
                        api_key
                    }
                } else {
                    api_key
                };
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {}", token))
                        .map_err(|e| HarnessError::ConfigurationError(e.to_string()))?,
                );
            }
            AuthHeaderFormat::AnthropicApiKey => {
                headers.insert(
                    "x-api-key",
                    HeaderValue::from_str(&api_key)
                        .map_err(|e| HarnessError::ConfigurationError(e.to_string()))?,
                );
                headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
            }
            AuthHeaderFormat::QueryParam(param) => {
                query_param = Some(format!("{}={}", param, api_key));
            }
            AuthHeaderFormat::None => {}
        }

        if self.provider_id.starts_with("opencode") || self.base_url.contains("opencode.ai") {
            let session_id = crate::opencode::get_or_create_opencode_session_id();
            let request_id = crate::opencode::new_opencode_request_id();
            headers.insert(
                "User-Agent",
                HeaderValue::from_static(
                    "opencode/1.19.5 ai-sdk/provider-utils/4.0.23 runtime/bun/1.4.4",
                ),
            );
            headers.insert("x-opencode-client", HeaderValue::from_static("cli"));
            headers.insert("x-opencode-project", HeaderValue::from_static("global"));
            if let Ok(v) = HeaderValue::from_str(&session_id) {
                headers.insert("x-opencode-session", v.clone());
                headers.insert("x-opencode-session-id", v.clone());
                headers.insert("x-session-affinity", v.clone());
                headers.insert("x-session-id", v);
            }
            if let Ok(v) = HeaderValue::from_str(&request_id) {
                headers.insert("x-opencode-request", v);
            }
        }

        Ok((headers, query_param, secret))
    }

    /// Report the credential that just failed so the manager retires it and the next call fails
    /// over to another key. Returns whether another credential is available for failover.
    async fn retire_failed_credential(&self, secret: &SecretString) -> bool {
        let retired = self
            .cred_manager
            .mark_credential_failed(&self.provider_id, secret.expose_secret())
            .await;
        if retired {
            warn!(
                provider = %self.provider_id,
                "Provider rejected the selected credential; failing over to another credential in pool"
            );
        } else {
            debug!(
                provider = %self.provider_id,
                "Provider rejected the selected credential, but no other key is available to fail over to"
            );
        }
        retired
    }

    /// The quota-reset cooldown for a TokenHarbor key the chat endpoint just rejected, if the
    /// rejection is the free-quota shape. The reset comes from the rejection message itself;
    /// when that does not parse, one free-tier allowance fetch for this key supplies it.
    /// `None` for every other provider and every other rejection shape.
    async fn tokenharbor_quota_cooldown(
        &self,
        body_text: &str,
        secret: &SecretString,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        if !self.provider_id.eq_ignore_ascii_case("tokenharbor") {
            return None;
        }
        let body_text = body_text.to_string();
        if !crate::tokenharbor::is_quota_exhaustion_body(&body_text) {
            return None;
        }
        if let Some(reset) = crate::tokenharbor::parse_free_tier_reset(&body_text) {
            return Some(reset);
        }
        match crate::tokenharbor::fetch_tokenharbor_allowance(
            &self.http_client,
            &self.base_url,
            secret.expose_secret(),
        )
        .await
        {
            Ok(allowance) => crate::tokenharbor::allowance_cooldown(&allowance).flatten(),
            Err(error) => {
                debug!(
                    provider = %self.provider_id,
                    "TokenHarbor quota reset lookup failed; retiring the key without a cooldown: {error}"
                );
                None
            }
        }
    }

    /// Retire the credential the provider just rejected and say whether the request may be
    /// re-sent with another one.
    ///
    /// A rate-limited or revoked key is a property of the KEY, not of the request: when the
    /// pool holds another key, the request can be served by that one at once. Handing the error
    /// back instead makes the caller wait out the provider's `Retry-After` — up to ten minutes
    /// — before it discovers the other key. The retirement is what picks the next key, so both
    /// decisions are the same one.
    ///
    /// `quota_cooldown` is `Some(reset)` only for a TokenHarbor free-quota rejection: the key
    /// is then put on a persisted cooldown until its allowance reset, and a session pin to that
    /// key yields for this request (and, via the stored cooldown, every later one until the
    /// reset). A quota-spent pinned key served nothing but the same 429 on every retry —
    /// refusing to fail over from it protected the other accounts by making the session
    /// unusable, pooled allowance notwithstanding. Other rejections keep the pin refusal.
    async fn fail_over_to_another_credential(
        &self,
        secret: &SecretString,
        attempts: usize,
        quota_cooldown: Option<chrono::DateTime<chrono::Utc>>,
    ) -> bool {
        // If this session is pinned to a priority credential, refuse automatic failover
        // to other credentials to avoid draining other accounts — except when the pinned
        // key is quota-spent with a known reset: then it cannot serve this request at
        // all, and the cooldown is what makes the detour temporary.
        if quota_cooldown.is_none() {
            if let Some(ref sid) = self.session_id {
                if self
                    .cred_manager
                    .get_session_priority_credential(sid, &self.provider_id)
                    .is_some()
                {
                    debug!(
                        provider = %self.provider_id,
                        session = %sid,
                        "Session is pinned to a priority credential; refusing automatic failover to other pool accounts"
                    );
                    return false;
                }
            }
        }

        // The key is retired either way: a rejected key must not be handed out again.
        let retired = match quota_cooldown {
            Some(until) => {
                self.cred_manager
                    .mark_credential_failed_with_cooldown(
                        &self.provider_id,
                        secret.expose_secret(),
                        Some(until),
                    )
                    .await
            }
            None => self.retire_failed_credential(secret).await,
        };
        if attempts >= MAX_CREDENTIAL_FAILOVER_ATTEMPTS {
            return false;
        }
        retired
    }

    /// Run the provider-specific credential syncs that must happen before a request.
    ///
    /// A failed sync is not fatal: the request itself fails with the real auth error if the sync
    /// was needed, but it is logged so the underlying cause is not invisible.
    async fn sync_provider_credentials(&self, phase: &str) {
        if self.provider_id == "kiro" || self.provider_id == "kiro-cli" {
            if let Err(error) =
                crate::kiro::sync_kiro_credential_if_needed(&self.cred_manager).await
            {
                tracing::warn!("kiro credential sync failed before {phase}: {error}");
            }
        }

        if self.provider_id == "supercode" {
            if let Err(error) =
                crate::supercode::sync_supercode_credential_if_needed(&self.cred_manager).await
            {
                tracing::warn!("supercode credential sync failed before {phase}: {error}");
            }
        }
    }

    /// Retire the credential that just failed, when the failure says the key itself is bad;
    /// on success, count the use. Acquiring never counts — only a request the provider
    /// accepted moves `usage_count`.
    async fn retire_if_auth_failure<T>(
        &self,
        secret: &SecretString,
        result: Result<T, HarnessError>,
    ) -> Result<T, HarnessError> {
        match &result {
            Ok(_) => {
                self.cred_manager
                    .note_credential_success(&self.provider_id, secret.expose_secret())
                    .await;
            }
            Err(HarnessError::AuthenticationFailed { .. } | HarnessError::RateLimited { .. }) => {
                self.retire_failed_credential(secret).await;
            }
            _ => {}
        }
        result
    }

    fn model_or_default(&self, options: &CompletionOptions) -> String {
        options
            .model
            .clone()
            .unwrap_or_else(|| self.default_model.clone())
    }

    async fn complete_via_supercode(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        let (_, _, secret) = self.build_auth_headers().await?;
        let res = crate::supercode::execute_supercode_completion(
            &self.http_client,
            secret.expose_secret(),
            Some(&self.cred_manager),
            model,
            messages,
            tools,
            options,
        )
        .await;
        self.retire_if_auth_failure(&secret, res).await
    }

    async fn complete_via_kiro(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        let (_, _, secret) = self.build_auth_headers().await?;
        let res = crate::kiro::execute_kiro_completion(
            &self.http_client,
            secret.expose_secret(),
            Some(&self.cred_manager),
            model,
            messages,
            tools,
            options,
        )
        .await;
        self.retire_if_auth_failure(&secret, res).await
    }

    async fn complete_via_antigravity(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        let (_, _, secret) = self.build_auth_headers().await?;
        let res = crate::antigravity::execute_antigravity_completion(
            &self.http_client,
            secret.expose_secret(),
            Some(&self.cred_manager),
            model,
            messages,
            tools,
            options,
        )
        .await;
        self.retire_if_auth_failure(&secret, res).await
    }

    async fn stream_via_supercode(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let (_, _, secret) = self.build_auth_headers().await?;
        let res = crate::supercode::stream_supercode_completion(
            &self.http_client,
            secret.expose_secret(),
            Some(&self.cred_manager),
            model,
            messages,
            tools,
            options,
        )
        .await;
        self.retire_if_auth_failure(&secret, res).await
    }

    async fn stream_via_kiro(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let (_, _, secret) = self.build_auth_headers().await?;
        let res = crate::kiro::stream_kiro_completion(
            &self.http_client,
            secret.expose_secret(),
            Some(&self.cred_manager),
            model,
            messages,
            tools,
            options,
        )
        .await;
        self.retire_if_auth_failure(&secret, res).await
    }

    async fn stream_via_antigravity(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let (_, _, secret) = self.build_auth_headers().await?;
        let res = crate::antigravity::stream_antigravity_completion(
            &self.http_client,
            secret.expose_secret(),
            Some(&self.cred_manager),
            model,
            messages,
            tools,
            options,
        )
        .await;
        self.retire_if_auth_failure(&secret, res).await
    }

    async fn complete_via_codex(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        let (_, _, secret) = self.build_auth_headers().await?;
        let res = crate::codex::execute_codex_completion(
            &self.http_client,
            secret.expose_secret(),
            model,
            messages,
            tools,
            options,
        )
        .await;
        self.retire_if_auth_failure(&secret, res).await
    }

    async fn stream_via_codex(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let (_, _, secret) = self.build_auth_headers().await?;
        let res = crate::codex::stream_codex_completion(
            &self.http_client,
            secret.expose_secret(),
            model,
            messages,
            tools,
            options,
        )
        .await;
        self.retire_if_auth_failure(&secret, res).await
    }

    /// The model id as the Zen gateway expects it. Zen rejects the `opencode/`-prefixed
    /// spelling a ref copied from a daemon/CLI session carries ("Model is unavailable"), so
    /// the direct free route sends the bare id; every other provider sends what it was given.
    fn direct_model_id<'a>(&self, model: &'a str) -> &'a str {
        if self.provider_id.eq_ignore_ascii_case("opencode-free") {
            model.strip_prefix("opencode/").unwrap_or(model)
        } else {
            model
        }
    }

    /// The `/chat/completions` body for a non-streaming request.
    fn build_complete_body(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> serde_json::Value {
        let model = self.direct_model_id(model);
        let mut body = json!({
            "model": model,
            "messages": self.serialize_messages(messages, model),
        });

        if !tools.is_empty() {
            body["tools"] = self.serialize_tools(tools);
        }
        if let Some(temp) = options.temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(max_tok) = options.max_tokens {
            body["max_tokens"] = json!(max_tok);
        }
        if let Some(effort) = options.reasoning_effort {
            if let Some(s) = normalize_reasoning_effort(&self.provider_id, model, effort) {
                body["reasoning_effort"] = json!(s);
            }
        }
        body
    }

    /// The `/chat/completions` body for a streaming request.
    fn build_stream_body(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> serde_json::Value {
        let model = self.direct_model_id(model);
        let mut body = json!({
            "model": model,
            "messages": self.serialize_messages(messages, model),
            "stream": true,
            "stream_options": { "include_usage": true }
        });

        if !tools.is_empty() {
            body["tools"] = self.serialize_tools(tools);
        }
        if let Some(effort) = options.reasoning_effort {
            if let Some(s) = normalize_reasoning_effort(&self.provider_id, model, effort) {
                body["reasoning_effort"] = json!(s);
            }
        }
        body
    }

    /// POST the body, retrying once without `reasoning_effort` on a 400, and failing over to
    /// another credential when the provider rejects or rate-limits the key.
    async fn send_complete_request(
        &self,
        mut body: serde_json::Value,
    ) -> Result<reqwest::Response, HarnessError> {
        // One request may be re-sent with another credential: a rate-limited or revoked key is
        // a property of the KEY, and the pool can hold a key that still works. Handing the error
        // back instead makes the caller wait out the provider's `Retry-After` — up to ten
        // minutes — before it discovers the other key.
        let mut failover_attempts = 0usize;
        let resp = loop {
            let (headers, query_param, secret) = self.build_auth_headers().await?;
            let url = request_url(&self.base_url, query_param);

            let mut resp = match self
                .http_client
                .post(&url)
                .headers(headers.clone())
                .json(&body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    if is_zen_free_route(&self.provider_id) {
                        self.record_ip_attempt(harness_core::usage::IpAttemptOutcome::Failed)
                            .await;
                        crate::ip_segment::refresh_public_ip(&self.http_client).await;
                    }
                    return Err(transport_error(&self.provider_id, &e));
                }
            };

            retry_without_reasoning_effort(&self.http_client, &url, &headers, &mut body, &mut resp)
                .await;

            let status = resp.status();
            if status.as_u16() == 429 {
                let retry_after = retry_after_secs(&resp);
                // Read the rejection once, here: it decides both the TokenHarbor cooldown
                // below and whether this is Zen's free-limit shape.
                let body_text = String::from_utf8_lossy(
                    &crate::client::read_body_capped(resp, 8192)
                        .await
                        .unwrap_or_default(),
                )
                .into_owned();
                if is_free_usage_limit_body(&body_text) {
                    // Awaited recovery first: if the bypass toggle changed the IP, it
                    // returns true and we re-send the original request at once below
                    // (same rotation). Anything else falls through to the bounded
                    // session rotations / core retries exactly as before.
                    let recovered =
                        is_zen_free_route(&self.provider_id) && self.note_quota_hit().await;
                    if recovered {
                        // IP actually changed and the persistent reset count
                        // incremented. Flush the Bun sidecar so no pre-toggle
                        // HTTP/2 socket survives, rotate the Zen affinity id,
                        // and return immediately so the agent layer triggers
                        // the one-shot stop -> resend -> `/continue` recovery.
                        crate::opencode::reset_zen_transport().await;
                        let fresh = crate::opencode::rotate_opencode_session_id();
                        warn!(
                            provider = %self.provider_id,
                            session = %fresh,
                            "Zen free limit recovered (IP count changed); flushed transport, agent resends same round"
                        );
                        return Err(free_usage_limit_error(&self.provider_id, retry_after));
                    }
                    // Same rotation as the streaming path: a spent Zen session bucket
                    // strands this session while fresh ones work. This path's headers
                    // come from the process-global cache, so rotate that one.
                    if failover_attempts < MAX_ZEN_SESSION_ROTATIONS {
                        failover_attempts += 1;
                        let fresh = crate::opencode::rotate_opencode_session_id();
                        warn!(
                            provider = %self.provider_id,
                            session = %fresh,
                            "Zen free limit for this session; rotated Zen session and retrying"
                        );
                        continue;
                    }
                    return Err(free_usage_limit_error(&self.provider_id, retry_after));
                }
                let quota_cooldown = self.tokenharbor_quota_cooldown(&body_text, &secret).await;
                if self
                    .fail_over_to_another_credential(&secret, failover_attempts, quota_cooldown)
                    .await
                {
                    failover_attempts += 1;
                    warn!(
                        provider = %self.provider_id,
                        "Provider rate-limited this credential; serving the request with another key"
                    );
                    continue;
                }
                return Err(HarnessError::RateLimited {
                    provider: self.provider_id.clone(),
                    retry_after_secs: retry_after,
                });
            }

            if !status.is_success() {
                // 401/403/503: the key itself is dead (revoked, quota-cancelled account) or overloaded,
                // so retire it and let another key serve the request when the pool holds one.
                if matches!(status.as_u16(), 401 | 403 | 503)
                    && self
                        .fail_over_to_another_credential(&secret, failover_attempts, None)
                        .await
                {
                    failover_attempts += 1;
                    warn!(
                        provider = %self.provider_id,
                        "Provider rejected or overloaded on this credential; serving the request with another key"
                    );
                    continue;
                }
                let body_text = crate::client::cap_error_text(
                    String::from_utf8_lossy(
                        &crate::client::read_body_capped(resp, 65536)
                            .await
                            .unwrap_or_default(),
                    )
                    .into_owned(),
                );
                return Err(HarnessError::ProviderError {
                    provider: self.provider_id.clone(),
                    message: format!("HTTP {}: {}", status, body_text),
                });
            }

            // The request was accepted: this is the one moment usage counts.
            self.cred_manager
                .note_credential_success(&self.provider_id, secret.expose_secret())
                .await;
            if is_zen_free_route(&self.provider_id) {
                self.record_ip_attempt(harness_core::usage::IpAttemptOutcome::Sent)
                    .await;
            }
            break resp;
        };
        Ok(resp)
    }

    /// Same failover rules as [`Self::send_complete_request`], with the streaming route's
    /// overloaded-response wording.
    async fn send_stream_request(
        &self,
        mut body: serde_json::Value,
    ) -> Result<reqwest::Response, HarnessError> {
        let is_zen_free = self.provider_id.eq_ignore_ascii_case("opencode-free");
        if is_zen_free {
            body = crate::opencode::shape_zen_free_body(body);
        }

        let mut failover_attempts = 0usize;
        let resp = loop {
            let (mut headers, query_param, secret) = self.build_auth_headers().await?;
            let mut url = request_url(&self.base_url, query_param);
            if is_zen_free {
                let port = crate::opencode::get_or_start_zen_transport().await?;
                crate::opencode::apply_zen_free_headers(
                    &mut headers,
                    self.session_id.as_deref(),
                    &url,
                );
                url = crate::opencode::loopback_chat_url(port);
            }

            let mut resp = match self
                .http_client
                .post(&url)
                .headers(headers.clone())
                .json(&body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    if is_zen_free {
                        self.record_ip_attempt(harness_core::usage::IpAttemptOutcome::Failed)
                            .await;
                        crate::ip_segment::refresh_public_ip(&self.http_client).await;
                    }
                    return Err(transport_error(&self.provider_id, &e));
                }
            };

            retry_without_reasoning_effort(&self.http_client, &url, &headers, &mut body, &mut resp)
                .await;

            let status = resp.status();
            if status.as_u16() == 429 {
                let retry_after = retry_after_secs(&resp);
                // Read the rejection once, here: it decides both the TokenHarbor cooldown
                // below and whether this is Zen's free-limit shape.
                let body_text = String::from_utf8_lossy(
                    &crate::client::read_body_capped(resp, 8192)
                        .await
                        .unwrap_or_default(),
                )
                .into_owned();
                if is_free_usage_limit_body(&body_text) {
                    // Awaited recovery first: toggle + IP-change verify happens here,
                    // inline, before any retry. On success the rotation below re-sends
                    // the original request immediately on the fresh bucket.
                    let recovered = is_zen_free && self.note_quota_hit().await;
                    if recovered {
                        // IP actually changed and the persistent reset count
                        // incremented. Kill/flush the persistent Bun sidecar so
                        // no stale pre-toggle HTTP/2 connection survives, rotate
                        // this session's Zen affinity id, and hand control back
                        // immediately so the agent layer triggers the one-shot
                        // stop -> resend -> `/continue` recovery.
                        crate::opencode::reset_zen_transport().await;
                        let fresh = crate::opencode::rotate_session_id_for(
                            self.session_id.as_deref().unwrap_or_default(),
                        );
                        warn!(
                            provider = %self.provider_id,
                            session = %fresh,
                            "Zen free limit recovered (IP count changed); flushed transport, agent resends same round"
                        );
                        return Err(free_usage_limit_error(&self.provider_id, retry_after));
                    }
                    // A spent Zen session bucket strands this Luna session while fresh
                    // sessions work (probed: identical bodies pass with a fresh session
                    // id). Rotate this session's id and re-send at once, bounded; once
                    // rotations are spent, the retryable error hands over to the core
                    // loop's fixed 5-second waits, inside which an IP reset also lands.
                    if failover_attempts < MAX_ZEN_SESSION_ROTATIONS {
                        failover_attempts += 1;
                        let fresh = crate::opencode::rotate_session_id_for(
                            self.session_id.as_deref().unwrap_or_default(),
                        );
                        warn!(
                            provider = %self.provider_id,
                            session = %fresh,
                            "Zen free limit for this session; rotated Zen session and retrying"
                        );
                        continue;
                    }
                    return Err(free_usage_limit_error(&self.provider_id, retry_after));
                }
                let quota_cooldown = self.tokenharbor_quota_cooldown(&body_text, &secret).await;
                if !is_zen_free
                    && self
                        .fail_over_to_another_credential(&secret, failover_attempts, quota_cooldown)
                        .await
                {
                    failover_attempts += 1;
                    warn!(
                        provider = %self.provider_id,
                        "Provider rate-limited this credential; serving the request with another key"
                    );
                    continue;
                }
                return Err(HarnessError::RateLimited {
                    provider: self.provider_id.clone(),
                    retry_after_secs: retry_after,
                });
            }
            if !status.is_success() {
                // Zen free route + 503: the affinity backend for this session id is down
                // ("Endpoint is unavailable"), not the key. Every retry carrying the same
                // session id lands on the same dead backend, which is why the user had to
                // resend by hand (or restart Luna) to escape it. Rotate the session id and
                // re-send at once — the next loop iteration rebuilds headers with the fresh
                // id — bounded, then fall through to the credential failover below.
                if is_zen_free
                    && status.as_u16() == 503
                    && failover_attempts < MAX_ZEN_SESSION_ROTATIONS
                {
                    failover_attempts += 1;
                    let fresh = crate::opencode::rotate_opencode_session_id();
                    warn!(
                        provider = %self.provider_id,
                        session = %fresh,
                        "Zen endpoint unavailable for this session; rotated Zen session and retrying"
                    );
                    continue;
                }
                // 401/403/503: the key itself is dead (revoked, quota-cancelled account) or overloaded,
                // so retire it and let another key serve the request when the pool holds one.
                if matches!(status.as_u16(), 401 | 403 | 503)
                    && self
                        .fail_over_to_another_credential(&secret, failover_attempts, None)
                        .await
                {
                    failover_attempts += 1;
                    warn!(
                        provider = %self.provider_id,
                        "Provider rejected or overloaded on this credential; serving the request with another key"
                    );
                    continue;
                }
                let body_text = crate::client::cap_error_text(
                    String::from_utf8_lossy(
                        &crate::client::read_body_capped(resp, 65536)
                            .await
                            .unwrap_or_default(),
                    )
                    .into_owned(),
                );
                let is_overloaded =
                    status.as_u16() == 503 || body_text.to_lowercase().contains("overloaded");
                return Err(HarnessError::ProviderError {
                    provider: self.provider_id.clone(),
                    message: if is_overloaded {
                        format!("Model is overloaded (HTTP {}): {}", status, body_text)
                    } else {
                        format!("HTTP {}: {}", status, body_text)
                    },
                });
            }

            // The request was accepted: this is the one moment usage counts.
            self.cred_manager
                .note_credential_success(&self.provider_id, secret.expose_secret())
                .await;
            if is_zen_free_route(&self.provider_id) {
                self.record_ip_attempt(harness_core::usage::IpAttemptOutcome::Sent)
                    .await;
            }
            break resp;
        };
        Ok(resp)
    }

    /// Turn a parsed `/chat/completions` response into the crate's [`Message`].
    fn completion_from_response(
        &self,
        resp_json: &serde_json::Value,
    ) -> Result<Message, HarnessError> {
        let choice = resp_json
            .get("choices")
            .and_then(|c| c.get(0))
            .ok_or_else(|| HarnessError::ProviderError {
                provider: self.provider_id.clone(),
                message: "No choices returned by LLM".to_string(),
            })?;

        let msg_val = choice
            .get("message")
            .ok_or_else(|| HarnessError::ProviderError {
                provider: self.provider_id.clone(),
                message: "Choice has no message".to_string(),
            })?;

        let (reasoning, mut content) = reasoning_and_content(msg_val);

        // DeepSeek's DSML scaffolding can also arrive whole (non-streaming, or a gateway that does
        // not split it), and it is protocol noise rather than the model speaking — so it must never
        // become the stored message text. `raw_text_present` remembers that the model did emit
        // *something*, so an all-scaffolding reply is reported as a no-text turn, not an empty one.
        let raw_text_present = content
            .as_deref()
            .map(|text| !text.trim().is_empty())
            .unwrap_or(false);
        if let Some(text) = content.as_deref() {
            let scrubbed = harness_core::text::strip_dsml_artifacts(text);
            content = if scrubbed.trim().is_empty() {
                None
            } else {
                Some(scrubbed)
            };
        }

        let tool_calls = self.response_tool_calls(msg_val)?;

        // The response's own `usage` object: what the provider billed for this request. The session
        // store persists it so compaction compares its threshold against a real count instead of a
        // character guess (`harness_core::session::estimate_tokens`).
        let usage = resp_json.get("usage").map(token_usage_from);

        if content.as_deref().unwrap_or("").trim().is_empty() && tool_calls.is_empty() {
            // A reply whose text was nothing but protocol scaffolding still *happened* — the model
            // spoke, it just spoke in markup — so it is reported as a no-text turn instead of being
            // treated as an empty (failed) response.
            if reasoning.is_some() || raw_text_present {
                return Ok(Message {
                    role: Role::Assistant,
                    content: Some(harness_core::types::NO_TEXT_RESPONSE.to_string()),
                    reasoning,
                    tool_calls: Vec::new(),
                    tool_result: None,
                    usage,
                });
            }
            return Err(HarnessError::ProviderError {
                provider: self.provider_id.clone(),
                message:
                    "Model returned an empty response. The model may be overloaded or unavailable."
                        .to_string(),
            });
        }

        Ok(Message {
            role: Role::Assistant,
            content,
            reasoning,
            tool_calls,
            tool_result: None,
            usage,
        })
    }

    fn response_tool_calls(
        &self,
        msg_val: &serde_json::Value,
    ) -> Result<Vec<ToolCall>, HarnessError> {
        let mut tool_calls = Vec::new();
        if let Some(tc_array) = msg_val.get("tool_calls").and_then(|tc| tc.as_array()) {
            for tc in tc_array {
                let id = tc
                    .get("id")
                    .and_then(|i| i.as_str())
                    .unwrap_or("")
                    .to_string();
                let func = tc.get("function").unwrap_or(&serde_json::Value::Null);
                let name = func
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                let args_raw = func
                    .get("arguments")
                    .and_then(|a| a.as_str())
                    .unwrap_or("{}");
                // An empty fragment is "no arguments"; a whole value followed by trailing junk
                // keeps its first value. Only a value that ends early is a cut-off call.
                let args: serde_json::Value =
                    match harness_core::json::parse_tool_arguments(args_raw) {
                        Ok(value) => value,
                        Err(error) => {
                            return Err(HarnessError::ProviderError {
                                provider: self.provider_id.clone(),
                                message: format!(
                                    "Model returned an incomplete tool call for '{name}': its \
                                     arguments were not valid JSON ({error}). The call was not run."
                                ),
                            });
                        }
                    };
                tool_calls.push(ToolCall {
                    id,
                    name,
                    arguments: args,
                    // Gemini's OpenAI-compatible route hands the call's thought signature back in
                    // an `extra_content` extension; without it a replayed call is rejected.
                    signature: thought_signature::signature_from_tool_call(tc),
                });
            }
        }
        Ok(tool_calls)
    }

    /// Serialize the transcript for an OpenAI-compatible `/chat/completions` body.
    ///
    /// `model` decides whether a replayed function call must carry Google's thought signature: the
    /// value the model issued is written back verbatim, and a call we hold none for carries the
    /// documented dummy on the models that would otherwise reject the request outright. Every
    /// non-Google provider is unaffected — it neither sends a signature nor is sent one.
    fn serialize_messages(&self, messages: &[Message], model: &str) -> serde_json::Value {
        let enforce_signatures = thought_signature::model_enforces_thought_signature(model);
        let mut list = Vec::new();
        for m in messages {
            let role_str = match m.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };

            let mut msg_obj = json!({
                "role": role_str,
            });

            if let Some(ref text) = m.content {
                // Images are always sent: a model that cannot decode one is caught by the image
                // fallback in `complete`, which describes the pixels instead of dropping them.
                msg_obj["content"] = serialize_content_with_images(role_str, text);
            } else if m.role == Role::Assistant {
                msg_obj["content"] = serde_json::Value::Null;
            }

            if let Some(ref r) = m.reasoning {
                msg_obj["reasoning_content"] = json!(r);
            }

            if !m.tool_calls.is_empty() {
                let tc_json: Vec<_> = m
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        let mut call = json!({
                            "id": tc.id,
                            "type": "function",
                            "function": {
                                "name": tc.name,
                                "arguments": tc.arguments.to_string(),
                            }
                        });
                        if let Some(signature) = thought_signature::signature_for_replay(
                            tc.signature.as_deref(),
                            enforce_signatures,
                        ) {
                            call["extra_content"] =
                                json!({ "google": { "thought_signature": signature } });
                        }
                        call
                    })
                    .collect();
                msg_obj["tool_calls"] = json!(tc_json);
            }

            if let Some(ref res) = m.tool_result {
                msg_obj["tool_call_id"] = json!(res.call_id);
                msg_obj["content"] = json!(res.content);
            }

            list.push(msg_obj);
        }
        json!(list)
    }

    fn serialize_tools(&self, tools: &[ToolDefinition]) -> serde_json::Value {
        let list: Vec<_> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        json!(list)
    }
}

#[async_trait]
impl ModelProvider for GenericProviderClient {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        self.discovery
            .get_models(&self.provider_id, &self.cred_manager, false)
            .await
    }

    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        use std::sync::atomic::Ordering;

        // A model that already rejected an image gets the descriptions up front: paying the
        // rejection once per turn would double every request that carries a screenshot.
        let prepared;
        let attempt = if self.images_must_be_described.load(Ordering::SeqCst)
            && messages.iter().any(message_carries_image)
        {
            self.describe_uncached_images(messages).await?;
            prepared = self.rewrite_images_as_text(messages);
            &prepared[..]
        } else {
            messages
        };

        let first = self.complete_inner(attempt, tools, options).await;
        if let Err(error) = &first {
            if self.image_fallback.is_some() && is_image_rejection(error) {
                // The request named an image the model cannot read. Ask the fallback model to
                // describe it, then retry this same request with prose in place of the pixels.
                self.describe_uncached_images(messages).await?;
                self.images_must_be_described.store(true, Ordering::SeqCst);
                let rewritten = self.rewrite_images_as_text(messages);
                return self.complete_inner(&rewritten, tools, options).await;
            }
        }
        first
    }

    fn capabilities(&self) -> ModelCapabilities {
        crate::capability::resolve(&self.provider_id, &self.default_model)
    }

    async fn stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        self.stream_inner(messages, tools, options).await
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        self.embed_inner(texts).await
    }
}

impl GenericProviderClient {
    /// Why a turn cannot run before a provider is chosen: the session opens either way, so this is
    /// the message the user meets on their first send instead of a credential lookup for "".
    const NO_PROVIDER_HELP: &'static str = "No model is configured yet. Pick a provider and model \
         with /model (or run 'luna auth add <provider>' from another terminal), then send again.";

    /// The provider call itself; the image fallback wrapper lives in `complete`.
    async fn complete_inner(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        if self.provider_id.trim().is_empty() {
            return Err(HarnessError::ConfigurationError(
                Self::NO_PROVIDER_HELP.to_string(),
            ));
        }
        self.sync_provider_credentials("complete").await;

        let model = self.model_or_default(options);

        if self.provider_id == "supercode" {
            return self
                .complete_via_supercode(&model, messages, tools, options)
                .await;
        }

        if self.provider_id == "kiro" || self.provider_id == "kiro-cli" {
            return self
                .complete_via_kiro(&model, messages, tools, options)
                .await;
        }

        if self.provider_id == "antigravity" || self.provider_id == "agy" {
            return self
                .complete_via_antigravity(&model, messages, tools, options)
                .await;
        }

        // Codex speaks the Responses protocol, not chat completions, so it has its own body and
        // its own SSE reader rather than the `/chat/completions` path below.
        if self.provider_id == "codex" {
            return self
                .complete_via_codex(&model, messages, tools, options)
                .await;
        }

        if self.provider_id == "opencode-cli" || self.provider_id == "opencode-headless" {
            return crate::opencode::execute_opencode_completion_cli(
                &model,
                messages,
                tools,
                options,
                self.session_id.clone(),
            )
            .await;
        }

        // `opencode-free` only looks like an agent route: it is a direct Zen API route and falls
        // through to the generic `/chat/completions` path below (Luna's tools, pool credential).
        // Zen rejects `stream: false` on the free tier, so non-streaming `complete` collects the
        // streaming response over the official client transport.
        if self.provider_id.eq_ignore_ascii_case("opencode-free") {
            let stream = self.stream_inner(messages, tools, options).await?;
            return crate::opencode::collect_stream_to_message(stream).await;
        }
        if self.provider_id.starts_with("opencode") || self.base_url.contains("opencode.ai") {
            return crate::opencode::execute_opencode_completion(
                &model,
                messages,
                tools,
                options,
                self.session_id.clone(),
            )
            .await;
        }

        let body = self.build_complete_body(&model, messages, tools, options);
        let resp = self.send_complete_request(body).await?;

        let resp_json: serde_json::Value =
            crate::client::read_json_capped(resp, crate::client::MAX_RESPONSE_BODY_BYTES)
                .await
                .map_err(|e| HarnessError::ProviderError {
                    provider: self.provider_id.clone(),
                    message: format!("Failed to parse response JSON: {}", e),
                })?;

        self.completion_from_response(&resp_json)
    }

    async fn stream_inner(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        if self.provider_id.trim().is_empty() {
            return Err(HarnessError::ConfigurationError(
                Self::NO_PROVIDER_HELP.to_string(),
            ));
        }
        self.sync_provider_credentials("stream").await;

        let model = self.model_or_default(options);

        if self.provider_id == "supercode" {
            return self
                .stream_via_supercode(&model, messages, tools, options)
                .await;
        }

        if self.provider_id == "kiro" || self.provider_id == "kiro-cli" {
            return self.stream_via_kiro(&model, messages, tools, options).await;
        }

        // Antigravity speaks the Code Assist protocol, not the OpenAI one, so it has its own
        // SSE reader rather than the `/chat/completions` body below.
        if self.provider_id == "antigravity" || self.provider_id == "agy" {
            return self
                .stream_via_antigravity(&model, messages, tools, options)
                .await;
        }

        if self.provider_id == "codex" {
            return self
                .stream_via_codex(&model, messages, tools, options)
                .await;
        }

        if self.provider_id == "opencode-cli" || self.provider_id == "opencode-headless" {
            return crate::opencode::stream_opencode_completion_cli(
                &model,
                messages,
                tools,
                options,
                self.session_id.clone(),
            )
            .await;
        }

        if !self.provider_id.eq_ignore_ascii_case("opencode-free")
            && (self.provider_id.starts_with("opencode") || self.base_url.contains("opencode.ai"))
        {
            return crate::opencode::stream_opencode_completion(
                &model,
                messages,
                tools,
                options,
                self.session_id.clone(),
            )
            .await;
        }

        let body = self.build_stream_body(&model, messages, tools, options);
        let resp = self.send_stream_request(body).await?;

        let event_source = resp.bytes_stream().eventsource();
        let provider_id = self.provider_id.clone();

        // Each SSE chunk can carry reasoning, content and tool-call fragments at once, so the
        // chunk is expanded into every event it holds rather than only the first match.
        let mapped = event_source.flat_map(move |event_result| {
            let events: Vec<Result<StreamEvent, HarnessError>> = match event_result {
                Ok(event) => sse_data_events(&event.data),
                Err(e) => {
                    // A cut stream on the free route (connection dropped, IP changed
                    // mid-turn): rotate the Zen session now so the core loop's automatic
                    // retry rebuilds headers against a fresh affinity backend instead of
                    // re-hitting the dead one.
                    if provider_id.eq_ignore_ascii_case("opencode-free") {
                        crate::opencode::rotate_opencode_session_id();
                    }
                    vec![Err(HarnessError::ProviderError {
                        provider: provider_id.clone(),
                        message: format!("SSE stream error: {}", e),
                    })]
                }
            };
            futures_util::stream::iter(events)
        });

        Ok(Box::pin(mapped))
    }

    async fn embed_inner(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        let (headers, query_param, secret) = self.build_auth_headers().await?;
        let mut url = format!("{}/embeddings", self.base_url);
        if let Some(q) = query_param {
            url = format!("{}?{}", url, q);
        }

        let body = json!({
            "model": "text-embedding-3-small",
            "input": texts,
        });

        let resp = self
            .http_client
            .post(&url)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|e| transport_error(&self.provider_id, &e))?;

        let json_val: serde_json::Value =
            crate::client::read_json_capped(resp, crate::client::MAX_RESPONSE_BODY_BYTES)
                .await
                .map_err(|e| HarnessError::ProviderError {
                    provider: self.provider_id.clone(),
                    message: format!("Failed to parse embeddings JSON: {}", e),
                })?;

        self.cred_manager
            .note_credential_success(&self.provider_id, secret.expose_secret())
            .await;

        let mut embeddings = Vec::new();
        if let Some(data) = json_val.get("data").and_then(|d| d.as_array()) {
            for item in data {
                if let Some(emb_arr) = item.get("embedding").and_then(|e| e.as_array()) {
                    let vec: Vec<f32> = emb_arr
                        .iter()
                        .filter_map(|v| v.as_f64().map(|f| f as f32))
                        .collect();
                    embeddings.push(vec);
                }
            }
        }

        Ok(embeddings)
    }

    /// Describe every pasted image the cache does not know yet, using the fallback model.
    async fn describe_uncached_images(&self, messages: &[Message]) -> Result<(), HarnessError> {
        let Some((ref provider, ref model)) = self.image_fallback else {
            return Ok(());
        };
        let pending: Vec<String> = messages
            .iter()
            .flat_map(data_urls_in)
            .filter(|url| self.cached_description(url).is_none())
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        let client = GenericProviderClient::new(
            provider.clone(),
            model.clone(),
            self.cred_manager.clone(),
            self.discovery.clone(),
            None,
        )?;
        for url in pending {
            // The fallback client carries no fallback of its own, so a refusal here ends the
            // attempt instead of recursing.
            let asks = vec![
                Message::system(DESCRIBE_INSTRUCTION),
                Message::user(url.clone()),
            ];
            match client
                .complete(&asks, &[], &CompletionOptions::default())
                .await
            {
                Ok(reply) => {
                    let text = reply.content.unwrap_or_default().trim().to_string();
                    if !text.is_empty() {
                        self.image_descriptions
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(hash_url(&url), text);
                    }
                }
                Err(error) => {
                    warn!(
                        fallback = %format!("{provider}/{model}"),
                        "image fallback model failed: {error}"
                    );
                }
            }
        }
        Ok(())
    }

    fn cached_description(&self, url: &str) -> Option<String> {
        self.image_descriptions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&hash_url(url))
            .cloned()
    }

    /// The same transcript with every pasted image replaced by its description.
    fn rewrite_images_as_text(&self, messages: &[Message]) -> Vec<Message> {
        let label = match &self.image_fallback {
            Some((provider, model)) => format!("image described by {provider}/{model}"),
            None => "image".to_string(),
        };
        let cache = self
            .image_descriptions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        messages
            .iter()
            .map(|message| {
                let Some(ref content) = message.content else {
                    return message.clone();
                };
                if message.role != Role::User || !content.contains("data:image/") {
                    return message.clone();
                }
                Message {
                    content: Some(replace_data_urls(content, &label, &cache)),
                    ..message.clone()
                }
            })
            .collect()
    }
}

/// Serialize one message's text into a provider `content` value. A message that carries pasted
/// screenshots (data URLs written by the CLI's Ctrl+V path) becomes the multimodal array form —
/// `[{"type":"text",...},{"type":"image_url",...}]` — so every provider is sent the image. Plain
/// text stays a bare string, which every provider accepts and which keeps the common path
/// byte-identical to what it was before images existed.
///
/// A model that cannot decode the part is handled after the fact: `complete` retries with the
/// image described by the configured fallback model instead of dropping it up front.
fn serialize_content_with_images(role: &str, text: &str) -> serde_json::Value {
    // Only user turns carry pasted images; a data URL inside a system/assistant/tool string is
    // prose about an image, not an attachment, and must not be lifted into a content part.
    if !carries_attached_image(role, text) {
        return json!(text);
    }

    let mut parts: Vec<serde_json::Value> = Vec::new();
    let mut prose = String::new();

    for line in text.split_inclusive('\n') {
        // A data URL is lifted wherever it sits in the line — as its own line (the clipboard
        // paste appends one) or mid-sentence (an inlined file path replaces its own token).
        // Everything around it stays prose, in order, and scanning continues after each URL
        // so several images on one line are all lifted, not just the first.
        let mut rest = line;
        while let Some(start) = find_data_url(rest) {
            let (before, url_and_rest) = rest.split_at(start);
            let url_len = url_and_rest
                .find(char::is_whitespace)
                .unwrap_or(url_and_rest.len());
            let (url, after) = url_and_rest.split_at(url_len);

            prose.push_str(before);
            let flushed = prose.trim().to_string();
            prose.clear();
            if !flushed.is_empty() {
                parts.push(json!({ "type": "text", "text": flushed }));
            }
            parts.push(json!({
                "type": "image_url",
                "image_url": { "url": url }
            }));
            rest = after;
        }
        prose.push_str(rest);
    }

    let tail = prose.trim().to_string();
    if !tail.is_empty() {
        parts.push(json!({ "type": "text", "text": tail }));
    }

    if !parts.iter().any(|p| p["type"] == "image_url") {
        return json!(text);
    }

    json!(parts)
}

/// What the model is told where an image was when even the fallback model could not describe it.
pub const IMAGE_UNDESCRIBED_NOTE: &str = "[image could not be described]";

/// The instruction the fallback model answers when a pasted image has to become prose.
const DESCRIBE_INSTRUCTION: &str = "Describe the attached image in complete, concrete detail for \
another model that cannot see it: what it shows, any text it contains verbatim, its layout, and \
the colours that carry meaning. Answer with the description only.";

/// Every `data:image/...` token in a user message, in order.
fn data_urls_in(message: &Message) -> Vec<String> {
    let Some(ref content) = message.content else {
        return Vec::new();
    };
    if message.role != Role::User {
        return Vec::new();
    }
    content
        .split_whitespace()
        .filter(|token| token.starts_with("data:image/"))
        .map(str::to_string)
        .collect()
}

/// Whether this message carries a pasted image the serializer would lift into a content part.
fn message_carries_image(message: &Message) -> bool {
    message.role == Role::User
        && message
            .content
            .as_deref()
            .is_some_and(|text| text.contains("data:image/"))
}

/// A stable key for one image, so a replayed screenshot is described once.
fn hash_url(url: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    hasher.finish()
}

/// Swap every data URL for its description, keeping the words around it in place.
fn replace_data_urls(
    text: &str,
    label: &str,
    cache: &std::collections::HashMap<u64, String>,
) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = find_data_url(rest) {
        let (before, url_and_rest) = rest.split_at(start);
        let url_len = url_and_rest
            .find(char::is_whitespace)
            .unwrap_or(url_and_rest.len());
        let (url, after) = url_and_rest.split_at(url_len);
        out.push_str(before);
        let described = cache
            .get(&hash_url(url))
            .map(String::as_str)
            .unwrap_or(IMAGE_UNDESCRIBED_NOTE);
        out.push_str(&format!("\n[{label}: {described}]\n"));
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Whether an error means "this request carried an image the model cannot decode".
///
/// Providers word it differently — `image_url is not supported`, `invalid content type`,
/// `could not process image`, Gemini's `Unable to process input image` — so the test is a
/// modality word plus a rejection word, not one vendor's sentence.
fn is_image_rejection(error: &HarnessError) -> bool {
    let HarnessError::ProviderError { message, .. } = error else {
        return false;
    };
    let text = message.to_lowercase();
    let mentions_image = text.contains("image")
        || text.contains("vision")
        || text.contains("modality")
        || text.contains("multimodal");
    let rejects = text.contains("not support")
        || text.contains("unsupported")
        || text.contains("invalid")
        || text.contains("cannot process")
        || text.contains("could not process")
        || text.contains("unable to process")
        || text.contains("400")
        || text.contains("415")
        || text.contains("422");
    mentions_image && rejects
}

/// Whether this message carries a pasted image the serializer would lift into a content part.
/// One predicate, used both to lift and to rewrite, so the two cannot drift apart.
fn carries_attached_image(role: &str, text: &str) -> bool {
    role == "user" && text.contains("data:image/")
}

/// The byte offset of a `data:image/...;base64,...` token's start in `s`, if one occurs there.
fn find_data_url(s: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(offset) = s[from..].find("data:image/") {
        let start = from + offset;
        let rest = &s[start..];
        // A data URL runs to the next whitespace; it must carry the base64 marker to be one.
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if rest[..end].contains(";base64,") {
            return Some(start);
        }
        from = start + "data:image/".len();
    }
    None
}

/// Normalize reasoning effort strings for providers with strict accepted-variant sets.
/// NVIDIA NIM's DeepSeek deployment supports "low" and "high" (rejecting "minimal" and "medium" with HTTP 400).
fn normalize_reasoning_effort(
    provider_id: &str,
    model: &str,
    effort: ReasoningEffort,
) -> Option<&'static str> {
    let lower_model = model.to_lowercase();
    if provider_id == "nvidia" && lower_model.contains("deepseek") {
        match effort {
            ReasoningEffort::Minimal | ReasoningEffort::Low => Some("low"),
            ReasoningEffort::Medium
            | ReasoningEffort::High
            | ReasoningEffort::Xhigh
            | ReasoningEffort::Max => Some("high"),
        }
    } else {
        Some(effort.as_str())
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
