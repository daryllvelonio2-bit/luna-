use eventsource_stream::Eventsource;
use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use harness_core::approval::{ApprovalDecision, ApprovalRequest};
use harness_core::session::heuristic_tokens;
use harness_core::types::{CompletionOptions, Message, StreamEvent, TokenUsage, ToolDefinition};
use harness_core::{ClarifyRequest, HarnessError};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::task::{Context, Poll};

#[derive(Clone)]
struct ActiveOpencodeSession {
    service_url: String,
    session_id: String,
    client: reqwest::Client,
    headers: HeaderMap,
    persistent_session: bool,
}

static ACTIVE_OPENCODE_SESSIONS: OnceLock<Mutex<HashMap<String, ActiveOpencodeSession>>> =
    OnceLock::new();

fn active_sessions_map() -> &'static Mutex<HashMap<String, ActiveOpencodeSession>> {
    ACTIVE_OPENCODE_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_active_session(entry: ActiveOpencodeSession) {
    if let Ok(mut map) = active_sessions_map().lock() {
        map.insert(entry.session_id.clone(), entry);
    }
}

fn take_active_session(session_id: &str) -> Option<ActiveOpencodeSession> {
    active_sessions_map()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(session_id))
}

async fn abort_session_only(entry: ActiveOpencodeSession) {
    let abort_url = format!(
        "{}/api/session/{}/abort",
        entry.service_url, entry.session_id
    );
    let _ = entry
        .client
        .post(&abort_url)
        .headers(entry.headers)
        .timeout(std::time::Duration::from_millis(1_500))
        .send()
        .await;
}

async fn abort_and_delete_session(entry: ActiveOpencodeSession) {
    let abort_url = format!(
        "{}/api/session/{}/abort",
        entry.service_url, entry.session_id
    );
    let _ = entry
        .client
        .post(&abort_url)
        .headers(entry.headers.clone())
        .timeout(std::time::Duration::from_millis(1_500))
        .send()
        .await;

    let clean_url = format!("{}/api/session/{}", entry.service_url, entry.session_id);
    let _ = entry
        .client
        .delete(&clean_url)
        .headers(entry.headers)
        .timeout(std::time::Duration::from_millis(1_500))
        .send()
        .await;
}

/// Abort (and delete ephemeral) any in-flight native OpenCode sessions before Luna exits.
pub async fn shutdown_active_opencode_sessions() {
    let entries: Vec<ActiveOpencodeSession> = active_sessions_map()
        .lock()
        .ok()
        .map(|mut map| map.drain().map(|(_, v)| v).collect())
        .unwrap_or_default();
    if entries.is_empty() {
        return;
    }
    let mut handles = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.persistent_session {
            handles.push(tokio::spawn(abort_session_only(entry)));
        } else {
            handles.push(tokio::spawn(abort_and_delete_session(entry)));
        }
    }
    for handle in handles {
        let _ = handle.await;
    }
}

struct NativeOpencodeStream {
    rx: tokio::sync::mpsc::Receiver<Result<StreamEvent, HarnessError>>,
    session_id: String,
    pump_handle: Option<tokio::task::JoinHandle<()>>,
}

impl futures_util::Stream for NativeOpencodeStream {
    type Item = Result<StreamEvent, HarnessError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

impl Drop for NativeOpencodeStream {
    fn drop(&mut self) {
        if let Some(handle) = self.pump_handle.take() {
            handle.abort();
        }
        if let Some(entry) = take_active_session(&self.session_id) {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                if entry.persistent_session {
                    rt.spawn(abort_session_only(entry));
                } else {
                    rt.spawn(abort_and_delete_session(entry));
                }
            }
        }
    }
}

use super::form::{
    form_value_for_answer, form_value_from_raw, parse_opencode_form_to_clarify, FormFieldMapping,
    SKIPPED_ANSWER,
};
use super::models::parse_opencode_model_ref;
use super::prompt::OpencodePrompt;
use super::service::{base64_encode, OpencodeServiceInfo};
use super::session_store::{
    persist_opencode_session_sync, plan_opencode_session_with_daemon, PendingSessionSync,
    StreamReplyTracker,
};
use super::tools::normalize_tool_arguments;
use super::ui::{get_ui_bridge, OpencodeUiBridge};
use super::usage::{add_usage, session_total_usage, step_context_usage};

/// Permissions handed to the OpenCode session Luna drives.
///
/// Luna brings its own tools, so OpenCode's Code Mode must stay off. With `execute` available the
/// model writes JavaScript to reach the filesystem instead of calling the session's tools and
/// skills, which is what made every turn look the same. The rule goes last because the last
/// matching rule wins; denying `execute` also removes the MCP tools reachable only through it.
pub(super) fn session_permissions(is_yolo: bool) -> serde_json::Value {
    let mut rules = if is_yolo {
        vec![json!({ "action": "*", "resource": "*", "effect": "allow" })]
    } else {
        vec![
            json!({ "action": "*", "resource": "*", "effect": "allow" }),
            json!({ "action": "edit", "resource": "*", "effect": "ask" }),
            json!({ "action": "write", "resource": "*", "effect": "ask" }),
            json!({ "action": "patch", "resource": "*", "effect": "ask" }),
            json!({ "action": "delete", "resource": "*", "effect": "ask" }),
            json!({ "action": "shell", "resource": "*", "effect": "ask" }),
            json!({ "action": "terminal", "resource": "*", "effect": "ask" }),
            json!({ "action": "bash", "resource": "*", "effect": "ask" }),
        ]
    };
    rules.push(json!({ "action": "execute", "resource": "*", "effect": "deny" }));
    serde_json::Value::Array(rules)
}

/// How long the SSE pump may hear nothing at all from OpenCode before it gives up.
///
/// Mirrors the providers' default request timeout (`catalog::DEFAULT_TIMEOUT_SECS`):
/// a healthy turn emits events continuously, and while a permission or form prompt is
/// waiting on the user — or a tool OpenCode called is still running, where silence is a
/// long command such as a timer or a build — the pump does not apply this deadline at
/// all (see `NativeStreamState::deadline_suspended`). Without a bound, an event this
/// build does not recognise as terminal left the web/TUI turn loading forever on an
/// idle socket.
const NATIVE_STREAM_INACTIVITY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Everything the event loop needs to talk back to the session it is reading.
struct NativeStreamContext {
    service_url: String,
    session_id: String,
    /// The Luna session this completion belongs to, when the provider was bound to one.
    /// Permission/form prompts are tagged with it so a multi-session host (the web
    /// server) can route the prompt to the session whose turn is waiting.
    luna_session_id: Option<String>,
    client: reqwest::Client,
    headers: HeaderMap,
    /// Luna's own size for the messages this call was handed, in heuristic tokens.
    ///
    /// OpenCode prepends its own system prompt and tool definitions and runs its own inner
    /// loop, so the per-step usage it reports is the size of *its* prompt (OpenCode overhead
    /// plus this transcript), not Luna's. Shown on the gauge and compared against the fold
    /// bar, it read ~20k where a direct-API provider showed the same conversation at ~13k,
    /// and tripped auto-compact against a unit the fold boundary never planned in. The
    /// context channel therefore carries this estimate; OpenCode's reported totals still
    /// ride `Completed` for the ledger.
    context_estimate: u32,
    /// True when this OpenCode session is persisted across turns in `opencode_sessions.db`.
    /// Persistent sessions must not be deleted at turn end, and bill from summed per-step usage
    /// of this turn rather than the daemon's session-wide cumulative `session.usage.updated`.
    persistent_session: bool,
}

/// Active child (subagent) session tracked from OpenCode `session.created` events.
#[derive(Debug, Default)]
struct ChildSessionState {
    id: String,
    depth: usize,
    tool_names: HashMap<String, String>,
    tool_inputs: HashMap<String, serde_json::Value>,
    active_tools: usize,
    last_text: String,
    last_activity: String,
}

