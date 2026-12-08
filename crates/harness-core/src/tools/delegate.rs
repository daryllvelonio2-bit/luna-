use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::stream::{BoxStream, StreamExt};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::agent::{Agent, AgentEvent, SessionBinding, TurnOutcome};
use crate::approval::{
    AllowAll, ApprovalMode, ApprovalSettings, Approver, DenyAll, NonInteractive,
};
use crate::config::{Config, WorkerProfile};
use crate::error::HarnessError;
use crate::registry::DefaultToolRegistry;
use crate::session::{SessionStore, SqliteSessionStore};
use crate::traits::{MemoryEngine, ModelProvider, NotesEngine, Tool, ToolRegistry};
use crate::types::{
    CompletionOptions, MemoryRecord, Message, Note, ReasoningEffort, StreamEvent, ToolDefinition,
    ToolResult,
};
use crate::usage::{UsageLedger, SOURCE_DELEGATE};

/// A subagent fails only after this long without any model or tool activity.
///
/// This is deliberately an inactivity limit, not a task-duration limit: a long task that keeps
/// reporting progress must be allowed to finish.
const SUBAGENT_IDLE_TIMEOUT_SECS: u64 = 180;

/// How long an explicit `delegate_task(action: "wait")` waits before returning control to the
/// caller. The background task keeps running after this window.
const SUBAGENT_WAIT_TIMEOUT_SECS: u64 = 300;

/// How often the inactivity watchdog checks the last activity timestamp.
const SUBAGENT_IDLE_CHECK_INTERVAL_SECS: u64 = 1;

/// Floor for the idle-check ticker. A test (or caller) that passes a sub-second timeout must not
/// turn the watchdog into a busy loop on the runtime.
const SUBAGENT_IDLE_CHECK_FLOOR_MS: u64 = 10;
/// How often an explicit `wait` re-checks the task table. Fast enough to feel synchronous, slow
/// enough that a five-minute wait does not spin.
const SUBAGENT_WAIT_POLL_MS: u64 = 150;

/// How much of a subagent's final reply is copied into the parent's transcript.
///
/// The reply is stored on the task and pasted into the parent's conversation every time it is
/// polled, listed or waited on. A long report belongs in the job log, which keeps every byte; the
/// parent needs the conclusion, not another copy of the investigation. 24k characters is roughly
/// 6k tokens, enough for a detailed report and small enough that a forgotten subagent cannot pin
/// the parent's context.
const SUBAGENT_REPLY_CHARS: usize = 24_000;

/// Goal text kept in the one-line finish notice. The full goal stays on the task record.
const SUBAGENT_NOTICE_GOAL_CHARS: usize = 120;

/// What a child's record says when the child itself panicked.
const PANICKED_SUBAGENT: &str = "subagent panicked; its log holds the last output";

/// How many finished children the task table keeps.
///
/// The table is the parent's memory of its children — `list`, `poll`, `/subagents` and the viewer
/// all read it — and it lives as long as the process. Without a ceiling a long session that
/// delegates keeps every child's record *and* its reply, so both the memory and the `list` output
/// grow for the rest of the run. Finished records are dropped oldest-first past this many; the
/// child's log file keeps the full transcript.
const SUBAGENT_FINISHED_HISTORY: usize = 32;

/// Failure text kept in the one-line finish notice. The full error stays on the task record.
const SUBAGENT_NOTICE_ERROR_CHARS: usize = 200;

/// Longest command summary carried with a child's `ToolStarted` event. The full arguments stay in
/// the child's log; the parent only needs enough to recognise the call at a glance.
const SUBAGENT_TOOL_COMMAND_CHARS: usize = 80;

/// What a delegated child is doing right now.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SubagentActivity {
    /// The model is producing a response.
    ModelStreaming,
    /// The child started a tool call. `command` is a plain-text summary of the call, so the
    /// parent can show what was run without opening the child's viewer.
    ToolStarted { name: String, command: String },
    /// A chunk of the child's running tool output.
    ///
    /// Only tools that stream (currently the terminal) produce this. The parent renders the last
    /// non-empty line on the delegate row, so a child build's progress is visible without opening
    /// its viewer.
    ToolOutput { name: String, chunk: String },
    /// The child's tool call finished. `output` carries the complete result, including tools that
    /// do not stream, so the parent's live block shows an outcome for every call.
    ToolFinished {
        name: String,
        is_error: bool,
        output: String,
    },
}

/// A lifecycle or progress event from a delegated child.
#[derive(Debug, Clone)]
pub enum SubagentTaskEvent {
    Started {
        id: String,
        goal: String,
        /// The session that started the child. A host with more than one session draws the
        /// row in that session, not in whichever one is on screen.
        session: Option<String>,
    },
    Progress {
        id: String,
        goal: String,
        activity: SubagentActivity,
        /// The session that started the child.
        session: Option<String>,
    },
    Finished {
        record: SubagentTaskRecord,
    },
}

pub type SubagentTaskEventNotifier = Arc<dyn Fn(SubagentTaskEvent) + Send + Sync>;
type SubagentActivityNotifier = Arc<dyn Fn(SubagentActivity) + Send + Sync>;

#[derive(Clone)]
struct SubagentLogger {
    path: std::path::PathBuf,
}

impl SubagentLogger {
    fn new(path: std::path::PathBuf) -> Self {
        if let Some(parent) = path.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                // The child keeps running without a log; say so once instead of showing a healthy
                // subagent whose log silently never starts.
                warn!(
                    "could not create subagent log directory {}: {error}",
                    parent.display()
                );
            }
        }
        Self { path }
    }

    fn append_line(&self, line: &str) {
        let mut file = match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(error) => {
                warn!(
                    "could not open subagent log {}: {error}",
                    self.path.display()
                );
                return;
            }
        };
        use std::io::Write;
        if let Err(error) = writeln!(file, "{line}") {
            warn!(
                "could not write subagent log {}: {error}",
                self.path.display()
            );
        }
    }

    fn append(&self, text: &str) {
        let mut file = match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(error) => {
                warn!(
                    "could not open subagent log {}: {error}",
                    self.path.display()
                );
                return;
            }
        };
        use std::io::Write;
        if let Err(error) = write!(file, "{text}") {
            warn!(
                "could not write subagent log {}: {error}",
                self.path.display()
            );
        }
    }
}

#[derive(Clone)]
struct DynProvider {
    inner: Arc<dyn ModelProvider>,
    activity: Option<SubagentActivityNotifier>,
    tracker: Option<SubagentActivityTracker>,
    logger: Option<SubagentLogger>,
}

#[async_trait]
impl ModelProvider for DynProvider {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }
    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        self.inner.fetch_models().await
    }
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        if let Some(ref activity) = self.activity {
            activity(SubagentActivity::ModelStreaming);
        }
        let res = self.inner.complete(messages, tools, options).await;
        if let Ok(ref msg) = res {
            if let Some(ref text) = msg.content {
                if let Some(ref l) = self.logger {
                    l.append_line(text);
                }
            }
        }
        res
    }
    async fn stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        if let Some(ref activity) = self.activity {
            activity(SubagentActivity::ModelStreaming);
        }
        let stream = self.inner.stream(messages, tools, options).await?;
        let tracker = self.tracker.clone();
        let logger = self.logger.clone();
        Ok(stream
            .map(move |event| {
                if let Ok(event) = &event {
                    if let Some(ref t) = tracker {
                        t.touch();
                    }
                    if let StreamEvent::ContentDelta(delta) = event {
                        if let Some(ref l) = logger {
                            l.append(delta);
                        }
                    }
                }
                event
            })
            .boxed())
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        self.inner.embed(texts).await
    }
}

#[derive(Clone)]
struct DynMemory(Arc<dyn MemoryEngine>);

#[async_trait]
impl MemoryEngine for DynMemory {
    async fn retrieve(&self, query: &str, limit: usize) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.0.retrieve(query, limit).await
    }
    async fn retrieve_cards(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.0.retrieve_cards(query, limit).await
    }
    async fn retrieve_cards_scoped(
        &self,
        query: &str,
        project_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.0
            .retrieve_cards_scoped(query, project_filter, limit)
            .await
    }
    async fn list_projects(&self) -> Result<Vec<String>, HarnessError> {
        self.0.list_projects().await
    }
    async fn save(&self, record: &MemoryRecord) -> Result<(), HarnessError> {
        self.0.save(record).await
    }
    async fn update(&self, id: &str, updated: &MemoryRecord) -> Result<(), HarnessError> {
        self.0.update(id, updated).await
    }
    async fn forget(&self, id: &str) -> Result<(), HarnessError> {
        self.0.forget(id).await
    }
    async fn add_note_pointer(&self, note_id: &str, pointer: &str) -> Result<(), HarnessError> {
        self.0.add_note_pointer(note_id, pointer).await
    }
    async fn remove_note_pointer(&self, note_id: &str) -> Result<(), HarnessError> {
        self.0.remove_note_pointer(note_id).await
    }
    async fn get_record(&self, id: &str) -> Result<Option<MemoryRecord>, HarnessError> {
        self.0.get_record(id).await
    }
    fn format_as_system_prompt(&self, memories: &[MemoryRecord]) -> String {
        self.0.format_as_system_prompt(memories)
    }
}

