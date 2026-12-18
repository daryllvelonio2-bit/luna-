use futures_util::stream::BoxStream;
use harness_core::session::heuristic_tokens;
use harness_core::types::{
    CompletionOptions, Message, Role, StreamEvent, TokenUsage, ToolDefinition,
};
use harness_core::HarnessError;
use reqwest::header::AUTHORIZATION;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::binary::{find_opencode_binary, opencode_command};
use super::models::normalize_opencode_model;
use super::prompt::{
    compute_completed_turn_tail_hash, compute_last_turn_tail_hash,
    format_opencode_continuation_prompt, format_opencode_prompt, split_opencode_turn_messages,
    OpencodePrompt,
};
use super::service::{
    base64_encode, get_http_client, get_or_start_opencode_service, OpencodeServiceInfo,
};
use super::session_store::OpencodeSessionStore;
use super::tools::normalize_tool_arguments;
use super::ui::get_ui_bridge;
use super::usage::{add_usage, parse_tokens};

/// Executes a one-shot completion via `opencode run`.
/// Temporary files holding the decoded pasted images for `opencode run --file`.
///
/// The CLI takes paths, not data URLs, so the bytes have to exist somewhere the child can read
/// them. Deleting them on drop keeps a chat session from leaving screenshots behind in the
/// temp directory.
pub(super) struct AttachmentFiles(Vec<PathBuf>);

impl AttachmentFiles {
    pub(super) fn write(files: &[serde_json::Value]) -> Result<Self, HarnessError> {
        use base64::Engine as _;

        let mut paths = Vec::with_capacity(files.len());
        for (index, file) in files.iter().enumerate() {
            let uri = file
                .get("uri")
                .and_then(|uri| uri.as_str())
                .unwrap_or_default();
            let Some((mime, payload)) = uri
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(";base64,"))
            else {
                continue;
            };
            let extension = mime.rsplit('/').next().unwrap_or("png");
            let path = std::env::temp_dir().join(format!(
                "luna-opencode-{}-{}-{}.{}",
                std::process::id(),
                index,
                uuid::Uuid::new_v4(),
                extension
            ));
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload)
                .map_err(|e| HarnessError::ProviderError {
                    provider: "opencode".to_string(),
                    message: format!("Failed to decode pasted image for opencode: {}", e),
                })?;
            std::fs::write(&path, bytes).map_err(|e| HarnessError::ProviderError {
                provider: "opencode".to_string(),
                message: format!("Failed to write pasted image to {}: {}", path.display(), e),
            })?;
            paths.push(path);
        }
        Ok(Self(paths))
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(PathBuf::as_path)
    }
}

impl Drop for AttachmentFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// How long stdout may stay silent before the run is declared wedged and killed. A hung
/// `opencode` binary otherwise blocks the turn until manual cancellation.
const OPENCODE_CLI_IDLE_TIMEOUT_SECS: u64 = 180;
/// Stderr collection caps for the drain task (memory bound; draining continues past the
/// cap so the child never blocks on a full pipe).
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_STDERR_LINES: usize = 200;
const SESSION_PROBE_TIMEOUT_MS: u64 = 1_500;

/// Metadata needed to persist the `(luna_session_id, opencode_session_id, tail_hash)` mapping
/// once a `opencode run` turn finishes cleanly.
#[derive(Clone, Debug)]
struct PendingSessionSync {
    luna_session_id: String,
    current_turn: Vec<Message>,
}

/// A spawned `opencode run` with its output readers and the attachment files it reads.
struct OpencodeRun {
    child: tokio::process::Child,
    stdout: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    /// Drains stderr concurrently from spawn (see `spawn_stderr_drain`); yields the capped
    /// collected text when awaited after the child exits.
    stderr_task: Option<tokio::task::JoinHandle<String>>,
    /// Kept alive for as long as the child that reads the decoded images.
    attachments: AttachmentFiles,
    /// OpenCode session id passed via `--session` when resuming, if any.
    resume_session_id: Option<String>,
    /// Sync record to update in SQLite once this turn succeeds with a non-empty reply.
    pending_sync: Option<PendingSessionSync>,
}