/// The running state of one native stream: usage, finish reason and tool-call assembly.
struct NativeStreamState {
    last_usage: Option<TokenUsage>,
    total_usage: Option<TokenUsage>,
    turn_step_usage: Option<TokenUsage>,
    last_finish_reason: Option<String>,
    ended_successfully: bool,
    /// A terminal error was already sent downstream; the end-of-stream salvage must
    /// not follow it with a synthetic `Completed`.
    terminal_error_sent: bool,
    /// A permission/form prompt is waiting on the user; the inactivity deadline is
    /// suspended while this is set, because silence is the user thinking, not a wedge.
    awaiting_user_input: bool,
    /// Tool calls OpenCode started but has not yet reported success or failure for.
    /// Silence while one runs is the command working, not a wedge, so the inactivity
    /// deadline is suspended while this is non-zero.
    active_tools: usize,
    saw_deltas: bool,
    reply_tracker: StreamReplyTracker,
    tool_names: HashMap<String, String>,
    tool_inputs: HashMap<String, serde_json::Value>,
    /// OpenCode child sessions (subagents) rooted under this stream's session.
    children: HashMap<String, ChildSessionState>,
    /// Child sessions currently executing (`session.created` / `execution.started`
    /// until `execution.succeeded` / `failed` / `interrupted`).
    open_children: HashSet<String>,
}

impl NativeStreamState {
    fn new() -> Self {
        Self {
            last_usage: None,
            total_usage: None,
            turn_step_usage: None,
            last_finish_reason: Some("stop".to_string()),
            ended_successfully: false,
            terminal_error_sent: false,
            awaiting_user_input: false,
            active_tools: 0,
            saw_deltas: false,
            reply_tracker: StreamReplyTracker::default(),
            tool_names: HashMap::new(),
            tool_inputs: HashMap::new(),
            children: HashMap::new(),
            open_children: HashSet::new(),
        }
    }

    /// Whether the pump must not apply its inactivity deadline right now: a prompt is
    /// waiting on the user, a tool OpenCode called is still running, or a child
    /// subagent session is currently active.
    fn deadline_suspended(&self) -> bool {
        self.awaiting_user_input || self.active_tools > 0 || !self.open_children.is_empty()
    }
}

/// Whether the event loop should keep reading or stop after an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

fn native_auth_headers(service: &OpencodeServiceInfo) -> HeaderMap {
    let mut auth_headers = HeaderMap::new();
    if let Some(ref pwd) = service.password {
        let auth_str = format!(
            "Basic {}",
            base64_encode(format!("opencode:{}", pwd).as_bytes())
        );
        if let Ok(val) = HeaderValue::from_str(&auth_str) {
            auth_headers.insert(AUTHORIZATION, val);
        }
    }
    auth_headers
}

/// Step 1: establish the SSE stream first so no events are missed.
async fn connect_event_stream(
    http_client: &reqwest::Client,
    service: &OpencodeServiceInfo,
    auth_headers: &HeaderMap,
) -> Result<reqwest::Response, HarnessError> {
    let sse_url = format!("{}/api/event", service.url.trim_end_matches('/'));
    let sse_resp = http_client
        .get(&sse_url)
        .headers(auth_headers.clone())
        .send()
        .await
        .map_err(|e| HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("Failed to connect to OpenCode event stream: {}", e),
        })?;

    if !sse_resp.status().is_success() {
        let status = sse_resp.status();
        let body = crate::client::cap_error_text(
            String::from_utf8_lossy(
                &crate::client::read_body_capped(sse_resp, 65536)
                    .await
                    .unwrap_or_default(),
            )
            .into_owned(),
        );
        return Err(HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("OpenCode event stream returned HTTP {}: {}", status, body),
        });
    }

    Ok(sse_resp)
}

/// Step 2: create the per-completion session and return its id.
async fn create_native_session(
    http_client: &reqwest::Client,
    service: &OpencodeServiceInfo,
    auth_headers: &HeaderMap,
    cwd: &str,
    provider_id: &str,
    model_id: &str,
) -> Result<String, HarnessError> {
    let mut ses_headers = auth_headers.clone();
    ses_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(dir_val) = HeaderValue::from_str(cwd) {
        ses_headers.insert("x-opencode-directory", dir_val);
    }

    let is_yolo = get_ui_bridge()
        .map(|b| b.allow_all.load(Ordering::SeqCst))
        .unwrap_or(false);

    let permissions_payload = session_permissions(is_yolo);

    let create_session_url = format!("{}/api/session", service.url.trim_end_matches('/'));
    let create_payload = json!({
        "model": {
            "providerID": provider_id,
            "id": model_id
        },
        "permissions": permissions_payload
    });

    let ses_res = http_client
        .post(&create_session_url)
        .headers(ses_headers.clone())
        .json(&create_payload)
        .send()
        .await
        .map_err(|e| HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("Failed to create OpenCode session: {}", e),
        })?;

    if !ses_res.status().is_success() {
        let status = ses_res.status();
        let body = crate::client::cap_error_text(
            String::from_utf8_lossy(
                &crate::client::read_body_capped(ses_res, 65536)
                    .await
                    .unwrap_or_default(),
            )
            .into_owned(),
        );
        return Err(HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!(
                "OpenCode session creation failed (HTTP {}): {}",
                status, body
            ),
        });
    }

    let ses_json: serde_json::Value =
        crate::client::read_json_capped(ses_res, crate::client::MAX_RESPONSE_BODY_BYTES)
            .await
            .map_err(|e| {
                HarnessError::SerializationError(format!("Failed to parse session JSON: {}", e))
            })?;

    Ok(ses_json
        .get("data")
        .and_then(|d| d.get("id"))
        .and_then(|i| i.as_str())
        .ok_or_else(|| HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: "Missing session ID in OpenCode response".to_string(),
        })?
        .to_string())
}

/// Step 3: post the prompt, deleting a newly-created ephemeral session if the service rejects it.
#[allow(clippy::too_many_arguments)]
async fn send_native_prompt(
    http_client: &reqwest::Client,
    service: &OpencodeServiceInfo,
    auth_headers: &HeaderMap,
    cwd: &str,
    session_id: &str,
    prompt: OpencodePrompt,
    provider_id: &str,
    model_id: &str,
    delete_on_error: bool,
) -> Result<(), HarnessError> {
    let mut ses_headers = auth_headers.clone();
    ses_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(dir_val) = HeaderValue::from_str(cwd) {
        ses_headers.insert("x-opencode-directory", dir_val);
    }

    let prompt_url = format!(
        "{}/api/session/{}/prompt",
        service.url.trim_end_matches('/'),
        session_id
    );
    let mut prompt_payload = json!({
        "text": prompt.text,
        "model": {
            "providerID": provider_id,
            "id": model_id
        }
    });
    if !prompt.files.is_empty() {
        prompt_payload["files"] = json!(prompt.files);
    }

    let prompt_res = http_client
        .post(&prompt_url)
        .headers(ses_headers)
        .json(&prompt_payload)
        .send()
        .await
        .map_err(|e| HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("Failed to post prompt to OpenCode: {}", e),
        })?;

    if !prompt_res.status().is_success() {
        let status = prompt_res.status();
        let body = crate::client::cap_error_text(
            String::from_utf8_lossy(
                &crate::client::read_body_capped(prompt_res, 65536)
                    .await
                    .unwrap_or_default(),
            )
            .into_owned(),
        );
        if delete_on_error {
            let clean_url = format!(
                "{}/api/session/{}",
                service.url.trim_end_matches('/'),
                session_id
            );
            let clean_client = http_client.clone();
            let clean_headers = auth_headers.clone();
            tokio::spawn(async move {
                let _ = clean_client
                    .delete(&clean_url)
                    .headers(clean_headers)
                    .send()
                    .await;
            });
        }
        return Err(HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("OpenCode prompt failed (HTTP {}): {}", status, body),
        });
    }

    Ok(())
}