#[derive(Clone)]
struct DynNotes(Arc<dyn NotesEngine>);

#[async_trait]
impl NotesEngine for DynNotes {
    async fn save_note(
        &self,
        title: &str,
        content: &str,
        tags: &[String],
    ) -> Result<Note, HarnessError> {
        self.0.save_note(title, content, tags).await
    }
    async fn search_notes(&self, query: &str, limit: usize) -> Result<Vec<Note>, HarnessError> {
        self.0.search_notes(query, limit).await
    }
    async fn list_notes(&self, limit: usize, offset: usize) -> Result<Vec<Note>, HarnessError> {
        self.0.list_notes(limit, offset).await
    }
    async fn read_note(&self, id: &str) -> Result<Note, HarnessError> {
        self.0.read_note(id).await
    }
    async fn update_note(
        &self,
        id: &str,
        title: Option<&str>,
        content: Option<&str>,
        tags: Option<&[String]>,
    ) -> Result<Note, HarnessError> {
        self.0.update_note(id, title, content, tags).await
    }
    async fn delete_note(&self, id: &str) -> Result<bool, HarnessError> {
        self.0.delete_note(id).await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Completed {
        reply: String,
        finished_at: DateTime<Utc>,
    },
    Failed {
        error: String,
        finished_at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentTaskRecord {
    pub id: String,
    pub goal: String,
    pub context: Option<String>,
    pub status: SubagentStatus,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub log_path: Option<String>,
    /// The session that started the child. Its completion is reported to that session, not
    /// to whichever one is on screen when the child finishes.
    #[serde(default)]
    pub parent_session: Option<String>,
}

pub type SubagentCompletionNotifier = Arc<dyn Fn(&SubagentTaskRecord) + Send + Sync>;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SubagentTaskSpec {
    pub goal: String,
    pub context: Option<String>,
    /// Overrides the prompt sent to the child when set. Workers use it to attach images to the
    /// task without those data URLs leaking into the goal shown in the subagent list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// Monotonic milliseconds used by the inactivity watchdog.
fn monotonic_millis() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// A child ID unique to one child, whether or not another batch started in the same second.
///
/// The second alone is not enough: two `delegate_task` calls in the same second each start at
/// index 1, and a shared ID would overwrite the task record, the cancellation token and the log
/// path, leaving two children sharing one child session. The pid separates processes and the
/// counter separates children within one.
fn new_child_session_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    format!(
        "sub_{}_{}_{}",
        Utc::now().format("%Y%m%d_%H%M%S%3f"),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// Tracks whether a delegated child is still making progress.
#[derive(Clone)]
struct SubagentActivityTracker {
    id: String,
    goal: String,
    /// The session that started the child; the live row belongs to it.
    session: Option<String>,
    last_activity_ms: Arc<AtomicU64>,
    active_tools: Arc<std::sync::atomic::AtomicUsize>,
    notifier: Option<SubagentTaskEventNotifier>,
}

impl SubagentActivityTracker {
    fn new(
        id: String,
        goal: String,
        session: Option<String>,
        notifier: Option<SubagentTaskEventNotifier>,
    ) -> Self {
        Self {
            id,
            goal,
            session,
            last_activity_ms: Arc::new(AtomicU64::new(monotonic_millis())),
            active_tools: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            notifier,
        }
    }

    fn touch(&self) {
        self.last_activity_ms
            .store(monotonic_millis(), Ordering::Relaxed);
    }

    fn record(&self, activity: SubagentActivity) {
        match &activity {
            SubagentActivity::ToolStarted { .. } => {
                self.active_tools.fetch_add(1, Ordering::SeqCst);
            }
            SubagentActivity::ToolFinished { .. } => {
                let _ = self
                    .active_tools
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                        Some(n.saturating_sub(1))
                    });
            }
            _ => {}
        }
        self.touch();
        if let Some(notifier) = &self.notifier {
            notifier(SubagentTaskEvent::Progress {
                id: self.id.clone(),
                goal: self.goal.clone(),
                activity,
                session: self.session.clone(),
            });
        }
    }
}

fn notify_subagent_event(notifier: Option<&SubagentTaskEventNotifier>, event: SubagentTaskEvent) {
    if let Some(notifier) = notifier {
        notifier(event);
    }
}

fn current_event_notifier(
    slot: &Arc<RwLock<Option<SubagentTaskEventNotifier>>>,
) -> Option<SubagentTaskEventNotifier> {
    slot.try_read().ok().and_then(|guard| guard.clone())
}

/// How much of a finished child's report travels with its steer notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinishNotice {
    /// A delegated subagent: the parent agent already has the report in the task record, so the
    /// notice is one line and names the `poll` call that fetches the body.
    Summary,
    /// A worker: the user reads this notice themselves, so it carries the report body.
    Full,
}

/// Notice dropped into the parent conversation when a subagent finishes.
///
/// A delegated child's full reply is deliberately not inlined: it is already on the completion
/// card and in the task record, and pasting it into the parent turn doubles the transcript and
/// burns context. The parent can fetch it explicitly with
/// `delegate_task(action: "poll", task_id: "...")`.
fn subagent_steer_notice(
    id: &str,
    goal: &str,
    status: &SubagentStatus,
    notice: FinishNotice,
) -> String {
    if notice == FinishNotice::Full {
        let (status_label, output_text) = match status {
            SubagentStatus::Completed { reply, .. } => ("completed", reply.as_str()),
            SubagentStatus::Failed { error, .. } => ("failed", error.as_str()),
            _ => ("finished", ""),
        };
        return format!(
            "[SUBAGENT NOTIFICATION]\nSubagent [{}] (Goal: {}) {}.\nOutput:\n{}\n[/SUBAGENT NOTIFICATION]",
            id, goal, status_label, output_text
        );
    }

    match status {
        SubagentStatus::Failed { error, .. } => format!(
            "[SUBAGENT NOTIFICATION] Subagent [{}] (Goal: {}) failed: {}",
            id,
            truncate_chars(goal, SUBAGENT_NOTICE_GOAL_CHARS),
            truncate_chars(error, SUBAGENT_NOTICE_ERROR_CHARS)
        ),
        SubagentStatus::Completed { .. } => format!(
            "[SUBAGENT NOTIFICATION] Subagent [{}] (Goal: {}) completed. Use delegate_task(action: \"poll\", task_id: \"{}\") if you need its output.",
            id,
            truncate_chars(goal, SUBAGENT_NOTICE_GOAL_CHARS),
            id
        ),
        _ => format!(
            "[SUBAGENT NOTIFICATION] Subagent [{}] (Goal: {}) finished.",
            id,
            truncate_chars(goal, SUBAGENT_NOTICE_GOAL_CHARS)
        ),
    }
}

/// Keep a subagent notice readable on one line; the full text stays in the task record.
fn truncate_chars(text: &str, max_chars: usize) -> String {
    let flat = text.trim().replace('\n', " ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let cut: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

/// A plain-text summary of a child's tool call: its name and the one argument that identifies the
/// call. Presentation stays in the CLI; this is data the parent can put in a live block.
fn subagent_tool_command(name: &str, arguments: &serde_json::Value) -> String {
    const PRIMARY_KEYS: &[&str] = &[
        "command", "path", "file", "filepath", "query", "pattern", "url", "name", "goal", "text",
        "input",
    ];
    let detail = PRIMARY_KEYS
        .iter()
        .find_map(|key| arguments.get(*key))
        .and_then(|value| match value {
            serde_json::Value::String(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_default();
    let detail = if detail.is_empty() {
        match arguments {
            serde_json::Value::Object(map) if !map.is_empty() => {
                serde_json::to_string(arguments).unwrap_or_default()
            }
            _ => String::new(),
        }
    } else {
        detail.to_string()
    };
    let detail = truncate_chars(
        detail
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default(),
        SUBAGENT_TOOL_COMMAND_CHARS,
    );
    if detail.is_empty() {
        name.to_string()
    } else {
        format!("{name} · {detail}")
    }
}

/// Publish a finished child: store the record, emit the lifecycle event, call the completion
/// notifier, and drop a notice into the main conversation's steer queue.
///
/// Shared by delegated children and workers so both show up in the existing subagent UI and both
/// report their result back the same way.
async fn record_subagent_finish(
    tasks_state: &Arc<RwLock<HashMap<String, SubagentTaskRecord>>>,
    notifier: &Arc<RwLock<Option<SubagentCompletionNotifier>>>,
    event_notifier: Option<&SubagentTaskEventNotifier>,
    steer_handle: &SteerQueueHandle,
    record: SubagentTaskRecord,
    notice: FinishNotice,
) {
    let status = record.status.clone();
    let id = record.id.clone();
    let goal = record.goal.clone();

    {
        let mut tasks = tasks_state.write().await;
        tasks.insert(id.clone(), record.clone());
        prune_finished_tasks(&mut tasks);
    }

    notify_subagent_event(
        event_notifier,
        SubagentTaskEvent::Finished {
            record: record.clone(),
        },
    );

    if let Some(ref cb) = *notifier.read().await {
        cb(&record);
    }

    if let Some(ref steer) = *steer_handle.read().await {
        if let Ok(mut steer_q) = steer.lock() {
            steer_q.push_back(subagent_steer_notice(&id, &goal, &status, notice));
        }
    }
}

/// Keep the finished-children history bounded; see [`SUBAGENT_FINISHED_HISTORY`].
///
/// Running children are never touched: their record is what `kill` and the live row find.
fn prune_finished_tasks(tasks: &mut HashMap<String, SubagentTaskRecord>) {
    let finished: Vec<(DateTime<Utc>, String)> = tasks
        .values()
        .filter(|record| !matches!(record.status, SubagentStatus::Running))
        .map(|record| (record.started_at, record.id.clone()))
        .collect();
    let excess = finished.len().saturating_sub(SUBAGENT_FINISHED_HISTORY);
    if excess == 0 {
        return;
    }
    let mut ordered = finished;
    ordered.sort();
    for (_, id) in ordered.into_iter().take(excess) {
        tasks.remove(&id);
    }
}

/// Await a child turn until it finishes or stops making progress.
///
/// The old implementation put a wall-clock timeout around the whole turn, so a healthy child
/// that kept working was killed merely because it ran for too long. This watchdog measures the
/// gap between progress events instead: every streamed model response or tool event resets it.
async fn await_subagent_with_inactivity_timeout<F>(
    future: F,
    tracker: &SubagentActivityTracker,
    idle_timeout: Duration,
    cancel_token: &CancellationToken,
) -> Result<F::Output, String>
where
    F: Future,
{
    tokio::pin!(future);
    let check_interval = idle_timeout
        .min(Duration::from_secs(SUBAGENT_IDLE_CHECK_INTERVAL_SECS))
        .max(Duration::from_millis(SUBAGENT_IDLE_CHECK_FLOOR_MS));
    let mut ticker = tokio::time::interval(check_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;

    loop {
        tokio::select! {
            output = &mut future => return Ok(output),
            _ = cancel_token.cancelled() => return Err("subagent cancelled".to_string()),
            _ = ticker.tick() => {
                if tracker.active_tools.load(Ordering::SeqCst) > 0 {
                    tracker.touch();
                    continue;
                }
                let idle_limit_ms = u64::try_from(idle_timeout.as_millis()).unwrap_or(u64::MAX);
                let idle_ms = monotonic_millis().saturating_sub(
                    tracker.last_activity_ms.load(Ordering::Relaxed),
                );
                if idle_ms >= idle_limit_ms {
                    cancel_token.cancel();
                    return Err(format!(
                        "subagent made no progress for {} seconds",
                        idle_timeout.as_secs()
                    ));
                }
            }
        }
    }
}

pub type SteerQueueHandle = Arc<RwLock<Option<Arc<Mutex<VecDeque<String>>>>>>;

/// The steer queue of the session that asked for the work.
///
/// The tool's own handle follows whichever session is on screen. A child started by a turn
/// that is still running in another tab must report back to that turn, not to the tab the
/// user happens to be looking at when the child finishes.
fn session_steer_handle(fallback: &SteerQueueHandle) -> SteerQueueHandle {
    match crate::session_context::current_steer_queue() {
        Some(queue) => Arc::new(RwLock::new(Some(queue))),
        None => fallback.clone(),
    }
}

/// One slot of the orchestrator subagent pool: the client to run, its thinking level, and the
/// provider/model ids to bill the child's turns to.
///
/// The ids are the same strings the session's own turns are recorded under (the config provider id
/// and the raw model id), so the usage ledger can count a pool entry's runs separately from the
/// main model's. Without them, subagent spend has no identity to be counted by.
#[derive(Clone)]
pub struct SubagentPoolEntry {
    pub client: Arc<dyn ModelProvider>,
    pub effort: Option<ReasoningEffort>,
    pub provider_id: String,
    pub model: String,
}

pub struct DelegateTaskTool {
    /// The provider a child runs on. Swappable: the session's model can change after the tool is
    /// built, and a child must use the model the user selected, not the startup one.
    provider: std::sync::RwLock<Arc<dyn ModelProvider>>,
    memory: Arc<dyn MemoryEngine>,
    notes: Arc<dyn NotesEngine>,
    store: Option<Arc<SqliteSessionStore>>,
    config: Arc<RwLock<Config>>,
    max_concurrent: usize,
    tasks_state: Arc<RwLock<HashMap<String, SubagentTaskRecord>>>,
    notifier: Arc<RwLock<Option<SubagentCompletionNotifier>>>,
    event_notifier: Arc<RwLock<Option<SubagentTaskEventNotifier>>>,
    steer_handle: SteerQueueHandle,
    cancels: Arc<RwLock<HashMap<String, CancellationToken>>>,
    /// The interactive chat's approval gate, shared by workers and regular delegated children.
    /// A child now asks the same human as the main turn and inherits live auto/plan-mode state,
    /// so it cannot be used to bypass the gate. Only when no gate is attached (headless, `-p`,
    /// eval) does [`subagent_approver`] fall back to the fail-closed `NonInteractive` gate.
    session_approver: Arc<RwLock<Option<Arc<dyn Approver>>>>,
    /// Optional pool of subagent `(provider, reasoning_effort)` pairs configured by an active
    /// orchestrator preset. When non-empty, delegated children draw from this pool.
    subagent_pool: std::sync::RwLock<Vec<SubagentPoolEntry>>,
    subagent_cursor: std::sync::atomic::AtomicUsize,
}

impl DelegateTaskTool {
    pub fn new(
        provider: Arc<dyn ModelProvider>,
        memory: Arc<dyn MemoryEngine>,
        notes: Arc<dyn NotesEngine>,
        store: Option<Arc<SqliteSessionStore>>,
        config: Config,
    ) -> Self {
        Self {
            provider: std::sync::RwLock::new(provider),
            memory,
            notes,
            store,
            config: Arc::new(RwLock::new(config)),
            max_concurrent: 4,
            tasks_state: Arc::new(RwLock::new(HashMap::new())),
            notifier: Arc::new(RwLock::new(None)),
            event_notifier: Arc::new(RwLock::new(None)),
            steer_handle: Arc::new(RwLock::new(None)),
            cancels: Arc::new(RwLock::new(HashMap::new())),
            session_approver: Arc::new(RwLock::new(None)),
            subagent_pool: std::sync::RwLock::new(Vec::new()),
            subagent_cursor: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub async fn set_workspace_root(&self, root: std::path::PathBuf) {
        self.config.write().await.paths.workspace_root = root;
    }

    /// Rebind this session's children to a new provider, called wherever the live agent's
    /// provider is swapped so `/model` and `/default_model` reach delegated children too.
    pub fn set_provider(&self, provider: Arc<dyn ModelProvider>) {
        *self.provider.write().unwrap_or_else(|e| e.into_inner()) = provider;
    }

    /// The provider a newly spawned child runs on.
    fn provider(&self) -> Arc<dyn ModelProvider> {
        self.provider
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replace the subagent provider pool used when an orchestrator preset is active.
    /// Passing an empty `Vec` reverts delegated children to the session's main provider.
    pub fn set_subagent_pool(&self, pool: Vec<SubagentPoolEntry>) {
        *self
            .subagent_pool
            .write()
            .unwrap_or_else(|e| e.into_inner()) = pool;
        self.subagent_cursor
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Pick the pool slot for child `idx` from the orchestrator subagent pool if configured,
    /// otherwise fall back to the session provider.
    fn subagent_provider_for(&self, idx: Option<usize>) -> SubagentPoolEntry {
        let pool = self.subagent_pool.read().unwrap_or_else(|e| e.into_inner());
        if pool.is_empty() {
            // An empty model marks "identity unknown": this slot has no name to bill runs to.
            return SubagentPoolEntry {
                client: self.provider(),
                effort: None,
                provider_id: self.provider().provider_id().to_string(),
                model: String::new(),
            };
        }
        let slot = match idx {
            Some(i) => i % pool.len(),
            None => {
                self.subagent_cursor
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    % pool.len()
            }
        };
        pool[slot].clone()
    }

    pub fn set_notifier(&self, notifier: SubagentCompletionNotifier) {
        if let Ok(mut lock) = self.notifier.try_write() {
            *lock = Some(notifier);
        }
    }

    /// Register a listener for child lifecycle and progress events.
    pub fn set_event_notifier(&self, notifier: SubagentTaskEventNotifier) {
        if let Ok(mut lock) = self.event_notifier.try_write() {
            *lock = Some(notifier);
        }
    }

    pub fn set_steer_handle(&self, steer_handle: Arc<Mutex<VecDeque<String>>>) {
        if let Ok(mut lock) = self.steer_handle.try_write() {
            *lock = Some(steer_handle);
        }
    }

    /// Give this session's children (workers and regular delegated subagents) the chat's approval
    /// gate. Without one, both fall back to fail-closed under `approval = ask`.
    ///
    /// The name is kept for API compatibility; the approver is no longer worker-only.
    pub fn set_worker_approver(&self, approver: Arc<dyn Approver>) {
        if let Ok(mut lock) = self.session_approver.try_write() {
            *lock = Some(approver);
        }
    }

    /// The session gate attached by an interactive host, if any. Workers and regular children
    /// read it through the same helper so the two paths cannot drift apart; `None` still means
    /// no human is reachable and the child must fail closed.
    fn attached_approver(&self) -> Option<Arc<dyn Approver>> {
        self.session_approver
            .try_read()
            .ok()
            .and_then(|lock| lock.clone())
    }

    /// Run a saved worker profile against a fork of `source_session_id`.
    ///
    /// The fork is the point: the worker replays the conversation as it stood when it was invoked,
    /// so "fix this issue" means the same thing to it as it does to the main session. The child is
    /// named `worker:<name>`, which is what hides it from the resumable session picker.
    ///
    /// `provider` must already be bound to the profile's model — the CLI builds it from the same
    /// credential manager and catalog as the main provider.
    pub async fn spawn_worker(
        &self,
        name: &str,
        task: &str,
        prompt: Option<&str>,
        source_session_id: &str,
        provider: Arc<dyn ModelProvider>,
        profile: &WorkerProfile,
    ) -> Result<String, HarnessError> {
        let store = self.store.clone().ok_or_else(|| {
            HarnessError::SessionError(
                "worker needs a session store to fork the current conversation".to_string(),
            )
        })?;

        let label = format!("worker:{name}");
        let child_id = store.fork_session(source_session_id, Some(&label)).await?;
        store.set_name(&child_id, &label).await?;
        store
            .set_model(&child_id, &profile.provider, &profile.model)
            .await?;

        let config = self.config.read().await.clone();
        let started_at = Utc::now();
        let parent_session = crate::session_context::current();
        let log_path = config
            .paths
            .jobs_dir
            .join(format!("{child_id}.log"))
            .to_string_lossy()
            .to_string();
        let record = SubagentTaskRecord {
            id: child_id.clone(),
            goal: task.to_string(),
            context: Some(format!("worker profile: {label}")),
            status: SubagentStatus::Running,
            started_at,
            log_path: Some(log_path.clone()),
            parent_session: parent_session.clone(),
        };
        self.tasks_state
            .write()
            .await
            .insert(child_id.clone(), record);

        let event_notifier_slot = self.event_notifier.clone();
        let event_notifier = current_event_notifier(&event_notifier_slot);
        notify_subagent_event(
            event_notifier.as_ref(),
            SubagentTaskEvent::Started {
                id: child_id.clone(),
                goal: task.to_string(),
                session: parent_session.clone(),
            },
        );

        let cancel = CancellationToken::new();
        self.cancels
            .write()
            .await
            .insert(child_id.clone(), cancel.clone());

        let memory = self.memory.clone();
        let notes = self.notes.clone();
        let tasks_state = self.tasks_state.clone();
        let cancels = self.cancels.clone();
        let notifier = self.notifier.clone();
        let steer_handle = session_steer_handle(&self.steer_handle);
        let approver = self.attached_approver();
        // A worker is a child run too: bill it to its profile's provider/model, not to the pool.
        let slot = SubagentPoolEntry {
            client: provider,
            effort: profile.reasoning_effort,
            provider_id: profile.provider.clone(),
            model: profile.model.clone(),
        };
        let cid = child_id.clone();
        let goal = task.to_string();
        let prompt = prompt.map(str::to_string);

        tokio::spawn(async move {
            let (id, goal, res) = run_single_subagent(
                slot,
                memory,
                notes,
                Some(store),
                config,
                cid.clone(),
                SubagentTaskSpec {
                    goal: goal.clone(),
                    context: None,
                    prompt,
                },
                cancel,
                event_notifier,
                approver,
                parent_session.clone(),
            )
            .await;

            cancels.write().await.remove(&cid);

            let finished_at = Utc::now();
            let status = match res {
                Ok(reply) => SubagentStatus::Completed { reply, finished_at },
                Err(error) => SubagentStatus::Failed { error, finished_at },
            };
            let finished_record = SubagentTaskRecord {
                id,
                goal,
                context: Some(format!("worker profile: {label}")),
                status,
                started_at,
                log_path: Some(log_path),
                parent_session: parent_session.clone(),
            };

            let latest_event_notifier = current_event_notifier(&event_notifier_slot);
            record_subagent_finish(
                &tasks_state,
                &notifier,
                latest_event_notifier.as_ref(),
                &steer_handle,
                finished_record,
                FinishNotice::Full,
            )
            .await;
        });

        Ok(child_id)
    }

    pub fn with_notifier(self, notifier: SubagentCompletionNotifier) -> Self {
        if let Ok(mut lock) = self.notifier.try_write() {
            *lock = Some(notifier);
        }
        self
    }

    pub fn with_steer_handle(self, steer_handle: Arc<Mutex<VecDeque<String>>>) -> Self {
        if let Ok(mut lock) = self.steer_handle.try_write() {
            *lock = Some(steer_handle);
        }
        self
    }

    pub async fn list_tasks(&self) -> Vec<SubagentTaskRecord> {
        self.tasks_state.read().await.values().cloned().collect()
    }

    pub async fn kill(&self, id: &str) -> bool {
        let mut tasks = self.tasks_state.write().await;
        if let Some(record) = tasks.get_mut(id) {
            if matches!(record.status, SubagentStatus::Running) {
                record.status = SubagentStatus::Failed {
                    error: "killed by user".to_string(),
                    finished_at: Utc::now(),
                };
                if let Some(cancel) = self.cancels.read().await.get(id) {
                    cancel.cancel();
                }
                return true;
            }
        }
        false
    }

    /// Run exactly one blocking implementation pass on pool entry 0, the implementer.
    ///
    /// The single task goes through [`Self::spawn_blocking`], so the child gets the session's
    /// approval gate, the idle watchdog, a task record in `/subagents` and its own job log.
    /// `spawn_blocking` resolves child 0 with `subagent_provider_for(Some(0))`.
    pub async fn implement_once(
        &self,
        plan: &str,
        cancel_token: &CancellationToken,
    ) -> Result<String, String> {
        let goal = plan
            .lines()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .unwrap_or("implement the plan");
        let task = SubagentTaskSpec {
            goal: truncate_chars(goal, SUBAGENT_NOTICE_GOAL_CHARS),
            context: None,
            prompt: Some(implementer_prompt(plan)),
        };
        let event_notifier = current_event_notifier(&self.event_notifier);
        self.spawn_blocking("implement", vec![task], event_notifier, cancel_token, 0)
            .await
            .map(|result| result.content)
            .map_err(|error| error.to_string())
    }
}

/// Keep a subagent reply within [`SUBAGENT_REPLY_CHARS`], naming the job log that holds the rest.
fn clip_subagent_reply(reply: &str, log_path: &std::path::Path) -> String {
    if reply.len() <= SUBAGENT_REPLY_CHARS {
        return reply.to_string();
    }
    let marker = format!(
        "\n\n[subagent reply clipped to {SUBAGENT_REPLY_CHARS} characters; the full report is in {}]",
        log_path.display()
    );
    crate::tools::clip_middle(reply, SUBAGENT_REPLY_CHARS, &marker)
}

/// The approver a delegated child runs under when its caller supplied none.
///
/// An interactive host supplies the session's gate for both workers and regular children, so an
/// `ask` child puts its request to the same human (and shares live auto/plan-mode state) instead
/// of being denied outright. Without a supplied gate — headless, `-p`, eval — the *session's*
/// approval mode still applies: `tools.approval = allow` (or `--yes`) is the user's standing
/// "yes", `deny` refuses as it says, and only `ask` fails closed because there is nobody to ask.
fn subagent_approver(mode: ApprovalMode, provided: Option<Arc<dyn Approver>>) -> Arc<dyn Approver> {
    if let Some(approver) = provided {
        return approver;
    }
    match mode {
        ApprovalMode::Allow => Arc::new(AllowAll),
        ApprovalMode::Deny => Arc::new(DenyAll),
        ApprovalMode::Ask => Arc::new(NonInteractive::new(
            "delegated subagent: interactive approval is unavailable in background execution",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_single_subagent(
    slot: SubagentPoolEntry,
    memory: Arc<dyn MemoryEngine>,
    notes: Arc<dyn NotesEngine>,
    store: Option<Arc<SqliteSessionStore>>,
    config: Config,
    child_session_id: String,
    task: SubagentTaskSpec,
    sub_cancel: CancellationToken,
    event_notifier: Option<SubagentTaskEventNotifier>,
    approver: Option<Arc<dyn Approver>>,
    parent_session: Option<String>,
) -> (String, String, Result<String, String>) {
    let SubagentPoolEntry {
        client: provider,
        effort,
        provider_id,
        model,
    } = slot;
    let child_registry = Arc::new(DefaultToolRegistry::new());
    if let Err(e) = register_child_tools(&config, &child_session_id, &child_registry).await {
        warn!(
            "Failed to register tools for subagent {}: {}",
            child_session_id, e
        );
        return (
            child_session_id,
            task.goal,
            Err(format!("failed to register child tools: {e}")),
        );
    }

    let mut child_cfg = config.agent.clone();
    child_cfg.max_consecutive_failures = 5;
    child_cfg.require_hitl_for_mutation = config.agent.require_hitl_for_mutation;

    let log_path = config
        .paths
        .jobs_dir
        .join(format!("{}.log", child_session_id));
    let logger = SubagentLogger::new(log_path);
    log_subagent_start(&logger, &child_session_id, &task);

    let tracker = SubagentActivityTracker::new(
        child_session_id.clone(),
        task.goal.clone(),
        parent_session,
        event_notifier,
    );
    let activity_tracker = tracker.clone();
    let provider = Arc::new(DynProvider {
        inner: provider,
        activity: Some(Arc::new(move |activity| activity_tracker.record(activity))),
        tracker: Some(tracker.clone()),
        logger: Some(logger.clone()),
    });
    let memory = Arc::new(DynMemory(memory));
    let notes = Arc::new(DynNotes(notes));

    let approver: Arc<dyn Approver> = subagent_approver(config.tools.approval, approver);
    let mut agent = build_child_agent(
        provider,
        memory,
        notes,
        child_registry,
        child_cfg,
        config.tools.permissions.clone(),
        approver,
        subagent_observer(tracker.clone(), logger.clone()),
    );

    if let Some(effort) = effort {
        agent.set_reasoning_effort(Some(effort));
    }

    if let Some(s) = store {
        if let Err(error) = s.ensure_session(&child_session_id).await {
            warn!(
                "could not persist the delegated child session {}: {error}",
                child_session_id
            );
        }
        agent = agent.with_session(SessionBinding {
            store: s,
            session_id: child_session_id.clone(),
            resume_max_messages: config.session.resume_max_messages,
        });
    }

    let prompt = subagent_prompt(&task);

    let run_future = agent.run_turn(&prompt, sub_cancel.clone());
    let run = match await_subagent_with_inactivity_timeout(
        run_future,
        &tracker,
        Duration::from_secs(SUBAGENT_IDLE_TIMEOUT_SECS),
        &sub_cancel,
    )
    .await
    {
        Ok(Ok(turn)) => Ok(turn),
        Ok(Err(e)) => Err(format!("agent turn error: {e}")),
        Err(e) => Err(e),
    };
    if let Ok(turn) = &run {
        record_subagent_usage(&config, &provider_id, &model, &child_session_id, turn).await;
    }
    let outcome = run.map(|turn| turn.reply);

    log_subagent_outcome(&logger, &outcome);

    // The log above holds the whole reply; what travels back to the parent is bounded.
    let outcome = outcome.map(|reply| clip_subagent_reply(&reply, &logger.path));

    (child_session_id, task.goal, outcome)
}

/// Register the child's tool surface, scoped to its own session so its todos and jobs do not mix
/// with the parent's.
async fn register_child_tools(
    config: &Config,
    child_session_id: &str,
    child_registry: &Arc<DefaultToolRegistry>,
) -> Result<(), HarnessError> {
    let read_cache = crate::tools::ReadCache::new();
    let sudo_cache = Arc::new(std::sync::Mutex::new(None));
    let reg_dyn: Arc<dyn ToolRegistry> = child_registry.clone();
    let todo_scope = crate::tools::TodoScope::new(config.paths.todos_dir.clone(), child_session_id);
    crate::tools::register_core_tools_with_sudo(
        &reg_dyn,
        config,
        read_cache,
        Some(sudo_cache),
        None,
        todo_scope,
    )
    .await
    .map(|_queue| ())?;

    // The implementer writes files, so its registry gets the same snapshot-before-write hook as
    // the main agent's. Registered as middleware so the copy happens immediately before a write.
    let checkpoints = Arc::new(crate::CheckpointController::new(
        config.paths.checkpoints_dir.clone(),
        config.paths.workspace_root.clone(),
        &config.checkpoints,
    ));
    child_registry
        .register_middleware(Arc::new(crate::CheckpointMiddleware::new(checkpoints)))
        .await;
    Ok(())
}

/// Write the child's opening lines to its job log.
fn log_subagent_start(logger: &SubagentLogger, child_session_id: &str, task: &SubagentTaskSpec) {
    let now_str = Utc::now().format("%Y-%m-%d %H:%M:%S UTC");
    logger.append_line(&format!(
        "=== Subagent Started: {child_session_id} [{now_str}] ==="
    ));
    logger.append_line(&format!("Goal: {}", task.goal));
    if let Some(ctx) = &task.context {
        logger.append_line(&format!("Context: {ctx}"));
    }
    logger.append_line("──────────────────────────────────────────────────");
}

/// The observer that mirrors a child's activity into its log and the parent's task record.
fn subagent_observer(
    observer_tracker: SubagentActivityTracker,
    log_obs: SubagentLogger,
) -> crate::agent::AgentObserver {
    Arc::new(move |event| match event {
        AgentEvent::ReasoningDelta(delta) => {
            log_obs.append(&delta);
            observer_tracker.touch();
        }
        AgentEvent::ToolExecuting { name, arguments } => {
            let args_str = serde_json::to_string(&arguments).unwrap_or_default();
            log_obs.append_line(&format!("\n▶ Tool Call: {name} {args_str}"));
            observer_tracker.record(SubagentActivity::ToolStarted {
                command: subagent_tool_command(&name, &arguments),
                name,
            });
        }
        AgentEvent::ToolOutput { name, chunk } => {
            // The parent's delegate row is one line: forward the chunk and let it pick the newest
            // line. The child's full log keeps every byte.
            observer_tracker.record(SubagentActivity::ToolOutput { name, chunk });
        }
        AgentEvent::ToolExecuted {
            name,
            output,
            is_error,
        } => {
            let status = if is_error { "FAILED" } else { "SUCCESS" };
            log_obs.append_line(&format!("✔ Tool Result [{name}] ({status}):\n{output}\n"));
            observer_tracker.record(SubagentActivity::ToolFinished {
                name,
                is_error,
                output,
            });
        }
        _ => {
            observer_tracker.touch();
        }
    })
}

/// Assemble the child agent from its provider, engines, tool registry, and the session's policy.
#[allow(clippy::too_many_arguments)]
fn build_child_agent(
    provider: Arc<DynProvider>,
    memory: Arc<DynMemory>,
    notes: Arc<DynNotes>,
    child_registry: Arc<DefaultToolRegistry>,
    child_cfg: crate::agent::AgentConfig,
    permissions: Vec<crate::permission::PermissionRule>,
    approver: Arc<dyn Approver>,
    observer: crate::agent::AgentObserver,
) -> Agent<DynProvider, DynMemory, DynNotes, DefaultToolRegistry> {
    Agent::new(provider, memory, notes, child_registry, child_cfg)
        .with_permissions(
            crate::permission::PermissionEngine::validate(permissions).unwrap_or_default(),
        )
        .with_approval(approver, ApprovalSettings::default())
        .with_observer(observer)
}

/// The prompt a child is sent: its explicit prompt, else its goal with any context attached.
fn subagent_prompt(task: &SubagentTaskSpec) -> String {
    match &task.prompt {
        Some(prompt) => prompt.clone(),
        None => match &task.context {
            Some(ctx) => format!("GOAL: {}\n\nCONTEXT:\n{}", task.goal, ctx),
            None => format!("GOAL: {}", task.goal),
        },
    }
}

/// Write one finished child run to `usage.db` as a `delegate` row.
///
/// Best-effort, like every other accounting path: a child that ran is not failed by a ledger that
/// would not open, and a provider that reported no usage writes nothing rather than a zero. An
/// empty `provider_id` or `model` means the slot has no identity to bill to (the session-provider
/// fallback), so the run is not recorded under a name nobody could count later.
async fn record_subagent_usage(
    config: &Config,
    provider_id: &str,
    model: &str,
    child_session_id: &str,
    outcome: &TurnOutcome,
) {
    if provider_id.is_empty() || model.is_empty() {
        return;
    }
    // shortcut: one ledger open per child run. Children run for seconds, so the open is noise;
    // hold a handle here if child runs ever become short and frequent.
    let Ok(ledger) = UsageLedger::open(Some(config.paths.usage_db.clone())) else {
        warn!("could not open the usage ledger for a subagent run");
        return;
    };
    if let Err(error) = ledger
        .record_turn(
            provider_id,
            model,
            Some(child_session_id),
            outcome,
            SOURCE_DELEGATE,
            &config.usage.price_table(),
        )
        .await
    {
        warn!("could not record subagent usage: {error}");
    }
}

/// Write the child's closing lines to its job log.
fn log_subagent_outcome(logger: &SubagentLogger, outcome: &Result<String, String>) {
    let now_str = Utc::now().format("%Y-%m-%d %H:%M:%S UTC");
    match outcome {
        Ok(reply) => {
            logger.append_line(&format!("\n=== Subagent Completed [{now_str}] ==="));
            logger.append_line(&format!("Reply:\n{reply}"));
        }
        Err(e) => {
            logger.append_line(&format!("\n=== Subagent Failed [{now_str}] ==="));
            logger.append_line(&format!("Error: {e}"));
        }
    }
}

/// The delegate tool's actions, one method each.
impl DelegateTaskTool {
    /// `action: list` — every delegated task this session knows about, oldest first.
    async fn list_action(&self, call_id: &str) -> ToolResult {
        let state = self.tasks_state.read().await;
        if state.is_empty() {
            return ToolResult::success(call_id, "No delegated subagent tasks in this session.");
        }
        let mut list: Vec<&SubagentTaskRecord> = state.values().collect();
        list.sort_by_key(|r| r.started_at);
        let mut out = format!("### Delegated Subagent Tasks ({} total)\n\n", list.len());
        for item in list {
            let (status_str, extra) = match &item.status {
                SubagentStatus::Running => {
                    let elapsed = Utc::now()
                        .signed_duration_since(item.started_at)
                        .num_seconds()
                        .max(0);
                    ("Running", format!("(running for {}s)", elapsed))
                }
                SubagentStatus::Completed { finished_at, .. } => {
                    let dur = finished_at
                        .signed_duration_since(item.started_at)
                        .num_seconds()
                        .max(0);
                    ("Completed", format!("(completed in {}s)", dur))
                }
                SubagentStatus::Failed { error, finished_at } => {
                    let dur = finished_at
                        .signed_duration_since(item.started_at)
                        .num_seconds()
                        .max(0);
                    ("Failed", format!("(failed in {}s: {})", dur, error))
                }
            };
            out.push_str(&format!(
                "- **[{}]** Goal: {}\n  Status: {} {}\n",
                item.id, item.goal, status_str, extra
            ));
        }
        ToolResult::success(call_id, out.trim())
    }

    /// `action: poll` — one task by id, or every finished task when no id is given.
    async fn poll_action(&self, call_id: &str, arguments: &serde_json::Value) -> ToolResult {
        let state = self.tasks_state.read().await;
        if let Some(target_id) = arguments.get("task_id").and_then(|t| t.as_str()) {
            if let Some(task) = state.get(target_id) {
                let msg = match &task.status {
                    SubagentStatus::Running => {
                        let elapsed = Utc::now()
                            .signed_duration_since(task.started_at)
                            .num_seconds()
                            .max(0);
                        format!(
                            "Subagent [{}] is still running (Goal: {}). Elapsed: {}s.",
                            task.id, task.goal, elapsed
                        )
                    }
                    SubagentStatus::Completed { reply, finished_at } => {
                        let dur = finished_at
                            .signed_duration_since(task.started_at)
                            .num_seconds()
                            .max(0);
                        format!(
                            "Subagent [{}] completed in {}s (Goal: {}).\n\n### Output:\n{}",
                            task.id, dur, task.goal, reply
                        )
                    }
                    SubagentStatus::Failed { error, finished_at } => {
                        let dur = finished_at
                            .signed_duration_since(task.started_at)
                            .num_seconds()
                            .max(0);
                        format!(
                            "Subagent [{}] failed in {}s (Goal: {}).\n\n### Error:\n{}",
                            task.id, dur, task.goal, error
                        )
                    }
                };
                ToolResult::success(call_id, msg)
            } else {
                ToolResult::error(
                    call_id,
                    format!("No subagent task found with ID '{}'", target_id),
                )
            }
        } else {
            let finished: Vec<&SubagentTaskRecord> = state
                .values()
                .filter(|r| !matches!(r.status, SubagentStatus::Running))
                .collect();
            if finished.is_empty() {
                return ToolResult::success(call_id, "No subagent tasks have completed yet.");
            }
            let mut out = String::from("### Completed Subagent Results\n\n");
            for task in finished {
                match &task.status {
                    SubagentStatus::Completed { reply, .. } => {
                        out.push_str(&format!(
                            "#### [{}] Goal: {}\n**Status:** Completed\n**Output:**\n{}\n\n",
                            task.id,
                            task.goal,
                            reply.trim()
                        ));
                    }
                    SubagentStatus::Failed { error, .. } => {
                        out.push_str(&format!(
                            "#### [{}] Goal: {}\n**Status:** Failed\n**Error:** {}\n\n",
                            task.id, task.goal, error
                        ));
                    }
                    _ => {}
                }
            }
            ToolResult::success(call_id, out.trim())
        }
    }

    /// `action: wait` — poll until the named task (or every task) is no longer running.
    async fn wait_action(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let target_id = arguments
            .get("task_id")
            .and_then(|t| t.as_str())
            .map(|s| s.to_string());
        let timeout_secs = arguments
            .get("timeout_secs")
            .and_then(|t| t.as_u64())
            .unwrap_or(SUBAGENT_WAIT_TIMEOUT_SECS);
        let start_wait = std::time::Instant::now();
        let mut interval = tokio::time::interval(Duration::from_millis(SUBAGENT_WAIT_POLL_MS));

        loop {
            if cancel_token.is_cancelled() {
                return Err(HarnessError::Cancelled);
            }
            if start_wait.elapsed() >= Duration::from_secs(timeout_secs) {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Timed out waiting for subagents after {}s", timeout_secs),
                ));
            }

            let all_done = {
                let state = self.tasks_state.read().await;
                if let Some(ref tid) = target_id {
                    match state.get(tid) {
                        Some(task) => !matches!(task.status, SubagentStatus::Running),
                        None => {
                            return Ok(ToolResult::error(
                                call_id,
                                format!("No subagent task with ID '{}'", tid),
                            ))
                        }
                    }
                } else {
                    // The same session scope the report below uses — another tab's running child
                    // is not this conversation's to wait on — and an empty table is *done*. A
                    // parent that called wait after its children had already finished used to sit
                    // out the whole five-minute timeout before being told nothing was running.
                    let session = crate::session_context::current();
                    state
                        .values()
                        .filter(|task| match (&session, &task.parent_session) {
                            (Some(current), Some(owner)) => current == owner,
                            _ => true,
                        })
                        .all(|task| !matches!(task.status, SubagentStatus::Running))
                }
            };

            if all_done {
                break;
            }
            interval.tick().await;
        }

        let state = self.tasks_state.read().await;
        let mut out = String::from("### Subagent Task Results\n\n");
        let mut items: Vec<&SubagentTaskRecord> = if let Some(ref tid) = target_id {
            state.get(tid).into_iter().collect()
        } else {
            // Only this session's children: another tab's tasks are not this conversation's
            // business.
            let session = crate::session_context::current();
            state
                .values()
                .filter(|task| match (&session, &task.parent_session) {
                    (Some(current), Some(owner)) => current == owner,
                    // A task with no recorded owner predates the session scope: show it.
                    _ => true,
                })
                .collect()
        };
        items.sort_by_key(|r| r.started_at);
        if items.is_empty() {
            return Ok(ToolResult::success(
                call_id,
                "No subagent tasks to report in this session.",
            ));
        }
        for task in items {
            out.push_str(&format!("#### [{}] Goal: {}\n", task.id, task.goal));
            match &task.status {
                SubagentStatus::Completed { reply, .. } => {
                    out.push_str(&format!(
                        "**Status:** Completed\n**Output:**\n{}\n\n",
                        reply.trim()
                    ));
                }
                SubagentStatus::Failed { error, .. } => {
                    out.push_str(&format!("**Status:** Failed\n**Error:** {}\n\n", error));
                }
                SubagentStatus::Running => {
                    out.push_str("**Status:** Running\n\n");
                }
            }
        }
        Ok(ToolResult::success(call_id, out.trim()))
    }

    /// `action: spawn` — parse the task list and hand it to the blocking or background path.
    async fn spawn_action(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let tasks: Vec<SubagentTaskSpec> = match arguments.get("tasks") {
            Some(t) => match serde_json::from_value(t.clone()) {
                Ok(v) => v,
                Err(e) => {
                    return Ok(ToolResult::error(
                        call_id,
                        format!("invalid tasks array: {e}"),
                    ));
                }
            },
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "missing required 'tasks' argument for spawn",
                ));
            }
        };

        if tasks.is_empty() {
            return Ok(ToolResult::error(
                call_id,
                "'tasks' list must contain at least 1 task",
            ));
        }

        // A blank goal runs a child turn whose whole prompt is `GOAL: `, and it shows as an empty
        // row in every list afterwards. Refuse it at the door, naming which task.
        if let Some(index) = tasks.iter().position(|task| task.goal.trim().is_empty()) {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "task {} has an empty 'goal'; every task needs a goal the child can act on",
                    index + 1
                ),
            ));
        }

        let background = arguments
            .get("background")
            .and_then(|b| b.as_bool())
            .unwrap_or(true);
        let event_notifier = current_event_notifier(&self.event_notifier);

        // The cap is a concurrency limit, not a queue: the surplus used to be dropped without a
        // word, so a caller asking for six tasks got four and was told all six were running. Say
        // it in the result instead.
        let requested = tasks.len();
        let tasks_to_run: Vec<SubagentTaskSpec> =
            tasks.into_iter().take(self.max_concurrent).collect();
        let not_started = requested.saturating_sub(tasks_to_run.len());
        let total = tasks_to_run.len();
        info!(
            "Spawning {} subagent task(s) via delegate_task (background={}, not_started={})",
            total, background, not_started
        );

        if !background {
            return self
                .spawn_blocking(
                    call_id,
                    tasks_to_run,
                    event_notifier,
                    cancel_token,
                    not_started,
                )
                .await;
        }
        self.spawn_background(call_id, tasks_to_run, event_notifier, not_started)
            .await
    }

    /// Synchronous blocking mode: run each child on a join set and wait for all of them.
    async fn spawn_blocking(
        &self,
        call_id: &str,
        tasks_to_run: Vec<SubagentTaskSpec>,
        event_notifier: Option<SubagentTaskEventNotifier>,
        cancel_token: &CancellationToken,
        not_started: usize,
    ) -> Result<ToolResult, HarnessError> {
        let mut join_set = JoinSet::new();
        let current_cfg = self.config.read().await.clone();
        // A blocking child runs while its parent turn is live: hand it the same approver as the
        // parent so an `ask` prompt goes to the human, not to a fail-closed background gate.
        let approver = self.attached_approver();
        for (idx, task) in tasks_to_run.into_iter().enumerate() {
            let slot = self.subagent_provider_for(Some(idx));
            let memory = self.memory.clone();
            let notes = self.notes.clone();
            let store = self.store.clone();
            let config = current_cfg.clone();
            let sub_cancel = cancel_token.child_token();
            let sub_idx = idx + 1;
            let started_at = Utc::now();
            let child_session_id = new_child_session_id();
            let goal = task.goal.clone();
            let context = task.context.clone();
            let child_event_notifier = event_notifier.clone();
            let parent_session = crate::session_context::current();
            let child_approver = approver.clone();

            notify_subagent_event(
                child_event_notifier.as_ref(),
                SubagentTaskEvent::Started {
                    id: child_session_id.clone(),
                    goal: goal.clone(),
                    session: parent_session.clone(),
                },
            );

            let panic_id = child_session_id.clone();
            let panic_goal = goal.clone();
            join_set.spawn(async move {
                // A panicking child must still report: unwinding past the join used to leave the
                // task `Running` for the rest of the process, with a live row and a cancel token
                // nobody would ever clear.
                let outcome = std::panic::AssertUnwindSafe(run_single_subagent(
                    slot,
                    memory,
                    notes,
                    store,
                    config,
                    child_session_id,
                    task,
                    sub_cancel,
                    child_event_notifier,
                    child_approver,
                    parent_session.clone(),
                ))
                .catch_unwind()
                .await;
                match outcome {
                    Ok((id, goal, res)) => {
                        (sub_idx, id, goal, res, started_at, context, parent_session)
                    }
                    Err(_) => (
                        sub_idx,
                        panic_id,
                        panic_goal,
                        Err(PANICKED_SUBAGENT.to_string()),
                        started_at,
                        context,
                        parent_session,
                    ),
                }
            });
        }

        let mut results = Vec::new();
        while let Some(res) = join_set.join_next().await {
            match res {
                Ok((idx, id, goal, outcome, started_at, context, parent_session)) => {
                    let finished_at = Utc::now();
                    let status = match &outcome {
                        Ok(reply) => SubagentStatus::Completed {
                            reply: reply.clone(),
                            finished_at,
                        },
                        Err(error) => SubagentStatus::Failed {
                            error: error.clone(),
                            finished_at,
                        },
                    };
                    let log_path_str = current_cfg
                        .paths
                        .jobs_dir
                        .join(format!("{}.log", id))
                        .to_string_lossy()
                        .to_string();
                    let record = SubagentTaskRecord {
                        id: id.clone(),
                        goal: goal.clone(),
                        context,
                        status,
                        started_at,
                        log_path: Some(log_path_str),
                        parent_session,
                    };
                    {
                        let mut tasks = self.tasks_state.write().await;
                        tasks.insert(id.clone(), record.clone());
                        prune_finished_tasks(&mut tasks);
                    }
                    notify_subagent_event(
                        event_notifier.as_ref(),
                        SubagentTaskEvent::Finished { record },
                    );
                    results.push((idx, goal, outcome));
                }
                Err(e) => {
                    // Only an abort reaches here — a child's own panic is caught inside it — and the
                    // index lives in the task that is gone. Report it after the real ones instead of
                    // reusing task 1's number.
                    results.push((
                        usize::MAX,
                        "an aborted task".to_string(),
                        Err(format!("task aborted: {e}")),
                    ));
                }
            }
        }

        let mut report = Self::render_sync_results(results);
        if not_started > 0 {
            report.push_str(&self.not_started_warning(not_started));
        }
        Ok(ToolResult::success(call_id, report.trim()))
    }

    /// The one sentence a truncated spawn owes its caller.
    fn not_started_warning(&self, not_started: usize) -> String {
        format!(
            "\n**Warning:** {not_started} task(s) were not started. At most {} subagents run at \
             once; re-issue these as a second call.\n",
            self.max_concurrent
        )
    }

    /// The blocking path's report, in the order the model asked for the tasks.
    fn render_sync_results(results: Vec<(usize, String, Result<String, String>)>) -> String {
        let mut results = results;
        results.sort_by_key(|(idx, _, _)| *idx);
        let mut output = String::from("### Subagent Task Results\n\n");
        for (idx, goal, res) in results {
            output.push_str(&format!("#### [Subagent {}] Goal: {}\n", idx, goal));
            match res {
                Ok(reply) => {
                    output.push_str(&format!(
                        "**Status:** Completed\n**Output:**\n{}\n\n",
                        reply.trim()
                    ));
                }
                Err(err) => {
                    output.push_str(&format!("**Status:** Failed\n**Error:** {}\n\n", err));
                }
            }
        }
        output
    }

    /// Asynchronous background mode: spawn detached Tokio tasks and return immediately.
    async fn spawn_background(
        &self,
        call_id: &str,
        tasks_to_run: Vec<SubagentTaskSpec>,
        event_notifier: Option<SubagentTaskEventNotifier>,
        not_started: usize,
    ) -> Result<ToolResult, HarnessError> {
        let mut dispatched = Vec::new();
        let now = Utc::now();
        let current_cfg = self.config.read().await.clone();

        for task in tasks_to_run {
            let dispatched_task = self
                .dispatch_background_task(task, now, &current_cfg, event_notifier.as_ref())
                .await;
            dispatched.push(dispatched_task);
        }

        let mut out = format!(
            "### Subagent Task(s) Dispatched in Background ({} tasks)\n\n",
            dispatched.len()
        );
        for (id, goal) in &dispatched {
            out.push_str(&format!(
                "- **[{}]** Goal: {}\n  Status: running\n",
                id, goal
            ));
        }
        out.push_str("\nSubagents are running concurrently in the background. Luna can now reply to the user or proceed with other tasks without waiting.\nWhen subagents complete, their results will be notified automatically into the conversation, or you can query them at any time with `delegate_task(action: \"list\")` or `delegate_task(action: \"poll\", task_id: \"...\")`.");
        if not_started > 0 {
            out.push_str(&self.not_started_warning(not_started));
        }

        Ok(ToolResult::success(call_id, out.trim()))
    }

    /// Register one background task and spawn the child that runs it.
    async fn dispatch_background_task(
        &self,
        task: SubagentTaskSpec,
        now: DateTime<Utc>,
        current_cfg: &Config,
        event_notifier: Option<&SubagentTaskEventNotifier>,
    ) -> (String, String) {
        let child_session_id = new_child_session_id();
        let parent_session = crate::session_context::current();
        let log_path_str = current_cfg
            .paths
            .jobs_dir
            .join(format!("{}.log", child_session_id))
            .to_string_lossy()
            .to_string();

        let record = SubagentTaskRecord {
            id: child_session_id.clone(),
            goal: task.goal.clone(),
            context: task.context.clone(),
            status: SubagentStatus::Running,
            started_at: now,
            log_path: Some(log_path_str.clone()),
            parent_session: parent_session.clone(),
        };

        self.tasks_state
            .write()
            .await
            .insert(child_session_id.clone(), record);

        notify_subagent_event(
            event_notifier,
            SubagentTaskEvent::Started {
                id: child_session_id.clone(),
                goal: task.goal.clone(),
                session: parent_session.clone(),
            },
        );

        let slot = self.subagent_provider_for(None);
        let memory = self.memory.clone();
        let notes = self.notes.clone();
        let store = self.store.clone();
        let config = current_cfg.clone();
        // Same gate as the blocking path: background children must be able to ask the human
        // rather than inherit the fail-closed background approver.
        let approver = self.attached_approver();
        let sub_cancel = CancellationToken::new();
        self.cancels
            .write()
            .await
            .insert(child_session_id.clone(), sub_cancel.clone());
        let tasks_state = self.tasks_state.clone();
        let cancels = self.cancels.clone();
        let notifier = self.notifier.clone();
        let steer_handle = session_steer_handle(&self.steer_handle);
        let cid = child_session_id.clone();
        let log_path_task = log_path_str;
        let goal_str = task.goal.clone();
        let ctx_opt = task.context.clone();
        let child_event_notifier = event_notifier.cloned();
        let finish_event_notifier = child_event_notifier.clone();

        tokio::spawn(async move {
            let panic_id = cid.clone();
            let panic_goal = goal_str.clone();
            let outcome = std::panic::AssertUnwindSafe(run_single_subagent(
                slot,
                memory,
                notes,
                store,
                config,
                cid.clone(),
                SubagentTaskSpec {
                    goal: goal_str,
                    context: ctx_opt.clone(),
                    prompt: None,
                },
                sub_cancel,
                child_event_notifier,
                approver,
                parent_session.clone(),
            ))
            .catch_unwind()
            .await;
            // A child that panicked still gets a finished record, so `wait`, `poll`, the live row
            // and the parent's notice all resolve instead of waiting on a `Running` ghost.
            let (id, goal, res) = match outcome {
                Ok(finished) => finished,
                Err(_) => (panic_id, panic_goal, Err(PANICKED_SUBAGENT.to_string())),
            };

            cancels.write().await.remove(&cid);

            let finished_at = Utc::now();
            let status = match res {
                Ok(reply) => SubagentStatus::Completed { reply, finished_at },
                Err(error) => SubagentStatus::Failed { error, finished_at },
            };

            let finished_record = SubagentTaskRecord {
                id: id.clone(),
                goal: goal.clone(),
                context: ctx_opt,
                status,
                started_at: now,
                log_path: Some(log_path_task),
                parent_session: parent_session.clone(),
            };

            record_subagent_finish(
                &tasks_state,
                &notifier,
                finish_event_notifier.as_ref(),
                &steer_handle,
                finished_record,
                FinishNotice::Summary,
            )
            .await;
        });

        (child_session_id, task.goal)
    }
}

#[async_trait]
impl Tool for DelegateTaskTool {
    fn name(&self) -> &str {
        "delegate_task"
    }

    fn description(&self) -> &str {
        "Spawn isolated child subagents to execute tasks in parallel without polluting the main conversation. Subagents run asynchronously in the background so you can continue replying and working immediately. A child is stopped only after it makes no model or tool progress for the inactivity timeout; every response or tool event resets that timer."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "description": "Action to perform: 'spawn' (default), 'list', 'poll', or 'wait'.",
                    "enum": ["spawn", "list", "poll", "wait"]
                },
                "tasks": {
                    "type": "array",
                    "description": "List of subagent tasks to execute concurrently (max 4). Required for 'spawn'.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "goal": {
                                "type": "string",
                                "description": "Specific task objective for the subagent to accomplish."
                            },
                            "context": {
                                "type": "string",
                                "description": "Optional background info, file paths, constraints, or instructions."
                            }
                        },
                        "required": ["goal"]
                    }
                },
                "background": {
                    "type": "boolean",
                    "description": "Whether to execute subagents in the background so Luna can continue working and reply immediately (default: true). Set to false to block and wait synchronously."
                },
                "task_id": {
                    "type": "string",
                    "description": "Optional subagent task ID to query, poll, or wait for."
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": format!(
                        "Optional timeout in seconds when using action: 'wait' (default: {}). The delegated task keeps running after this wait expires.",
                        SUBAGENT_WAIT_TIMEOUT_SECS
                    )
                }
            }
        })
    }