/// Drain stderr concurrently, keeping only the first `MAX_STDERR_LINES`/`MAX_STDERR_BYTES`.
///
/// The previous arrangement read stderr only *after* stdout reached EOF: a child writing
/// more than a pipe buffer of stderr blocked on the full pipe while the parent blocked
/// reading stdout — a permanent per-turn deadlock for the opencode-cli provider.
fn spawn_stderr_drain(
    stderr: Option<tokio::process::ChildStderr>,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let Some(stderr) = stderr else {
            return String::new();
        };
        let mut reader = BufReader::new(stderr).lines();
        let mut lines: Vec<String> = Vec::new();
        let mut bytes = 0usize;
        while let Ok(Some(line)) = reader.next_line().await {
            if lines.len() < MAX_STDERR_LINES && bytes < MAX_STDERR_BYTES {
                bytes += line.len() + 1;
                lines.push(line);
            }
            // Past the cap: keep draining (discarding) so the child never wedges.
        }
        lines.join("\n")
    })
}

async fn session_exists_on_service(
    client: &reqwest::Client,
    service: &OpencodeServiceInfo,
    session_id: &str,
) -> bool {
    let url = format!(
        "{}/api/session/{}",
        service.url.trim_end_matches('/'),
        session_id
    );
    let mut req = client
        .get(&url)
        .timeout(std::time::Duration::from_millis(SESSION_PROBE_TIMEOUT_MS));
    if let Some(ref pwd) = service.password {
        let auth_str = format!(
            "Basic {}",
            base64_encode(format!("opencode:{}", pwd).as_bytes())
        );
        req = req.header(AUTHORIZATION, auth_str);
    }
    match req.send().await {
        Ok(resp) => resp.status() != reqwest::StatusCode::NOT_FOUND,
        Err(_) => true,
    }
}

struct CliSessionPlan {
    prompt: OpencodePrompt,
    resume_session_id: Option<String>,
    pending_sync: Option<PendingSessionSync>,
}

fn plan_cli_session(
    messages: &[Message],
    options: &CompletionOptions,
    luna_session_id: Option<&str>,
    store: Option<&OpencodeSessionStore>,
    service_still_has_session: &dyn Fn(&str) -> bool,
) -> CliSessionPlan {
    if !options.session_turn {
        return CliSessionPlan {
            prompt: format_opencode_prompt(messages),
            resume_session_id: None,
            pending_sync: None,
        };
    }

    let session_key = options
        .turn_session_id
        .as_deref()
        .or(luna_session_id)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let Some(session_key) = session_key else {
        return CliSessionPlan {
            prompt: format_opencode_prompt(messages),
            resume_session_id: None,
            pending_sync: None,
        };
    };

    let (prior_history, current_turn) = split_opencode_turn_messages(messages);
    if current_turn.is_empty() {
        return CliSessionPlan {
            prompt: format_opencode_prompt(messages),
            resume_session_id: None,
            pending_sync: None,
        };
    }

    let pending_sync = Some(PendingSessionSync {
        luna_session_id: session_key.to_string(),
        current_turn: current_turn.to_vec(),
    });

    if let (Some(store), Some(prior_hash)) = (store, compute_last_turn_tail_hash(prior_history)) {
        match store.get(session_key) {
            Ok(Some(record))
                if record.synced_tail_hash == prior_hash
                    && service_still_has_session(&record.opencode_session_id) =>
            {
                return CliSessionPlan {
                    prompt: format_opencode_continuation_prompt(
                        current_turn,
                        options.active_memories.as_deref(),
                    ),
                    resume_session_id: Some(record.opencode_session_id),
                    pending_sync,
                };
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(
                    session_id = session_key,
                    "Failed to query OpenCode session mapping: {}",
                    err
                );
            }
        }
    }

    CliSessionPlan {
        prompt: format_opencode_prompt(messages),
        resume_session_id: None,
        pending_sync,
    }
}

fn persist_cli_session_sync(
    pending: Option<PendingSessionSync>,
    opencode_session_id: Option<&str>,
    reply_text: &str,
) {
    let (Some(sync), Some(oc_sid)) = (pending, opencode_session_id) else {
        return;
    };
    let normalized_reply = harness_core::text::strip_dsml_artifacts(reply_text);
    let Some(next_hash) = compute_completed_turn_tail_hash(&sync.current_turn, &normalized_reply)
    else {
        return;
    };
    match OpencodeSessionStore::open_default() {
        Ok(store) => {
            if let Err(err) = store.upsert(&sync.luna_session_id, oc_sid, &next_hash) {
                tracing::warn!(
                    luna_session_id = %sync.luna_session_id,
                    opencode_session_id = oc_sid,
                    "Failed to persist OpenCode session mapping: {}",
                    err
                );
            }
        }
        Err(err) => {
            tracing::warn!("Failed to open OpenCode session store: {}", err);
        }
    }
}