pub async fn native_opencode_stream(
    http_client: &reqwest::Client,
    service: &OpencodeServiceInfo,
    model: &str,
    messages: &[Message],
    _tools: &[ToolDefinition],
    options: &CompletionOptions,
    luna_session_id: Option<String>,
) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
    let auth_headers = native_auth_headers(service);

    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());

    let (provider_id, model_id) = parse_opencode_model_ref(model);

    let plan = plan_opencode_session_with_daemon(
        http_client,
        Some(service),
        messages,
        options,
        luna_session_id.as_deref(),
    )
    .await;
    let persistent_session = plan.pending_sync.is_some();
    let reused_session = plan.resume_session_id.is_some();

    let sse_resp = connect_event_stream(http_client, service, &auth_headers).await?;
    let session_id = match plan.resume_session_id {
        Some(existing_id) => existing_id,
        None => {
            create_native_session(
                http_client,
                service,
                &auth_headers,
                &cwd,
                &provider_id,
                &model_id,
            )
            .await?
        }
    };
    send_native_prompt(
        http_client,
        service,
        &auth_headers,
        &cwd,
        &session_id,
        plan.prompt,
        &provider_id,
        &model_id,
        !reused_session,
    )
    .await?;

    // 4. Transform SSE Events
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamEvent, HarnessError>>(100);
    let mut clean_headers = auth_headers.clone();
    clean_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let session_id_for_stream = session_id.clone();
    let ctx = NativeStreamContext {
        service_url: service.url.trim_end_matches('/').to_string(),
        session_id,
        luna_session_id,
        client: http_client.clone(),
        headers: clean_headers,
        context_estimate: heuristic_tokens(messages),
        persistent_session,
    };

    register_active_session(ActiveOpencodeSession {
        service_url: ctx.service_url.clone(),
        session_id: ctx.session_id.clone(),
        client: ctx.client.clone(),
        headers: ctx.headers.clone(),
        persistent_session,
    });

    let pending_sync = plan.pending_sync;
    let pump_handle = tokio::spawn(async move {
        let session_id = ctx.session_id.clone();
        run_native_event_pump(sse_resp, tx, &ctx, pending_sync).await;
        if let Some(entry) = take_active_session(&session_id) {
            if !entry.persistent_session {
                abort_and_delete_session(entry).await;
            }
        }
    });

    Ok(Box::pin(NativeOpencodeStream {
        rx,
        session_id: session_id_for_stream,
        pump_handle: Some(pump_handle),
    }))
}

/// Read the SSE stream to its end, dispatching every event that belongs to this session.
async fn run_native_event_pump(
    sse_resp: reqwest::Response,
    tx: tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    ctx: &NativeStreamContext,
    pending_sync: Option<PendingSessionSync>,
) {
    let mut event_source = sse_resp.bytes_stream().eventsource();
    // `session.usage.updated` reports the running totals for the whole OpenCode session. This
    // connection creates a fresh session per completion, so the newest figure is this call's
    // total and belongs in the ledger; it is *not* the size of the context, which is what the
    // last step reported and what the gauge shows.
    let mut state = NativeStreamState::new();

    loop {
        // Silence while a prompt waits on the user, or while a called tool is still
        // running, is expected; silence otherwise means the execution ended (or
        // wedged) without an event this build treats as terminal. Fail the stream
        // instead of leaving the turn loading forever.
        let next_item = if state.deadline_suspended() {
            event_source.next().await
        } else {
            match tokio::time::timeout(NATIVE_STREAM_INACTIVITY_TIMEOUT, event_source.next()).await
            {
                Ok(item) => item,
                Err(_) => {
                    state.terminal_error_sent = true;
                    let _ = tx
                        .send(Err(HarnessError::ProviderError {
                            provider: "opencode".to_string(),
                            message: format!(
                                "OpenCode stream inactivity timeout: no event for {}s",
                                NATIVE_STREAM_INACTIVITY_TIMEOUT.as_secs()
                            ),
                        }))
                        .await;
                    break;
                }
            }
        };
        let Some(item) = next_item else { break };
        match item {
            Ok(event) => {
                let data_str = event.data.trim();
                if data_str.is_empty() || data_str == "[DONE]" {
                    continue;
                }
                let Ok(parsed) = serde_json::from_str::<serde_json::Value>(data_str) else {
                    continue;
                };
                let ev_type = parsed.get("type").and_then(|t| t.as_str()).unwrap_or("");
                let data = parsed.get("data").unwrap_or(&serde_json::Value::Null);
                if matches!(ev_type, "session.created" | "session.next.created") {
                    if handle_session_created(&parsed, data, &tx, &mut state, ctx).await
                        == Flow::Stop
                    {
                        break;
                    }
                    continue;
                }
                let Some(ev_sid) = event_session_id(&parsed, data) else {
                    continue;
                };
                if ev_sid == ctx.session_id {
                    if handle_native_event(ev_type, data, &tx, &mut state, ctx).await == Flow::Stop
                    {
                        break;
                    }
                } else if state.children.contains_key(ev_sid) {
                    let child_id = ev_sid.to_string();
                    if handle_child_event(ev_type, data, &child_id, &tx, &mut state, ctx).await
                        == Flow::Stop
                    {
                        break;
                    }
                }
            }

            Err(e) => {
                state.terminal_error_sent = true;
                let _ = tx
                    .send(Err(HarnessError::ProviderError {
                        provider: "opencode".to_string(),
                        message: format!("OpenCode SSE error: {}", e),
                    }))
                    .await;
                break;
            }
        }
    }

    if state.ended_successfully && !state.terminal_error_sent && !tx.is_closed() {
        let final_reply = state.reply_tracker.final_content();
        persist_opencode_session_sync(pending_sync, Some(&ctx.session_id), &final_reply);
    } else if !state.ended_successfully && !state.terminal_error_sent && state.saw_deltas {
        let usage = if ctx.persistent_session {
            state
                .turn_step_usage
                .clone()
                .or_else(|| state.last_usage.clone())
        } else {
            state.total_usage.or(state.last_usage)
        };
        let _ = tx
            .send(Ok(StreamEvent::Completed {
                finish_reason: state.last_finish_reason,
                usage,
            }))
            .await;
    }
}

/// The session an event belongs to, in any of the spellings this route is known to use.
fn event_session_id<'a>(
    parsed: &'a serde_json::Value,
    data: &'a serde_json::Value,
) -> Option<&'a str> {
    data.get("sessionID")
        .or_else(|| data.get("sessionId"))
        .or_else(|| data.get("session_id"))
        .or_else(|| data.get("session").and_then(|s| s.get("id")))
        .or_else(|| {
            data.get("form")
                .and_then(|f| f.get("sessionID").or_else(|| f.get("sessionId")))
        })
        .or_else(|| parsed.get("sessionID").or_else(|| parsed.get("sessionId")))
        .and_then(|s| s.as_str())
}

fn event_parent_id<'a>(
    parsed: &'a serde_json::Value,
    data: &'a serde_json::Value,
) -> Option<&'a str> {
    data.get("parentID")
        .or_else(|| data.get("parentId"))
        .or_else(|| data.get("parent_id"))
        .or_else(|| {
            data.get("info")
                .and_then(|i| i.get("parentID").or_else(|| i.get("parentId")))
        })
        .or_else(|| {
            data.get("session")
                .and_then(|s| s.get("parentID").or_else(|| s.get("parentId")))
        })
        .or_else(|| parsed.get("parentID").or_else(|| parsed.get("parentId")))
        .and_then(|s| s.as_str())
}