    fn is_mutating(&self) -> bool {
        true
    }

    fn is_mutating_call(&self, arguments: &serde_json::Value) -> bool {
        let action = arguments
            .get("action")
            .and_then(|a| a.as_str())
            .unwrap_or_else(|| {
                if arguments.get("tasks").is_some() {
                    "spawn"
                } else {
                    "list"
                }
            });
        matches!(action, "spawn")
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let action = arguments
            .get("action")
            .and_then(|a| a.as_str())
            .unwrap_or_else(|| {
                if arguments.get("tasks").is_some() {
                    "spawn"
                } else {
                    "list"
                }
            });

        match action {
            "list" => Ok(self.list_action(call_id).await),
            "poll" => Ok(self.poll_action(call_id, arguments).await),
            "wait" => self.wait_action(call_id, arguments, cancel_token).await,
            "spawn" => self.spawn_action(call_id, arguments, cancel_token).await,
            other => Ok(ToolResult::error(
                call_id,
                format!("unknown action '{}': use spawn, list, poll, or wait", other),
            )),
        }
    }
}

/// Rules the implementer works under. The plan is finished work; the child carries it out and
/// reports, rather than reviewing or rewriting it.
const IMPLEMENTER_CONTRACT: &str = "\
You are the implementer subagent and the only agent allowed to edit files.\n\
Execute the plan exactly as written: it was produced after reading the repository, so do not \
re-plan it, widen it, or substitute your own design.\n\
Make the smallest change that fully works, in the repository's existing style and comment style.\n\
Add no new dependencies.\n\
Keep every caller, test and fixture the change touches consistent with it.\n\
DO NOT run `cargo build`, `cargo test` or `cargo clippy`: the orchestrator runs CI. \
`cargo fmt` is allowed.\n\
Reply with a plain report: files touched, what each change does, what was skipped and why, and \
what you deliberately did not check.\n";