/// Spawn `opencode run` with the prompt on stdin and the pasted images as files.
///
/// Ensures the OpenCode background daemon is warm first (starting it once on the first message
/// when not running yet) so subsequent `opencode run` turns connect to the running service instead
/// of cold-starting a standalone server every turn.
async fn start_opencode_run(
    model: &str,
    messages: &[Message],
    options: &CompletionOptions,
    luna_session_id: Option<&str>,
) -> Result<OpencodeRun, HarnessError> {
    let binary = find_opencode_binary()?;
    let target_model = normalize_opencode_model(model);

    // Warm up / reuse the background OpenCode service so `opencode run` does not cold-start
    // a standalone server on every turn.
    let service = get_or_start_opencode_service(get_http_client()).await;
    let store = match OpencodeSessionStore::open_default() {
        Ok(s) => Some(s),
        Err(err) => {
            tracing::warn!(
                "OpenCode session store unavailable; falling back to one-shot: {}",
                err
            );
            None
        }
    };

    // Probe the warm daemon (if reachable) only when a stored record matches the local tail hash.
    let mut plan = plan_cli_session(messages, options, luna_session_id, store.as_ref(), &|_| {
        true
    });
    if let (Some(ref svc), Some(ref candidate_sid)) = (&service, &plan.resume_session_id) {
        if !session_exists_on_service(get_http_client(), svc, candidate_sid).await {
            tracing::debug!(
                opencode_session_id = %candidate_sid,
                "Stored OpenCode session no longer exists on daemon; re-seeding fresh session"
            );
            plan = plan_cli_session(messages, options, luna_session_id, store.as_ref(), &|_| {
                false
            });
        }
    }

    let attachments = AttachmentFiles::write(&plan.prompt.files)?;

    let mut cmd = opencode_command(&binary);
    cmd.args([
        "run",
        "--format",
        "json",
        "--thinking",
        "--auto",
        "-m",
        &target_model,
    ]);
    if let Some(ref session_id) = plan.resume_session_id {
        cmd.arg("--session").arg(session_id);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for path in attachments.paths() {
        cmd.arg("--file").arg(path);
    }

    let mut child = cmd.spawn().map_err(|e| HarnessError::ProviderError {
        provider: "opencode".to_string(),
        message: format!(
            "Failed to spawn opencode process ({}): {}",
            binary.display(),
            e
        ),
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(plan.prompt.text.as_bytes()).await;
        let _ = stdin.flush().await;
        drop(stdin);
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: "Failed to open stdout of opencode process".to_string(),
        })?;

    let stderr_task = spawn_stderr_drain(child.stderr.take());
    Ok(OpencodeRun {
        stderr_task: Some(stderr_task),
        child,
        stdout: BufReader::new(stdout).lines(),
        attachments,
        resume_session_id: plan.resume_session_id,
        pending_sync: plan.pending_sync,
    })
}

/// Collect the drain task's capped stderr text. The child has exited by the time this is
/// called, so the drain is at EOF; the short timeout is belt-and-braces against a wedged
/// reader task outliving its pipe.
async fn collect_stderr(task: Option<tokio::task::JoinHandle<String>>) -> String {
    let Some(task) = task else {
        return String::new();
    };
    match tokio::time::timeout(std::time::Duration::from_secs(2), task).await {
        Ok(Ok(text)) => text,
        _ => String::new(),
    }
}

/// The reply a buffered run assembles to: the segment after the last tool, or — when the run
/// ended right after a tool — the last narration segment it closed.
fn resolve_cli_reply(
    full_text: &mut String,
    full_reasoning: &mut String,
    finished_text: &mut String,
    finished_reasoning: &mut String,
) {
    if full_text.trim().is_empty() && !finished_text.trim().is_empty() {
        *full_text = std::mem::take(finished_text);
    }
    if full_reasoning.trim().is_empty() && !finished_reasoning.trim().is_empty() {
        *full_reasoning = std::mem::take(finished_reasoning);
    }
}

/// Fold one JSON line of `execute` output into the accumulating reply.
///
/// `opencode run` executes tools inside the run and streams a narration segment before each
/// tool, then the answer after the last one. A `tool_use` line closes the current segment:
/// the narration is archived in `finished_*` (the fallback reply for a run that ends at a
/// tool) and the accumulating reply starts clean, so the narration is not glued onto the
/// front of the final answer.
#[allow(clippy::too_many_arguments)]
fn apply_cli_event(
    val: &serde_json::Value,
    full_text: &mut String,
    full_reasoning: &mut String,
    finished_text: &mut String,
    finished_reasoning: &mut String,
    token_usage: &mut Option<TokenUsage>,
    last_error: &mut Option<String>,
) {
    let ev_type = val.get("type").and_then(|t| t.as_str()).unwrap_or("");
    let part = val.get("part").unwrap_or(&serde_json::Value::Null);

    match ev_type {
        "text" => {
            if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                full_text.push_str(text);
            }
        }
        "reasoning" => {
            if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                full_reasoning.push_str(text);
            }
        }
        "tool_use" => {
            if !full_text.trim().is_empty() {
                *finished_text = std::mem::take(full_text);
            } else {
                full_text.clear();
            }
            if !full_reasoning.trim().is_empty() {
                *finished_reasoning = std::mem::take(full_reasoning);
            } else {
                full_reasoning.clear();
            }
        }
        "step_finish" => {
            if let Some(usage) = parse_tokens(part) {
                add_usage(token_usage, &usage);
            }
        }
        "error" => {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .or_else(|| val.get("message").and_then(|m| m.as_str()))
                .unwrap_or("Unknown OpenCode error");
            *last_error = Some(msg.to_string());
        }
        _ => {}
    }
}