fn format_subagent_goal(agent: Option<&str>, title: Option<&str>, depth: usize) -> String {
    let clean_title = title.map(str::trim).filter(|t| !t.is_empty());
    let clean_agent = agent.map(str::trim).filter(|a| !a.is_empty());
    let base = match (clean_agent, clean_title) {
        (Some(a), Some(t)) => format!("[{a}] {t}"),
        (None, Some(t)) => t.to_string(),
        (Some(a), None) => format!("[{a}] Subagent"),
        (None, None) => "Subagent".to_string(),
    };
    if depth > 1 {
        format!("(depth {depth}) {base}")
    } else {
        base
    }
}

async fn handle_session_created(
    parsed: &serde_json::Value,
    data: &serde_json::Value,
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    state: &mut NativeStreamState,
    ctx: &NativeStreamContext,
) -> Flow {
    let Some(child_id) = event_session_id(parsed, data)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Flow::Continue;
    };
    let Some(parent_id) = event_parent_id(parsed, data)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Flow::Continue;
    };

    let depth = if parent_id == ctx.session_id {
        1
    } else if let Some(parent_child) = state.children.get(parent_id) {
        parent_child.depth + 1
    } else {
        return Flow::Continue;
    };

    let info = data.get("info").unwrap_or(data);
    let title = info
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let agent = info
        .get("agent")
        .and_then(|v| v.as_str())
        .or_else(|| {
            info.get("agent")
                .and_then(|a| a.get("name"))
                .and_then(|v| v.as_str())
        })
        .map(str::to_string);

    let goal = format_subagent_goal(agent.as_deref(), title.as_deref(), depth);
    let child = ChildSessionState {
        id: child_id.to_string(),
        depth,
        last_activity: "starting".to_string(),
        ..Default::default()
    };
    state.children.insert(child.id.clone(), child);
    state.open_children.insert(child_id.to_string());
    state.saw_deltas = true;

    if tx
        .send(Ok(StreamEvent::SubagentStarted {
            id: child_id.to_string(),
            goal,
            agent_session: Some(child_id.to_string()),
        }))
        .await
        .is_err()
    {
        return Flow::Stop;
    }
    Flow::Continue
}

async fn emit_child_progress(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    child_id: &str,
    activity: String,
    detail: Option<String>,
) -> Flow {
    if tx
        .send(Ok(StreamEvent::SubagentProgress {
            id: child_id.to_string(),
            activity,
            detail,
        }))
        .await
        .is_err()
    {
        return Flow::Stop;
    }
    Flow::Continue
}

async fn finish_child_session(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    state: &mut NativeStreamState,
    child_id: &str,
    ok: bool,
    summary: String,
) -> Flow {
    state.open_children.remove(child_id);
    if tx
        .send(Ok(StreamEvent::SubagentFinished {
            id: child_id.to_string(),
            ok,
            summary,
        }))
        .await
        .is_err()
    {
        return Flow::Stop;
    }
    Flow::Continue
}