/// Compose the implementer's rules with the finished plan it must apply.
fn implementer_prompt(plan: &str) -> String {
    format!("{IMPLEMENTER_CONTRACT}\nPLAN:\n{}", plan.trim())
}

/// The orchestrator's write tool: one blocking implementation pass by the implementer subagent.
pub struct ImplementTool {
    delegate: Arc<DelegateTaskTool>,
}

impl ImplementTool {
    pub fn new(delegate: Arc<DelegateTaskTool>) -> Self {
        Self { delegate }
    }
}

#[async_trait]
impl Tool for ImplementTool {
    fn name(&self) -> &str {
        "implement"
    }

    fn description(&self) -> &str {
        "Hand a finished plan to the implementer subagent -- the only agent that edits files -- \
         and block until its implementation pass finishes. One call is one blocking pass; the \
         tool returns the implementer's report of what it changed."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "plan": {
                    "type": "string",
                    "description": "The finished plan to apply, with the files and symbols to \
                                    change and the constraints that bind the change."
                }
            },
            "required": ["plan"]
        })
    }

    fn is_mutating(&self) -> bool {
        true
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let plan = arguments
            .get("plan")
            .and_then(|p| p.as_str())
            .unwrap_or_default();
        if plan.trim().is_empty() {
            return Ok(ToolResult::error(
                call_id,
                "missing or empty 'plan': write the files and symbols to change, what each \
                 change must do, and the constraints that bind it",
            ));
        }
        match self.delegate.implement_once(plan, cancel_token).await {
            Ok(report) => Ok(ToolResult::success(call_id, report)),
            Err(error) => Ok(ToolResult::error(call_id, error)),
        }
    }
}

#[cfg(test)]
mod tests;