pub async fn execute_opencode_completion_cli(
    model: &str,
    messages: &[Message],
    _tools: &[ToolDefinition],
    options: &CompletionOptions,
    luna_session_id: Option<String>,
) -> Result<Message, HarnessError> {
    let mut run = start_opencode_run(model, messages, options, luna_session_id.as_deref()).await?;

    let mut full_text = String::new();
    let mut full_reasoning = String::new();
    let mut finished_text = String::new();
    let mut finished_reasoning = String::new();
    let mut token_usage = None;
    let mut last_error = None;
    let mut captured_session_id: Option<String> = None;

    loop {
        let next = tokio::time::timeout(
            std::time::Duration::from_secs(OPENCODE_CLI_IDLE_TIMEOUT_SECS),
            run.stdout.next_line(),
        )
        .await;
        let line = match next {
            Ok(Ok(Some(line))) => line,
            Ok(_) => break,
            Err(_) => {
                let _ = run.child.kill().await;
                return Err(HarnessError::ProviderError {
                    provider: "opencode".to_string(),
                    message: format!(
                        "opencode run produced no output for {}s; killed",
                        OPENCODE_CLI_IDLE_TIMEOUT_SECS
                    ),
                });
            }
        };
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }

        if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
            if captured_session_id.is_none() {
                captured_session_id = val
                    .get("sessionID")
                    .and_then(|s| s.as_str())
                    .map(str::to_string);
            }
            apply_cli_event(
                &val,
                &mut full_text,
                &mut full_reasoning,
                &mut finished_text,
                &mut finished_reasoning,
                &mut token_usage,
                &mut last_error,
            );
        }
    }

    let status = run
        .child
        .wait()
        .await
        .map_err(|e| HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("Failed to wait on opencode process: {}", e),
        })?;

    resolve_cli_reply(
        &mut full_text,
        &mut full_reasoning,
        &mut finished_text,
        &mut finished_reasoning,
    );

    if !status.success() && full_text.trim().is_empty() {
        let stderr_msg = collect_stderr(run.stderr_task.take()).await;

        let err_detail = last_error.unwrap_or_else(|| {
            if !stderr_msg.is_empty() {
                stderr_msg
            } else {
                format!("Process exited with status code {:?}", status.code())
            }
        });

        return Err(HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("opencode run failed: {}", err_detail),
        });
    }

    if status.success() && last_error.is_none() {
        let oc_sid = captured_session_id
            .as_deref()
            .or(run.resume_session_id.as_deref());
        persist_cli_session_sync(run.pending_sync.take(), oc_sid, &full_text);
    }

    // A one-shot result may be persisted as a transcript row (the buffered completion path),
    // and `estimate_tokens` reads that row's usage as the session size. The summed step
    // figures describe OpenCode's inner loop, not Luna's messages, so the row carries Luna's
    // own estimate of what was handed in — the same unit the gauge and fold bar use.
    let context_estimate = heuristic_tokens(messages);
    let usage = if context_estimate > 0 {
        Some(TokenUsage::estimated(context_estimate, 0))
    } else {
        token_usage
    };

    Ok(Message {
        role: Role::Assistant,
        content: if full_text.trim().is_empty() {
            None
        } else {
            Some(full_text)
        },
        reasoning: if full_reasoning.trim().is_empty() {
            None
        } else {
            Some(full_reasoning)
        },
        tool_calls: vec![],
        tool_result: None,
        usage,
    })
}