async fn handle_child_event(
    ev_type: &str,
    data: &serde_json::Value,
    child_id: &str,
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    state: &mut NativeStreamState,
    ctx: &NativeStreamContext,
) -> Flow {
    state.awaiting_user_input = is_user_wait_event(ev_type);
    match ev_type {
        "form.created" | "session.form.created" | "session.next.form.created" => {
            handle_form_created(data, child_id, ctx);
            Flow::Continue
        }
        "permission.asked" | "session.permission.asked" | "session.next.permission.asked" => {
            handle_permission_asked(data, child_id, ctx);
            Flow::Continue
        }
        "session.execution.started" | "session.next.execution.started" => {
            state.open_children.insert(child_id.to_string());
            if let Some(child) = state.children.get_mut(child_id) {
                child.last_activity = "running".to_string();
            }
            emit_child_progress(tx, child_id, "running".to_string(), None).await
        }
        "session.execution.succeeded"
        | "session.next.execution.succeeded"
        | "session.idle"
        | "session.next.idle" => {
            let summary = state
                .children
                .get(child_id)
                .map(|c| c.last_text.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "completed".to_string());
            finish_child_session(tx, state, child_id, true, summary).await
        }
        "session.execution.interrupted" | "session.next.execution.interrupted" => {
            let msg = execution_interrupted_message(data);
            finish_child_session(tx, state, child_id, false, msg).await
        }
        "session.execution.failed"
        | "session.next.execution.failed"
        | "session.error"
        | "session.next.error" => {
            let msg = data
                .get("error")
                .and_then(|e| {
                    e.get("message")
                        .and_then(|m| m.as_str())
                        .map(str::to_string)
                        .or_else(|| Some(e.to_string()))
                })
                .unwrap_or_else(|| "Execution failed".to_string());
            finish_child_session(tx, state, child_id, false, msg).await
        }
        "session.tool.input.started" | "session.next.tool.input.started" => {
            if let (Some(child), Some(id)) = (state.children.get_mut(child_id), event_tool_id(data))
            {
                if let Some(name) = data
                    .get("name")
                    .or_else(|| data.get("tool"))
                    .and_then(|v| v.as_str())
                {
                    child.tool_names.insert(id.to_string(), name.to_string());
                }
            }
            Flow::Continue
        }
        "session.tool.input.ended" | "session.next.tool.input.ended" => {
            if let (Some(child), Some(id)) = (state.children.get_mut(child_id), event_tool_id(data))
            {
                if let Some(text) = data
                    .get("text")
                    .or_else(|| data.get("arguments"))
                    .and_then(|v| v.as_str())
                {
                    if let Ok(mut parsed_input) = serde_json::from_str::<serde_json::Value>(text) {
                        normalize_tool_arguments(&mut parsed_input);
                        child.tool_inputs.insert(id.to_string(), parsed_input);
                    }
                } else if let Some(mut input_obj) =
                    data.get("input").or_else(|| data.get("arguments")).cloned()
                {
                    normalize_tool_arguments(&mut input_obj);
                    child.tool_inputs.insert(id.to_string(), input_obj);
                }
            }
            Flow::Continue
        }
        "session.tool.called" | "session.next.tool.called" => {
            let id = event_tool_id(data).unwrap_or("");
            let name = {
                let Some(child) = state.children.get_mut(child_id) else {
                    return Flow::Continue;
                };
                child.active_tools += 1;
                let name = data
                    .get("name")
                    .or_else(|| data.get("tool"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| child.tool_names.get(id).cloned())
                    .unwrap_or_else(|| "tool".to_string());
                child.last_activity = format!("{name} running");
                name
            };
            emit_child_progress(tx, child_id, format!("{name} running"), None).await
        }
        "session.tool.success" | "session.next.tool.success" => {
            let id = event_tool_id(data).unwrap_or("");
            let name = {
                let Some(child) = state.children.get_mut(child_id) else {
                    return Flow::Continue;
                };
                child.active_tools = child.active_tools.saturating_sub(1);
                let name = data
                    .get("name")
                    .or_else(|| data.get("tool"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| child.tool_names.get(id).cloned())
                    .unwrap_or_else(|| "tool".to_string());
                child.last_activity = format!("{name} done");
                name
            };
            emit_child_progress(tx, child_id, format!("{name} done"), None).await
        }
        "session.tool.failed" | "session.next.tool.failed" => {
            let id = event_tool_id(data).unwrap_or("");
            let name = {
                let Some(child) = state.children.get_mut(child_id) else {
                    return Flow::Continue;
                };
                child.active_tools = child.active_tools.saturating_sub(1);
                let name = data
                    .get("name")
                    .or_else(|| data.get("tool"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| child.tool_names.get(id).cloned())
                    .unwrap_or_else(|| "tool".to_string());
                child.last_activity = format!("{name} failed");
                name
            };
            emit_child_progress(tx, child_id, format!("{name} failed"), None).await
        }
        "session.text.delta" | "session.next.text.delta" => {
            let Some(delta) = data.get("delta").and_then(|d| d.as_str()) else {
                return Flow::Continue;
            };
            if delta.is_empty() {
                return Flow::Continue;
            }
            let detail = {
                let Some(child) = state.children.get_mut(child_id) else {
                    return Flow::Continue;
                };
                child.last_text.push_str(delta);
                let newest = child
                    .last_text
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map(|l| l.trim().chars().take(60).collect::<String>());
                let next_activity = match &newest {
                    Some(line) => format!("streaming:{line}"),
                    None => "streaming".to_string(),
                };
                if child.last_activity == next_activity {
                    return Flow::Continue;
                }
                child.last_activity = next_activity;
                newest
            };
            emit_child_progress(tx, child_id, "streaming".to_string(), detail).await
        }
        "session.reasoning.delta" | "session.next.reasoning.delta" => {
            let Some(child) = state.children.get_mut(child_id) else {
                return Flow::Continue;
            };
            if child.last_activity == "thinking" {
                return Flow::Continue;
            }
            child.last_activity = "thinking".to_string();
            emit_child_progress(tx, child_id, "thinking".to_string(), None).await
        }
        _ => Flow::Continue,
    }
}

/// Whether this event leaves the turn waiting on the user (a permission or form prompt).
/// While one is outstanding the pump must not apply its inactivity deadline.
fn is_user_wait_event(ev_type: &str) -> bool {
    matches!(
        ev_type,
        "permission.asked"
            | "session.permission.asked"
            | "session.next.permission.asked"
            | "form.created"
            | "session.form.created"
            | "session.next.form.created"
    )
}

/// The tool-call id an event refers to, in any of the spellings this route is known to use.
fn event_tool_id(data: &serde_json::Value) -> Option<&str> {
    data.get("id")
        .or_else(|| data.get("callID"))
        .or_else(|| data.get("callId"))
        .and_then(|v| v.as_str())
}

fn event_tool_name(data: &serde_json::Value, id: &str, state: &NativeStreamState) -> String {
    data.get("name")
        .or_else(|| data.get("tool"))
        .and_then(|n| n.as_str())
        .map(|s| s.to_string())
        .or_else(|| state.tool_names.get(id).cloned())
        .unwrap_or_else(|| "tool".to_string())
}

async fn handle_native_event(
    ev_type: &str,
    data: &serde_json::Value,
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    state: &mut NativeStreamState,
    ctx: &NativeStreamContext,
) -> Flow {
    // A permission/form event means the turn now waits on the user; the next event of
    // any other kind means they answered (or OpenCode moved on) and the inactivity
    // deadline applies again.
    state.awaiting_user_input = is_user_wait_event(ev_type);
    match ev_type {
        "session.reasoning.delta" | "session.next.reasoning.delta" => {
            emit_reasoning_delta(tx, data, state).await
        }
        "session.text.delta" | "session.next.text.delta" => {
            emit_content_delta(tx, data, state).await
        }
        "session.tool.input.started" | "session.next.tool.input.started" => {
            record_tool_input_started(data, state);
            Flow::Continue
        }
        "session.tool.input.ended" | "session.next.tool.input.ended" => {
            record_tool_input_ended(data, state);
            Flow::Continue
        }
        "session.tool.called" | "session.next.tool.called" => {
            emit_tool_called(tx, data, state).await
        }
        "session.tool.success" | "session.next.tool.success" => {
            emit_tool_success(tx, data, state).await
        }
        "session.tool.failed" | "session.next.tool.failed" => {
            emit_tool_failed(tx, data, state).await
        }
        "session.step.ended" | "session.next.step.ended" => {
            handle_step_ended(tx, ev_type, data, state, ctx).await;
            Flow::Continue
        }
        "session.usage.updated" | "session.next.usage.updated" => {
            // Session-cumulative, not one request's prompt. Feeding it to the context gauge is
            // what pushed the readout past the window while an inner loop ran: every step's
            // prompt was added to the last.
            if let Some(usage) = session_total_usage(ev_type, data) {
                state.total_usage = Some(usage);
            }
            Flow::Continue
        }
        "session.execution.succeeded"
        | "session.next.execution.succeeded"
        | "session.idle"
        | "session.next.idle" => finish_native_stream(tx, state, ctx).await,
        "session.execution.failed" | "session.next.execution.failed" => {
            emit_execution_failed(tx, data, state).await
        }
        // This build's OpenCode ends a declined-permission (or otherwise cut) execution
        // with `execution.interrupted`, not `idle`: ignoring it left the pump reading a
        // stream that would never produce another event for this session.
        "session.execution.interrupted" | "session.next.execution.interrupted" => {
            emit_execution_interrupted(tx, data, state).await
        }
        "session.error" | "session.next.error" => emit_execution_failed(tx, data, state).await,
        "session.status" | "session.next.status" => {
            handle_session_status(tx, data, state, ctx).await
        }
        "form.created" | "session.form.created" | "session.next.form.created" => {
            handle_form_created(data, &ctx.session_id, ctx);
            Flow::Continue
        }
        "permission.asked" | "session.permission.asked" | "session.next.permission.asked" => {
            handle_permission_asked(data, &ctx.session_id, ctx);
            Flow::Continue
        }
        _ => Flow::Continue,
    }
}

async fn emit_reasoning_delta(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
) -> Flow {
    if let Some(delta) = data.get("delta").and_then(|d| d.as_str()) {
        if !delta.is_empty() {
            state.saw_deltas = true;
            state.reply_tracker.push_reasoning(delta);
            if tx
                .send(Ok(StreamEvent::ReasoningDelta(delta.to_string())))
                .await
                .is_err()
            {
                return Flow::Stop;
            }
        }
    }
    Flow::Continue
}

async fn emit_content_delta(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
) -> Flow {
    if let Some(delta) = data.get("delta").and_then(|d| d.as_str()) {
        if !delta.is_empty() {
            state.saw_deltas = true;
            state.reply_tracker.push_content(delta);
            if tx
                .send(Ok(StreamEvent::ContentDelta(delta.to_string())))
                .await
                .is_err()
            {
                return Flow::Stop;
            }
        }
    }
    Flow::Continue
}

fn record_tool_input_started(data: &serde_json::Value, state: &mut NativeStreamState) {
    if let Some(id) = event_tool_id(data) {
        if let Some(name) = data
            .get("name")
            .or_else(|| data.get("tool"))
            .and_then(|v| v.as_str())
        {
            state.tool_names.insert(id.to_string(), name.to_string());
        }
    }
}

fn record_tool_input_ended(data: &serde_json::Value, state: &mut NativeStreamState) {
    let Some(id) = event_tool_id(data) else {
        return;
    };
    if let Some(text) = data
        .get("text")
        .or_else(|| data.get("arguments"))
        .and_then(|v| v.as_str())
    {
        if let Ok(mut parsed_input) = serde_json::from_str::<serde_json::Value>(text) {
            normalize_tool_arguments(&mut parsed_input);
            state.tool_inputs.insert(id.to_string(), parsed_input);
        }
    } else if let Some(mut input_obj) = data.get("input").or_else(|| data.get("arguments")).cloned()
    {
        normalize_tool_arguments(&mut input_obj);
        state.tool_inputs.insert(id.to_string(), input_obj);
    }
}

async fn emit_tool_called(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
) -> Flow {
    let id = event_tool_id(data).unwrap_or("");
    let name = event_tool_name(data, id, state);
    let mut input = data
        .get("input")
        .or_else(|| data.get("arguments"))
        .cloned()
        .or_else(|| state.tool_inputs.get(id).cloned())
        .unwrap_or(serde_json::Value::Null);
    normalize_tool_arguments(&mut input);
    state.tool_inputs.insert(id.to_string(), input.clone());
    state.active_tools += 1;
    state.saw_deltas = true;
    state.reply_tracker.close_tool_segment();
    if tx
        .send(Ok(StreamEvent::ToolExecuting {
            name,
            arguments: input,
        }))
        .await
        .is_err()
    {
        return Flow::Stop;
    }
    Flow::Continue
}

async fn emit_tool_success(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
) -> Flow {
    let id = event_tool_id(data).unwrap_or("");
    let name = event_tool_name(data, id, state);
    let mut output = String::new();
    if let Some(content) = data.get("content").and_then(|c| c.as_array()) {
        for item in content {
            if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                output.push_str(text);
            }
        }
    }
    if output.is_empty() {
        if let Some(out) = data
            .get("output")
            .or_else(|| data.get("result"))
            .and_then(|o| o.as_str())
        {
            output.push_str(out);
        }
    }
    state.active_tools = state.active_tools.saturating_sub(1);
    state.saw_deltas = true;
    if tx
        .send(Ok(StreamEvent::ToolExecuted {
            name,
            output,
            is_error: false,
        }))
        .await
        .is_err()
    {
        return Flow::Stop;
    }
    Flow::Continue
}

async fn emit_tool_failed(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
) -> Flow {
    let id = event_tool_id(data).unwrap_or("");
    let name = event_tool_name(data, id, state);
    let error_msg = data
        .get("error")
        .map(|e| {
            if let Some(s) = e.as_str() {
                s.to_string()
            } else {
                e.to_string()
            }
        })
        .unwrap_or_else(|| "Tool failed".to_string());
    state.active_tools = state.active_tools.saturating_sub(1);
    state.saw_deltas = true;
    if tx
        .send(Ok(StreamEvent::ToolExecuted {
            name,
            output: error_msg,
            is_error: true,
        }))
        .await
        .is_err()
    {
        return Flow::Stop;
    }
    Flow::Continue
}

async fn handle_step_ended(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    ev_type: &str,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
    ctx: &NativeStreamContext,
) {
    if let Some(finish) = data
        .get("finish")
        .or_else(|| data.get("finishReason"))
        .or_else(|| data.get("reason"))
        .and_then(|f| f.as_str())
    {
        state.last_finish_reason = Some(finish.to_string());
    }
    if let Some(usage) = step_context_usage(ev_type, data) {
        add_usage(&mut state.turn_step_usage, &usage);
        state.last_usage = Some(usage.clone());
        // The gauge and the fold bar measure Luna's transcript, in the same unit the fold
        // boundary plans in — not OpenCode's prompt, which adds its own system prompt, tool
        // definitions and inner-loop growth on top of the same conversation. OpenCode's
        // reported step figure stays in `last_usage` as the billing fallback behind
        // `session_total_usage`.
        let context_usage = if ctx.context_estimate > 0 {
            TokenUsage::estimated(ctx.context_estimate, 0)
        } else {
            usage.clone()
        };
        let _ = tx.send(Ok(StreamEvent::Usage(context_usage.clone()))).await;
        if let Some(bridge) = get_ui_bridge() {
            if let Some(ref update_fn) = bridge.update_context_used_fn {
                let total_context = context_usage
                    .prompt_tokens
                    .saturating_add(context_usage.completion_tokens);
                if total_context > 0 {
                    update_fn(total_context);
                }
            }
        }
    }
}

/// Emit the completion event and stop reading: the turn succeeded.
async fn finish_native_stream(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    state: &mut NativeStreamState,
    ctx: &NativeStreamContext,
) -> Flow {
    state.ended_successfully = true;
    let usage = if ctx.persistent_session {
        state
            .turn_step_usage
            .clone()
            .or_else(|| state.last_usage.clone())
    } else {
        state
            .total_usage
            .clone()
            .or_else(|| state.last_usage.clone())
    };
    let _ = tx
        .send(Ok(StreamEvent::Completed {
            finish_reason: state.last_finish_reason.clone(),
            usage,
        }))
        .await;
    Flow::Stop
}

async fn emit_execution_failed(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
) -> Flow {
    state.terminal_error_sent = true;
    let err_msg = data
        .get("error")
        .map(|e| e.to_string())
        .unwrap_or_else(|| "Execution failed".to_string());
    let _ = tx
        .send(Err(HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("OpenCode execution failed: {}", err_msg),
        }))
        .await;
    Flow::Stop
}

/// The reason OpenCode cut the execution short (`user` / `shutdown` / `superseded` /
/// `inactivity`), or a plain fallback when the event carries none.
fn execution_interrupted_message(data: &serde_json::Value) -> String {
    let reason = data
        .get("reason")
        .and_then(|r| r.as_str())
        .filter(|r| !r.is_empty())
        .unwrap_or("interrupted");
    format!("OpenCode execution interrupted: {}", reason)
}

async fn emit_execution_interrupted(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
) -> Flow {
    state.terminal_error_sent = true;
    let _ = tx
        .send(Err(HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: execution_interrupted_message(data),
        }))
        .await;
    Flow::Stop
}