/// Whether the streaming reader should keep reading or stop after an event.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CliFlow {
    Continue,
    Stop,
}

struct CliStreamState {
    saw_output: bool,
    last_error: Option<String>,
    last_usage: Option<TokenUsage>,
    total_usage: Option<TokenUsage>,
    last_finish_reason: Option<String>,
    /// Luna's own size for the messages this call was handed. The context channel carries
    /// this, not OpenCode's step figures (its system prompt, tools and inner loop ride on
    /// top of the same conversation); the reported figures stay for billing.
    context_estimate: u32,
    /// Mirrors `StreamAccumulator`'s content segmentation so we persist the exact assistant
    /// text Luna will save into `sessions.db`.
    current_content: String,
    current_reasoning: String,
    segments: Vec<(String, String)>,
    captured_session_id: Option<String>,
}

impl CliStreamState {
    fn new() -> Self {
        Self {
            saw_output: false,
            last_error: None,
            last_usage: None,
            total_usage: None,
            last_finish_reason: Some("stop".to_string()),
            context_estimate: 0,
            current_content: String::new(),
            current_reasoning: String::new(),
            segments: Vec::new(),
            captured_session_id: None,
        }
    }

    fn final_content(&self) -> String {
        if !self.current_content.trim().is_empty() || !self.current_reasoning.trim().is_empty() {
            return self.current_content.clone();
        }
        self.segments
            .iter()
            .rev()
            .find(|(content, reasoning)| !content.trim().is_empty() || !reasoning.trim().is_empty())
            .map(|(content, _)| content.clone())
            .unwrap_or_default()
    }
}

async fn emit_cli_text_delta(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    part: &serde_json::Value,
    state: &mut CliStreamState,
) -> CliFlow {
    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
        if !text.is_empty() {
            state.saw_output = true;
            state.current_content.push_str(text);
            if tx
                .send(Ok(StreamEvent::ContentDelta(text.to_string())))
                .await
                .is_err()
            {
                return CliFlow::Stop;
            }
        }
    }
    CliFlow::Continue
}

async fn emit_cli_reasoning_delta(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    part: &serde_json::Value,
    state: &mut CliStreamState,
) -> CliFlow {
    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
        if !text.is_empty() {
            state.saw_output = true;
            state.current_reasoning.push_str(text);
            if tx
                .send(Ok(StreamEvent::ReasoningDelta(text.to_string())))
                .await
                .is_err()
            {
                return CliFlow::Stop;
            }
        }
    }
    CliFlow::Continue
}

async fn emit_cli_tool_use(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    part: &serde_json::Value,
    state: &mut CliStreamState,
) {
    let tool_name = part
        .get("tool")
        .and_then(|t| t.as_str())
        .unwrap_or("tool")
        .to_string();
    let tool_state = part.get("state").unwrap_or(&serde_json::Value::Null);
    let mut input = tool_state
        .get("input")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    normalize_tool_arguments(&mut input);
    let status = tool_state.get("status").and_then(|s| s.as_str());
    let output = tool_state
        .get("output")
        .and_then(|o| o.as_str())
        .unwrap_or("")
        .to_string();
    let is_error = status == Some("failed") || status == Some("error");

    state.saw_output = true;
    state.segments.push((
        std::mem::take(&mut state.current_content),
        std::mem::take(&mut state.current_reasoning),
    ));
    let _ = tx
        .send(Ok(StreamEvent::ToolExecuting {
            name: tool_name.clone(),
            arguments: input,
        }))
        .await;
    if status == Some("completed") || is_error {
        let _ = tx
            .send(Ok(StreamEvent::ToolExecuted {
                name: tool_name,
                output,
                is_error,
            }))
            .await;
    }
}