async fn handle_session_status(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    data: &serde_json::Value,
    state: &mut NativeStreamState,
    ctx: &NativeStreamContext,
) -> Flow {
    let status_type = data
        .get("status")
        .and_then(|s| s.get("type").or(Some(s)))
        .and_then(|t| t.as_str())
        .or_else(|| data.get("type").and_then(|t| t.as_str()));
    if status_type == Some("idle") && state.saw_deltas {
        return finish_native_stream(tx, state, ctx).await;
    }
    Flow::Continue
}

fn handle_form_created(data: &serde_json::Value, session_id: &str, ctx: &NativeStreamContext) {
    let form = data.get("form").unwrap_or(data);
    let form_id = form
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if form_id.is_empty() {
        return;
    }
    let (clarify_req, field_mappings) = parse_opencode_form_to_clarify(form);
    let bridge = get_ui_bridge();
    let luna_session_id = ctx.luna_session_id.clone();
    let client = ctx.client.clone();
    let reply_url = format!(
        "{}/api/session/{}/form/{}/reply",
        ctx.service_url, session_id, form_id
    );
    let cancel_url = format!(
        "{}/api/session/{}/form/{}",
        ctx.service_url, session_id, form_id
    );
    let post_headers = ctx.headers.clone();

    tokio::spawn(async move {
        submit_form_reply(
            clarify_req,
            field_mappings,
            bridge,
            luna_session_id,
            client,
            reply_url,
            cancel_url,
            post_headers,
        )
        .await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn submit_form_reply(
    clarify_req: ClarifyRequest,
    field_mappings: Vec<FormFieldMapping>,
    bridge: Option<OpencodeUiBridge>,
    luna_session_id: Option<String>,
    client: reqwest::Client,
    reply_url: String,
    cancel_url: String,
    post_headers: HeaderMap,
) {
    let maybe_resp = if let Some(bridge) = bridge {
        let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
        if bridge
            .clarify_tx
            .send((luna_session_id, clarify_req, resp_tx))
            .is_ok()
        {
            resp_rx.await.ok()
        } else {
            None
        }
    } else {
        None
    };

    let skipped = maybe_resp.as_ref().is_some_and(|resp| {
        resp.answers
            .iter()
            .any(|answer| answer.answer == SKIPPED_ANSWER)
    });

    let answer_obj = match maybe_resp {
        Some(resp) if !skipped => {
            let mut answer_obj = serde_json::Map::new();
            for (idx, mapping) in field_mappings.iter().enumerate() {
                let value = match resp.answers.get(idx) {
                    Some(answer) => form_value_for_answer(mapping, answer),
                    // No answer for this field: keep the form's first option rather than an
                    // empty, invalid value.
                    None => mapping
                        .option_values
                        .first()
                        .map(|first| form_value_from_raw(mapping, first)),
                };
                if let Some(value) = value {
                    answer_obj.insert(mapping.key.clone(), value);
                }
            }
            Some(answer_obj)
        }
        _ => None,
    };

    if let Some(answer_obj) = answer_obj.filter(|a| !a.is_empty()) {
        match client
            .post(&reply_url)
            .headers(post_headers)
            .json(&json!({ "answer": answer_obj }))
            .send()
            .await
        {
            Ok(res) if res.status().is_success() => {}
            Ok(res) => {
                let status = res.status();
                let body = crate::client::cap_error_text(
                    String::from_utf8_lossy(
                        &crate::client::read_body_capped(res, 65536)
                            .await
                            .unwrap_or_default(),
                    )
                    .into_owned(),
                );
                tracing::warn!("OpenCode form reply failed (HTTP {status}): {body}");
            }
            Err(error) => tracing::warn!("OpenCode form reply failed: {error}"),
        }
    } else {
        // Esc means "ask me nothing": cancel the form so the service resumes instead of waiting
        // on it forever.
        match client
            .delete(&cancel_url)
            .headers(post_headers)
            .query(&[("message", "skipped by the user")])
            .send()
            .await
        {
            Ok(res) if res.status().is_success() => {}
            Ok(res) => {
                let status = res.status();
                let body = crate::client::cap_error_text(
                    String::from_utf8_lossy(
                        &crate::client::read_body_capped(res, 65536)
                            .await
                            .unwrap_or_default(),
                    )
                    .into_owned(),
                );
                tracing::warn!("OpenCode form cancel failed (HTTP {status}): {body}");
            }
            Err(error) => tracing::warn!("OpenCode form cancel failed: {error}"),
        }
    }
}

fn handle_permission_asked(data: &serde_json::Value, session_id: &str, ctx: &NativeStreamContext) {
    let request_id = data
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if request_id.is_empty() {
        return;
    }
    let action = data
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("tool")
        .to_string();
    let resources: Vec<String> = data
        .get("resources")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let metadata = data
        .get("metadata")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let diff = metadata
        .get("diff")
        .and_then(|d| d.as_str())
        .map(|s| s.to_string());
    let target = metadata
        .get("filepath")
        .and_then(|f| f.as_str())
        .map(|s| s.to_string())
        .or_else(|| resources.first().cloned());

    let bridge = get_ui_bridge();
    let luna_session_id = ctx.luna_session_id.clone();
    let client = ctx.client.clone();
    let reply_url = format!(
        "{}/api/session/{}/permission/{}/reply",
        ctx.service_url, session_id, request_id
    );
    let post_headers = ctx.headers.clone();

    tokio::spawn(async move {
        submit_permission_decision(
            bridge,
            luna_session_id,
            client,
            reply_url,
            post_headers,
            action,
            request_id,
            target,
            diff,
            resources,
        )
        .await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn submit_permission_decision(
    bridge: Option<OpencodeUiBridge>,
    luna_session_id: Option<String>,
    client: reqwest::Client,
    reply_url: String,
    post_headers: HeaderMap,
    action: String,
    request_id: String,
    target: Option<String>,
    diff: Option<String>,
    resources: Vec<String>,
) {
    let is_yolo = bridge
        .as_ref()
        .map(|b| b.allow_all.load(Ordering::SeqCst))
        .unwrap_or(false);

    let decision = if is_yolo {
        "once"
    } else if let Some(bridge) = bridge {
        let arguments = if action == "shell" || action == "terminal" || action == "bash" {
            json!({ "command": target.clone().unwrap_or_default() })
        } else {
            json!({
                "path": target.clone().unwrap_or_default(),
                "diff": diff.clone().unwrap_or_default(),
                "action": action,
                "resources": resources,
            })
        };

        let approval_req = ApprovalRequest {
            tool: action,
            call_id: request_id,
            target,
            diff,
            arguments,
            fallback_reason: None,
            context: None,
        };

        let (dec_tx, dec_rx) = tokio::sync::oneshot::channel();
        if bridge
            .approval_tx
            .send((luna_session_id, approval_req, dec_tx))
            .is_ok()
        {
            match dec_rx.await {
                Ok(ApprovalDecision::Run) | Ok(ApprovalDecision::RunWithArguments(_)) => {
                    if bridge.allow_all.load(Ordering::SeqCst) {
                        "always"
                    } else {
                        "once"
                    }
                }
                _ => "reject",
            }
        } else {
            "reject"
        }
    } else {
        "reject"
    };

    let _ = client
        .post(&reply_url)
        .headers(post_headers)
        .json(&json!({ "decision": decision }))
        .send()
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx() -> NativeStreamContext {
        NativeStreamContext {
            service_url: "http://127.0.0.1:1".to_string(),
            session_id: "ses_test".to_string(),
            luna_session_id: Some("luna_session".to_string()),
            client: reqwest::Client::new(),
            headers: HeaderMap::new(),
            context_estimate: 0,
            persistent_session: false,
        }
    }

    type TestChannel = (
        tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
        tokio::sync::mpsc::Receiver<Result<StreamEvent, HarnessError>>,
    );

    fn test_channel() -> TestChannel {
        tokio::sync::mpsc::channel(100)
    }

    /// Regression: a declined permission ends the OpenCode execution with
    /// `execution.interrupted`. The pump used to ignore that event and read the SSE
    /// stream forever, leaving the Luna turn loading with no way out but a restart.
    #[tokio::test]
    async fn execution_interrupted_ends_the_stream_with_an_error() {
        for ev_type in [
            "session.execution.interrupted",
            "session.next.execution.interrupted",
        ] {
            let (tx, mut rx) = test_channel();
            let mut state = NativeStreamState::new();
            let ctx = test_ctx();
            let data = json!({ "sessionID": "ses_test", "reason": "user" });

            let flow = handle_native_event(ev_type, &data, &tx, &mut state, &ctx).await;

            assert_eq!(flow, Flow::Stop, "{ev_type} must be terminal");
            assert!(state.terminal_error_sent);
            match rx.recv().await {
                Some(Err(HarnessError::ProviderError { provider, message })) => {
                    assert_eq!(provider, "opencode");
                    assert!(
                        message.contains("interrupted") && message.contains("user"),
                        "unexpected message: {message}"
                    );
                }
                other => panic!("expected a provider error, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn session_error_ends_the_stream_with_an_error() {
        let (tx, mut rx) = test_channel();
        let mut state = NativeStreamState::new();
        let ctx = test_ctx();
        let data = json!({ "sessionID": "ses_test", "error": "boom" });

        let flow = handle_native_event("session.error", &data, &tx, &mut state, &ctx).await;

        assert_eq!(flow, Flow::Stop);
        assert!(state.terminal_error_sent);
        match rx.recv().await {
            Some(Err(HarnessError::ProviderError { message, .. })) => {
                assert!(message.contains("boom"), "unexpected message: {message}");
            }
            other => panic!("expected a provider error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn execution_succeeded_still_completes_the_stream() {
        let (tx, mut rx) = test_channel();
        let mut state = NativeStreamState::new();
        let ctx = test_ctx();
        let data = json!({ "sessionID": "ses_test" });

        let flow =
            handle_native_event("session.execution.succeeded", &data, &tx, &mut state, &ctx).await;

        assert_eq!(flow, Flow::Stop);
        assert!(!state.terminal_error_sent);
        match rx.recv().await {
            Some(Ok(StreamEvent::Completed { .. })) => {}
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    /// While a permission prompt is outstanding the pump's inactivity deadline is
    /// suspended; the first event after it clears the flag again.
    #[tokio::test]
    async fn permission_prompt_marks_the_turn_as_awaiting_the_user() {
        let (tx, _rx) = test_channel();
        let mut state = NativeStreamState::new();
        let ctx = test_ctx();
        let data = json!({
            "sessionID": "ses_test",
            "id": "per_test",
            "action": "shell",
            "resources": ["ls"],
            "metadata": {},
        });

        handle_native_event("session.permission.asked", &data, &tx, &mut state, &ctx).await;
        assert!(state.awaiting_user_input);

        let delta = json!({ "sessionID": "ses_test", "delta": "hi" });
        handle_native_event("session.text.delta", &delta, &tx, &mut state, &ctx).await;
        assert!(!state.awaiting_user_input);
    }

    /// A tool OpenCode called may legitimately emit nothing for over ten minutes (a
    /// timer, a sleep, a build): while one is running the inactivity deadline is
    /// suspended, and it applies again once every running tool reports back.
    #[tokio::test]
    async fn a_running_tool_suspends_the_inactivity_deadline() {
        let (tx, _rx) = test_channel();
        let mut state = NativeStreamState::new();
        let ctx = test_ctx();
        assert!(!state.deadline_suspended());

        // A stray success with nothing running must not underflow the count.
        let stray = json!({ "sessionID": "ses_test", "id": "call_stray" });
        handle_native_event("session.tool.success", &stray, &tx, &mut state, &ctx).await;
        assert_eq!(state.active_tools, 0);

        for id in ["call_1", "call_2"] {
            let called = json!({
                "sessionID": "ses_test",
                "id": id,
                "name": "bash",
                "input": { "command": "sleep 700" },
            });
            handle_native_event("session.tool.called", &called, &tx, &mut state, &ctx).await;
        }
        assert_eq!(state.active_tools, 2);
        assert!(state.deadline_suspended(), "silence is the command running");

        let done = json!({ "sessionID": "ses_test", "id": "call_1" });
        handle_native_event("session.tool.success", &done, &tx, &mut state, &ctx).await;
        assert!(state.deadline_suspended(), "one tool still running");

        let failed = json!({ "sessionID": "ses_test", "id": "call_2", "error": "boom" });
        handle_native_event("session.tool.failed", &failed, &tx, &mut state, &ctx).await;
        assert_eq!(state.active_tools, 0);
        assert!(!state.deadline_suspended());
    }

    /// The context channel carries Luna's estimate of the handed-in messages, never
    /// OpenCode's own prompt size (its system prompt, tool definitions and inner loop ride
    /// on top): the gauge showed ~20k for a conversation a direct provider showed at ~13k.
    /// OpenCode's reported figure still lands in `last_usage` for billing.
    #[tokio::test]
    async fn a_step_report_sends_lunas_estimate_as_the_context_size() {
        let (tx, mut rx) = test_channel();
        let mut state = NativeStreamState::new();
        let mut ctx = test_ctx();
        ctx.context_estimate = 13_000;
        let data = json!({
            "sessionID": "ses_test",
            "tokens": { "input": 929, "output": 2, "reasoning": 0, "cache": { "read": 19_000 } },
        });

        handle_native_event("session.step.ended", &data, &tx, &mut state, &ctx).await;

        match rx.recv().await {
            Some(Ok(StreamEvent::Usage(usage))) => {
                assert_eq!(usage.prompt_tokens, 13_000, "Luna's transcript size");
                assert_eq!(usage.cached_tokens, 0);
            }
            other => panic!("expected a usage event, got {other:?}"),
        }
        assert_eq!(
            state
                .last_usage
                .expect("reported step usage kept")
                .prompt_tokens,
            19_929,
            "OpenCode's own figure stays available for billing"
        );
    }

    #[test]
    fn interrupted_message_falls_back_without_a_reason() {
        assert_eq!(
            execution_interrupted_message(&json!({})),
            "OpenCode execution interrupted: interrupted"
        );
        assert_eq!(
            execution_interrupted_message(&json!({ "reason": "inactivity" })),
            "OpenCode execution interrupted: inactivity"
        );
    }

    #[tokio::test]
    async fn child_session_events_emit_subagent_lifecycle_without_stopping_parent() {
        let (tx, mut rx) = test_channel();
        let mut state = NativeStreamState::new();
        let mut ctx = test_ctx();
        ctx.session_id = "ses_parent".to_string();

        let created = json!({
            "type": "session.created",
            "data": {
                "sessionID": "ses_child_1",
                "parentID": "ses_parent",
                "title": "Explore repo",
                "agent": "explore"
            }
        });
        assert_eq!(
            handle_session_created(&created, &created["data"], &tx, &mut state, &ctx).await,
            Flow::Continue
        );
        assert!(state.deadline_suspended());
        match rx.recv().await {
            Some(Ok(StreamEvent::SubagentStarted {
                id,
                goal,
                agent_session,
            })) => {
                assert_eq!(id, "ses_child_1");
                assert_eq!(goal, "[explore] Explore repo");
                assert_eq!(agent_session.as_deref(), Some("ses_child_1"));
            }
            other => panic!("expected SubagentStarted, got {other:?}"),
        }

        let tool_call = json!({ "id": "tc1", "name": "read" });
        assert_eq!(
            handle_child_event(
                "session.tool.called",
                &tool_call,
                "ses_child_1",
                &tx,
                &mut state,
                &ctx
            )
            .await,
            Flow::Continue
        );
        match rx.recv().await {
            Some(Ok(StreamEvent::SubagentProgress { id, activity, .. })) => {
                assert_eq!(id, "ses_child_1");
                assert_eq!(activity, "read running");
            }
            other => panic!("expected SubagentProgress, got {other:?}"),
        }

        assert_eq!(
            handle_child_event(
                "session.execution.succeeded",
                &json!({}),
                "ses_child_1",
                &tx,
                &mut state,
                &ctx
            )
            .await,
            Flow::Continue
        );
        assert!(!state.deadline_suspended());
        assert!(!state.ended_successfully);
        match rx.recv().await {
            Some(Ok(StreamEvent::SubagentFinished { id, ok, .. })) => {
                assert_eq!(id, "ses_child_1");
                assert!(ok);
            }
            other => panic!("expected SubagentFinished, got {other:?}"),
        }

        // Unrelated session is ignored.
        let unrelated = json!({
            "type": "session.created",
            "data": {
                "sessionID": "ses_other_child",
                "parentID": "ses_someone_else",
                "title": "Other"
            }
        });
        assert_eq!(
            handle_session_created(&unrelated, &unrelated["data"], &tx, &mut state, &ctx).await,
            Flow::Continue
        );
        assert!(!state.children.contains_key("ses_other_child"));
    }

    /// On a persistent native session, `session.usage.updated` accumulates across previous turns,
    /// so `Completed.usage` must come from summing this turn's `session.step.ended` events instead.
    #[tokio::test]
    async fn persistent_session_bills_per_turn_steps_instead_of_cumulative_session_total() {
        let (tx, mut rx) = test_channel();
        let mut state = NativeStreamState::new();
        let mut ctx = test_ctx();
        ctx.persistent_session = true;

        // Cumulative total from OpenCode includes earlier turns (e.g. 90k tokens).
        let cumulative = json!({
            "sessionID": "ses_test",
            "tokens": { "input": 50_000, "output": 1_000, "reasoning": 0, "cache": { "read": 40_000 } }
        });
        handle_native_event("session.usage.updated", &cumulative, &tx, &mut state, &ctx).await;

        // This turn itself ran two inner steps (1k + 1.5k).
        for inp in [1_000, 1_500] {
            let step = json!({
                "sessionID": "ses_test",
                "tokens": { "input": inp, "output": 50, "reasoning": 0, "cache": { "read": 0 } }
            });
            handle_native_event("session.step.ended", &step, &tx, &mut state, &ctx).await;
            let _ = rx.recv().await; // drain StreamEvent::Usage
        }

        handle_native_event(
            "session.execution.succeeded",
            &json!({}),
            &tx,
            &mut state,
            &ctx,
        )
        .await;
        match rx.recv().await {
            Some(Ok(StreamEvent::Completed {
                usage: Some(usage), ..
            })) => {
                assert_eq!(usage.prompt_tokens, 2_500);
                assert_eq!(usage.completion_tokens, 100);
            }
            other => panic!("expected Completed with summed step usage, got {other:?}"),
        }
    }
}