/// Emit one usage report and update the context gauge with it.
async fn emit_cli_usage(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    usage: &TokenUsage,
    state: &mut CliStreamState,
) {
    state.last_usage = Some(usage.clone());
    let context_usage = if state.context_estimate > 0 {
        TokenUsage::estimated(state.context_estimate, 0)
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

async fn handle_cli_step_finish(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    part: &serde_json::Value,
    val: &serde_json::Value,
    state: &mut CliStreamState,
) {
    if let Some(reason) = part.get("reason").and_then(|r| r.as_str()) {
        state.last_finish_reason = Some(reason.to_string());
    }
    if let Some(usage) = parse_tokens(part).or_else(|| parse_tokens(val)) {
        add_usage(&mut state.total_usage, &usage);
        emit_cli_usage(tx, &usage, state).await;
    }
}

async fn handle_cli_usage_event(
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    part: &serde_json::Value,
    val: &serde_json::Value,
    state: &mut CliStreamState,
) {
    if let Some(usage) = parse_tokens(part).or_else(|| parse_tokens(val)) {
        emit_cli_usage(tx, &usage, state).await;
    }
}

async fn handle_cli_stream_event(
    val: &serde_json::Value,
    tx: &tokio::sync::mpsc::Sender<Result<StreamEvent, HarnessError>>,
    state: &mut CliStreamState,
) -> CliFlow {
    if state.captured_session_id.is_none() {
        state.captured_session_id = val
            .get("sessionID")
            .and_then(|s| s.as_str())
            .map(str::to_string);
    }
    let ev_type = val.get("type").and_then(|t| t.as_str()).unwrap_or("");
    let part = val.get("part").unwrap_or(&serde_json::Value::Null);

    match ev_type {
        "text" => emit_cli_text_delta(tx, part, state).await,
        "reasoning" => emit_cli_reasoning_delta(tx, part, state).await,
        "tool_use" => {
            emit_cli_tool_use(tx, part, state).await;
            CliFlow::Continue
        }
        "step_finish" => {
            handle_cli_step_finish(tx, part, val, state).await;
            CliFlow::Continue
        }
        "usage" => {
            handle_cli_usage_event(tx, part, val, state).await;
            CliFlow::Continue
        }
        "error" => {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .or_else(|| val.get("message").and_then(|m| m.as_str()))
                .unwrap_or("Unknown OpenCode error");
            state.last_error = Some(msg.to_string());
            CliFlow::Continue
        }
        _ => CliFlow::Continue,
    }
}

/// Executes a streaming completion via `opencode run`.
pub async fn stream_opencode_completion_cli(
    model: &str,
    messages: &[Message],
    _tools: &[ToolDefinition],
    options: &CompletionOptions,
    luna_session_id: Option<String>,
) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
    let context_estimate = heuristic_tokens(messages);
    let run = start_opencode_run(model, messages, options, luna_session_id.as_deref()).await?;

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<StreamEvent, HarnessError>>(100);

    tokio::spawn(async move {
        // Keep the decoded attachment files alive for as long as the child that reads them.
        let OpencodeRun {
            mut child,
            mut stdout,
            stderr_task,
            attachments: _attachments,
            resume_session_id,
            pending_sync,
        } = run;
        let mut state = CliStreamState::new();
        state.context_estimate = context_estimate;

        loop {
            let next = tokio::time::timeout(
                std::time::Duration::from_secs(OPENCODE_CLI_IDLE_TIMEOUT_SECS),
                stdout.next_line(),
            )
            .await;
            let line = match next {
                Ok(Ok(Some(line))) => line,
                Ok(_) => break,
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = tx
                        .send(Err(HarnessError::ProviderError {
                            provider: "opencode".to_string(),
                            message: format!(
                                "opencode run produced no output for {}s; killed",
                                OPENCODE_CLI_IDLE_TIMEOUT_SECS
                            ),
                        }))
                        .await;
                    return;
                }
            };
            let line = line.trim();
            if line.is_empty() || !line.starts_with('{') {
                continue;
            }

            if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
                if handle_cli_stream_event(&val, &tx, &mut state).await == CliFlow::Stop {
                    break;
                }
            }
        }

        let status = child.wait().await;
        let success = status.as_ref().map(|s| s.success()).unwrap_or(false);

        if (!success || state.last_error.is_some()) && !state.saw_output {
            let stderr_msg = collect_stderr(stderr_task).await;

            let err_detail = state.last_error.unwrap_or_else(|| {
                if !stderr_msg.is_empty() {
                    stderr_msg
                } else {
                    format!("Process exited with status {:?}", status.map(|s| s.code()))
                }
            });

            let _ = tx
                .send(Err(HarnessError::ProviderError {
                    provider: "opencode".to_string(),
                    message: format!("opencode run failed: {}", err_detail),
                }))
                .await;
            return;
        }

        if success && state.last_error.is_none() && !tx.is_closed() {
            let final_reply = state.final_content();
            let oc_sid = state
                .captured_session_id
                .as_deref()
                .or(resume_session_id.as_deref());
            persist_cli_session_sync(pending_sync, oc_sid, &final_reply);
        }

        // Send completed event at the end
        let _ = tx
            .send(Ok(StreamEvent::Completed {
                finish_reason: state.last_finish_reason,
                usage: state.total_usage.or(state.last_usage),
            }))
            .await;
    });

    let rx_stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    Ok(Box::pin(rx_stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold(events: &[serde_json::Value]) -> (String, String) {
        let (mut text, mut reasoning, mut finished_text, mut finished_reasoning) =
            (String::new(), String::new(), String::new(), String::new());
        let (mut usage, mut error) = (None, None);
        for event in events {
            apply_cli_event(
                event,
                &mut text,
                &mut reasoning,
                &mut finished_text,
                &mut finished_reasoning,
                &mut usage,
                &mut error,
            );
        }
        resolve_cli_reply(
            &mut text,
            &mut reasoning,
            &mut finished_text,
            &mut finished_reasoning,
        );
        (text, reasoning)
    }

    /// `opencode run` narrates, runs tools, then answers: the buffered reply is the segment
    /// after the last tool, not the narration glued onto it.
    #[test]
    fn buffered_reply_keeps_only_the_segment_after_the_last_tool() {
        let (text, _) = fold(&[
            serde_json::json!({ "type": "text", "part": { "text": "Reading your project." } }),
            serde_json::json!({ "type": "tool_use", "part": { "tool": "read" } }),
            serde_json::json!({ "type": "text", "part": { "text": "Read: the workspace." } }),
        ]);
        assert_eq!(text, "Read: the workspace.");
    }

    /// A run that ends right after a tool answers with its last narration, not nothing.
    #[test]
    fn buffered_reply_falls_back_to_the_last_narration() {
        let (text, _) = fold(&[
            serde_json::json!({ "type": "text", "part": { "text": "Reading your project." } }),
            serde_json::json!({ "type": "tool_use", "part": { "tool": "read" } }),
        ]);
        assert_eq!(text, "Reading your project.");
    }

    #[test]
    fn session_plan_seeds_on_first_turn_and_resumes_with_memories_on_turn_two() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = OpencodeSessionStore::open_at(&dir.path().join("opencode_sessions.db"))
            .expect("open store");

        let turn1_opts = CompletionOptions {
            session_turn: true,
            turn_session_id: Some("luna-1".to_string()),
            active_memories: Some("Active Memories:\n- [Fact] Prefers Rust".to_string()),
            ..Default::default()
        };
        let turn1_msgs = vec![
            Message::system("You are Luna.\n\nActive Memories:\n- [Fact] Prefers Rust"),
            Message::user("hello"),
        ];

        let plan1 = plan_cli_session(&turn1_msgs, &turn1_opts, None, Some(&store), &|_| true);
        assert_eq!(plan1.resume_session_id, None);
        assert!(plan1
            .prompt
            .text
            .contains("[System Instruction]\nYou are Luna."));
        assert!(plan1.prompt.text.contains("[User]\nhello"));
        let sync1 = plan1.pending_sync.expect("pending sync on turn 1");

        let tail_hash =
            compute_completed_turn_tail_hash(&sync1.current_turn, "Hi there!").expect("tail hash");
        store
            .upsert(&sync1.luna_session_id, "ses_oc_1", &tail_hash)
            .expect("persist turn 1");

        // Turn 2: new Active Memories, prior turn in history.
        let turn2_opts = CompletionOptions {
            session_turn: true,
            turn_session_id: Some("luna-1".to_string()),
            active_memories: Some("Active Memories:\n- [User Profile] Uses Linux".to_string()),
            ..Default::default()
        };
        let turn2_msgs = vec![
            Message::system("You are Luna.\n\nActive Memories:\n- [User Profile] Uses Linux"),
            Message::user("hello"),
            Message::assistant("Hi there!"),
            Message::user("what OS do I use?"),
        ];

        let plan2 = plan_cli_session(&turn2_msgs, &turn2_opts, None, Some(&store), &|_| true);
        assert_eq!(plan2.resume_session_id.as_deref(), Some("ses_oc_1"));
        assert!(plan2
            .prompt
            .text
            .contains("[System Instruction - Updated Luna Memories for This Turn]"));
        assert!(plan2.prompt.text.contains("Uses Linux"));
        assert!(plan2.prompt.text.contains("[User]\nwhat OS do I use?"));
        assert!(
            !plan2.prompt.text.contains("[User]\nhello"),
            "must not resend Turn 1 user prompt"
        );
        assert!(
            !plan2.prompt.text.contains("Hi there!"),
            "must not resend Turn 1 assistant reply"
        );
    }

    #[test]
    fn session_plan_reseeds_on_divergence_missing_daemon_session_or_background_call() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = OpencodeSessionStore::open_at(&dir.path().join("opencode_sessions.db"))
            .expect("open store");

        let hash1 =
            compute_completed_turn_tail_hash(&[Message::user("hello")], "Hi there!").expect("hash");
        store
            .upsert("luna-1", "ses_oc_1", &hash1)
            .expect("seed store");

        let opts = CompletionOptions {
            session_turn: true,
            turn_session_id: Some("luna-1".to_string()),
            active_memories: Some("Active Memories:\n- [Fact] Note".to_string()),
            ..Default::default()
        };

        // Case A: Mid-session provider switch added another assistant answer.
        let diverged_msgs = vec![
            Message::system("sys"),
            Message::user("hello"),
            Message::assistant("Hi there!"),
            Message::user("from antigravity"),
            Message::assistant("Antigravity reply"),
            Message::user("back to opencode"),
        ];
        let diverged = plan_cli_session(&diverged_msgs, &opts, None, Some(&store), &|_| true);
        assert_eq!(diverged.resume_session_id, None);
        assert!(diverged.prompt.text.contains("Antigravity reply"));

        // Case B: OpenCode daemon deleted the session (404).
        let normal_turn2 = vec![
            Message::system("sys"),
            Message::user("hello"),
            Message::assistant("Hi there!"),
            Message::user("next"),
        ];
        let missing = plan_cli_session(&normal_turn2, &opts, None, Some(&store), &|_| false);
        assert_eq!(missing.resume_session_id, None);
        assert!(missing.prompt.text.contains("[User]\nhello"));

        // Case C: Background helper call (MemorySaver / compaction) with session_turn = false.
        let bg_opts = CompletionOptions::default();
        let bg_msgs = vec![
            Message::system("Extract memories"),
            Message::user("transcript"),
        ];
        let bg = plan_cli_session(&bg_msgs, &bg_opts, Some("luna-1"), Some(&store), &|_| true);
        assert_eq!(bg.resume_session_id, None);
        assert!(bg.pending_sync.is_none());
    }

    #[test]
    fn session_plan_survives_replay_image_elision() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = OpencodeSessionStore::open_at(&dir.path().join("opencode_sessions.db"))
            .expect("open store");

        let turn1_user =
            Message::user("see screenshot data:image/png;base64,AAAA [image: 100x100]");
        let hash1 = compute_completed_turn_tail_hash(&[turn1_user], "Looks good").expect("hash");
        store.upsert("luna-1", "ses_oc_1", &hash1).expect("seed");

        let replayed_user = Message::user(
            "see screenshot [inline image from an earlier message: pixels not re-sent] [image: 100x100]",
        );
        let turn2_msgs = vec![
            Message::system("sys"),
            replayed_user,
            Message::assistant("Looks good"),
            Message::user("follow up"),
        ];
        let opts = CompletionOptions {
            session_turn: true,
            turn_session_id: Some("luna-1".to_string()),
            ..Default::default()
        };

        let plan = plan_cli_session(&turn2_msgs, &opts, None, Some(&store), &|_| true);
        assert_eq!(plan.resume_session_id.as_deref(), Some("ses_oc_1"));
    }
}
