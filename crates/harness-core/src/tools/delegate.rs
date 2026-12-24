use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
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
use crate::types::{ReasoningEffort, ToolResult, NO_TEXT_RESPONSE};
use crate::usage::{UsageLedger, SOURCE_DELEGATE};

mod delegate_helpers;
mod dyn_engines;
pub use delegate_helpers::ImplementTool;
use delegate_helpers::{
    build_child_agent, log_subagent_outcome, log_subagent_start, record_subagent_usage,
    subagent_observer, subagent_prompt,
};
use dyn_engines::{DynMemory, DynNotes, DynProvider};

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

/// How many *killed* finished children the task table keeps.
///
/// Non-killed children — `Running`, `Paused`, `Completed` and `Failed` alike — are retained
/// for the whole lifetime of the registry: they stay addressable (`list`, `poll`, `kill`,
/// `talk`, …) until the process ends, because a finished child may be woken again at any
/// time. Only killed finished records (completed/failed with `controls.killed` set) are
/// pruned, oldest first, past this many — and pruning one also removes its controls, wake
/// context and cancel token, so no map leaks it. The child's log file keeps the full
/// transcript either way.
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

#[derive(Clone)]
struct SubagentLogger {
    path: std::path::PathBuf,
    /// Opened once and buffered: this logger is appended to per streamed delta, so the
    /// previous open/write/close per call was a syscall trio per token. `append_line`
    /// flushes (status events are the ones a tail reader cares about promptly); `append`
    /// (the per-delta path) relies on the buffer flushing by capacity and at drop.
    writer: Arc<std::sync::Mutex<Option<std::io::BufWriter<std::fs::File>>>>,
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
        Self {
            path,
            writer: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    fn with_writer<R>(
        &self,
        f: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> R,
    ) -> Option<R> {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                Ok(file) => *guard = Some(std::io::BufWriter::new(file)),
                Err(error) => {
                    warn!(
                        "could not open subagent log {}: {error}",
                        self.path.display()
                    );
                    return None;
                }
            }
        }
        guard.as_mut().map(f)
    }

    fn append_line(&self, line: &str) {
        use std::io::Write;
        if let Some(Err(error)) =
            self.with_writer(|file| writeln!(file, "{line}").and_then(|()| file.flush()))
        {
            warn!(
                "could not write subagent log {}: {error}",
                self.path.display()
            );
        }
    }

    fn append(&self, text: &str) {
        use std::io::Write;
        if let Some(Err(error)) = self.with_writer(|file| write!(file, "{text}")) {
            warn!(
                "could not write subagent log {}: {error}",
                self.path.display()
            );
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Paused {
        since: DateTime<Utc>,
    },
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SubagentProgressSnapshot {
    pub activity_label: Option<String>,
    pub active_tool: Option<String>,
    pub tools_started: u64,
    pub tools_finished: u64,
    pub last_activity_at: Option<DateTime<Utc>>,
    pub pending_messages: usize,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum SubagentControlOutcome {
    Queued,
    SteeredNow,
    Interrupted,
    Paused,
    Resumed,
    Killed,
    /// A finished child was woken with a new message and is running again.
    ResumedWithMessage,
}

#[derive(Clone)]
pub struct SubagentControls {
    pub steer_queue: Arc<Mutex<VecDeque<String>>>,
    /// `queue_message` while running lands here, never in `steer_queue`: the
    /// turn loop must not see it until this turn has finished, at which point
    /// the runner drains it into a fresh wake turn on the same child session.
    pub held_queue: Arc<Mutex<VecDeque<String>>>,
    pub interrupt: Arc<crate::agent::InterruptHandle>,
    pub pause_gate: Arc<tokio::sync::Notify>,
    pub paused: Arc<std::sync::atomic::AtomicBool>,
    pub snapshot: Arc<Mutex<SubagentProgressSnapshot>>,
    /// Set only when `kill` ends the task. A finished child keeps its controls so a later
    /// talk can wake it, but a killed one must never be woken: `kill` is terminal.
    pub killed: Arc<std::sync::atomic::AtomicBool>,
}

impl SubagentControls {
    fn new() -> Self {
        Self {
            steer_queue: Arc::new(Mutex::new(VecDeque::new())),
            held_queue: Arc::new(Mutex::new(VecDeque::new())),
            interrupt: Arc::new(crate::agent::InterruptHandle::new()),
            pause_gate: Arc::new(tokio::sync::Notify::new()),
            paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            snapshot: Arc::new(Mutex::new(SubagentProgressSnapshot::default())),
            killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn note(&self, activity: &SubagentActivity) {
        let (label, tool) = match activity {
            SubagentActivity::ModelStreaming => ("model streaming".to_string(), None),
            SubagentActivity::ToolStarted { name, command } => {
                (command.clone(), Some(name.clone()))
            }
            SubagentActivity::ToolOutput { name, chunk } => {
                let newest = chunk
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .map(str::trim)
                    .unwrap_or("");
                (
                    if newest.is_empty() {
                        name.clone()
                    } else {
                        format!("{name} · {newest}")
                    },
                    Some(name.clone()),
                )
            }
            SubagentActivity::ToolFinished { name, is_error, .. } => (
                format!("{name} {}", if *is_error { "failed" } else { "done" }),
                Some(name.clone()),
            ),
        };
        let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        snap.activity_label = Some(label);
        snap.active_tool = tool;
        snap.last_activity_at = Some(Utc::now());
        match activity {
            SubagentActivity::ToolStarted { .. } => {
                snap.tools_started = snap.tools_started.saturating_add(1)
            }
            SubagentActivity::ToolFinished { .. } => {
                snap.tools_finished = snap.tools_finished.saturating_add(1)
            }
            _ => {}
        }
        snap.pending_messages = self.pending_count();
        snap.paused = self.paused.load(Ordering::SeqCst);
    }

    async fn wait_if_paused(&self) {
        while self.paused.load(Ordering::SeqCst) {
            self.pause_gate.notified().await;
        }
        self.note_pending();
    }

    fn note_pending(&self) {
        let pending = self.pending_count();
        let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        snap.pending_messages = pending;
        snap.paused = self.paused.load(Ordering::SeqCst);
    }

    /// Steer (next model call) + held queue (after finish) both count as
    /// pending for display; the interrupt channel is drained in-turn and is
    /// not double-counted.
    fn pending_count(&self) -> usize {
        let steer = self.steer_queue.lock().map(|q| q.len()).unwrap_or(0);
        let held = self.held_queue.lock().map(|q| q.len()).unwrap_or(0);
        steer + held
    }

    /// Take every held `queue` message, if any. Called only after the turn
    /// that was running when they arrived has fully finished.
    fn drain_held(&self) -> Vec<String> {
        self.held_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }
}

pub type SubagentCompletionNotifier = Arc<dyn Fn(&SubagentTaskRecord) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    controls: Option<Arc<SubagentControls>>,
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
            controls: None,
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
                // Stable CAS loop (env branch): `AtomicUsize::try_update`
                // (`atomic_try_update`) is unstable on the sandbox rustc
                // 1.87, where this branch must build. Semantics preserved:
                // decrement by one, saturating at zero.
                let mut n = self.active_tools.load(Ordering::SeqCst);
                while n > 0 {
                    match self.active_tools.compare_exchange_weak(
                        n,
                        n - 1,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(_) => break,
                        Err(actual) => n = actual,
                    }
                }
            }
            _ => {}
        }
        if let Some(controls) = &self.controls {
            controls.note(&activity);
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
    /// A delegated subagent: the notice carries the child's reply inline (already clipped to
    /// [`SUBAGENT_REPLY_CHARS`] when the record was stored), so the parent agent actually
    /// receives the output instead of a pointer it may never follow. `poll` and the job log
    /// remain the way to the unclipped text.
    Summary,
    /// A worker: the user reads this notice themselves, so it carries the report body.
    Full,
}

/// Notice dropped into the parent conversation when a subagent finishes.
///
/// The reply travels with the notice: a summary-only notice ("completed, poll if you need
/// it") left parents that never polled with nothing at all, and the spawn result promises
/// that results are notified automatically. The body is bounded — a stored reply is already
/// clipped, with the full text in the child's job log.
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
        SubagentStatus::Completed { reply, .. } => format!(
            "[SUBAGENT NOTIFICATION]\nSubagent [{}] (Goal: {}) completed.\nOutput:\n{}\n[/SUBAGENT NOTIFICATION]",
            id,
            truncate_chars(goal, SUBAGENT_NOTICE_GOAL_CHARS),
            reply.trim()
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

/// Publish a finished child: store the record, emit the lifecycle event, and report the finish.
///
/// Delivery ownership splits on whether a completion notifier is registered. A host that
/// registers one (the CLI chat, the web server) owns delivery itself — it stores the result in
/// the parent's transcript and either steers a running turn or wakes an idle one — so this
/// function must NOT also push a steer notice: the notice would be delivered a second time,
/// and when the parent was idle it would sit in the steer queue until the user's next turn,
/// arriving late and misframed as an out-of-band user message. With no notifier registered
/// (headless hosts that only run turns sequentially), the steer notice is the fallback and
/// the next turn that drains the queue still receives the result.
///
/// Shared by delegated children and workers so both show up in the existing subagent UI and both
/// report their result back the same way.
#[allow(clippy::too_many_arguments)]
async fn record_subagent_finish(
    tasks_state: &Arc<RwLock<HashMap<String, SubagentTaskRecord>>>,
    controls_state: &Arc<RwLock<HashMap<String, Arc<SubagentControls>>>>,
    wake_contexts: &Arc<RwLock<HashMap<String, SubagentWakeContext>>>,
    cancels: &Arc<RwLock<HashMap<String, CancellationToken>>>,
    notifier: &Arc<RwLock<Option<SubagentCompletionNotifier>>>,
    event_notifier: Option<&SubagentTaskEventNotifier>,
    steer_handle: &SteerQueueHandle,
    record: SubagentTaskRecord,
    notice: FinishNotice,
) {
    let status = record.status.clone();
    let id = record.id.clone();
    let goal = record.goal.clone();

    // Retention: non-killed records stay addressable for the registry's lifetime; only an
    // excess of killed finished records is pruned, and pruning drops its ancillary
    // controls / wake context / cancel token too so no map leaks the id.
    let killed_ids: HashSet<String> = {
        let controls = controls_state.read().await;
        controls
            .iter()
            .filter(|(_, c)| c.killed.load(Ordering::SeqCst))
            .map(|(id, _)| id.clone())
            .collect()
    };
    let pruned = {
        let mut tasks = tasks_state.write().await;
        tasks.insert(id.clone(), record.clone());
        prune_finished_tasks(&mut tasks, Some(&killed_ids))
    };
    remove_pruned_from_ancillary_maps(&pruned, controls_state, wake_contexts, cancels).await;

    notify_subagent_event(
        event_notifier,
        SubagentTaskEvent::Finished {
            record: record.clone(),
        },
    );

    let host_notifier = notifier.read().await.clone();
    if let Some(ref cb) = host_notifier {
        cb(&record);
    }

    // No host notifier: fall back to the steer queue (see the doc comment above).
    if host_notifier.is_none() {
        if let Some(ref steer) = *steer_handle.read().await {
            if let Ok(mut steer_q) = steer.lock() {
                steer_q.push_back(subagent_steer_notice(&id, &goal, &status, notice));
            }
        }
    }
}

/// Keep the killed-finished history bounded; see [`SUBAGENT_FINISHED_HISTORY`].
///
/// Retention rule: `Running`, `Paused`, `Completed` and `Failed` non-killed records are
/// never pruned — they stay addressable for the registry's lifetime. Only *killed*
/// finished records (a finished `Completed`/`Failed` whose controls have `killed` set)
/// are pruned, oldest first, once more than [`SUBAGENT_FINISHED_HISTORY`] of them
/// accumulate. Returns the pruned ids so the caller can also drop their controls, wake
/// contexts and cancel tokens from the ancillary maps instead of leaking them.
///
/// `killed_ids` is the set of ids whose controls are flagged killed. When `None`
/// (call sites that hold only the task table, e.g. [`record_subagent_finish`] and the
/// blocking join loop), no record is prunable — pruning additionally needs the registry
/// sites, which pass the killed set derived from the controls map.
fn prune_finished_tasks(
    tasks: &mut HashMap<String, SubagentTaskRecord>,
    killed_ids: Option<&HashSet<String>>,
) -> Vec<String> {
    let Some(killed_ids) = killed_ids else {
        return Vec::new();
    };
    let finished_killed: Vec<(DateTime<Utc>, String)> = tasks
        .values()
        .filter(|record| {
            matches!(
                record.status,
                SubagentStatus::Completed { .. } | SubagentStatus::Failed { .. }
            ) && killed_ids.contains(&record.id)
        })
        .map(|record| (record.started_at, record.id.clone()))
        .collect();
    let excess = finished_killed
        .len()
        .saturating_sub(SUBAGENT_FINISHED_HISTORY);
    if excess == 0 {
        return Vec::new();
    }
    let mut ordered = finished_killed;
    ordered.sort();
    let pruned: Vec<String> = ordered.into_iter().take(excess).map(|(_, id)| id).collect();
    for id in &pruned {
        tasks.remove(id);
    }
    pruned
}

/// Drop pruned ids from the ancillary maps, one map at a time so no two registry locks
/// are ever held together. A pruned killed record must leave no controls, wake context
/// or cancel token behind.
async fn remove_pruned_from_ancillary_maps(
    pruned: &[String],
    controls: &Arc<RwLock<HashMap<String, Arc<SubagentControls>>>>,
    wake_contexts: &Arc<RwLock<HashMap<String, SubagentWakeContext>>>,
    cancels: &Arc<RwLock<HashMap<String, CancellationToken>>>,
) {
    if pruned.is_empty() {
        return;
    }
    {
        let mut map = controls.write().await;
        for id in pruned {
            map.remove(id);
        }
    }
    {
        let mut map = wake_contexts.write().await;
        for id in pruned {
            map.remove(id);
        }
    }
    {
        let mut map = cancels.write().await;
        for id in pruned {
            map.remove(id);
        }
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
                if tracker.controls.as_ref().is_some_and(|c| c.paused.load(Ordering::SeqCst)) {
                    tracker.touch();
                    continue;
                }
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

/// Everything needed to wake a finished child on its same session: the last slot(s) it
/// ran on and the config snapshot it ran under. Children are persistent, so finishing
/// only removes the cancel token; the launch context stays here for a later talk.
#[derive(Clone)]
pub struct SubagentWakeContext {
    /// Ordered slots from the original spawn. A wake runs only the first (last-used
    /// initial) slot — finished talks never rotate through fallbacks.
    pub slots: Vec<SubagentPoolEntry>,
    pub config: Config,
    pub parent_session: Option<String>,
    pub context: Option<String>,
    /// The approver captured at spawn, if the host attached one. A wake reuses it so a
    /// resumed child asks the same human gate instead of a fresh fail-closed one.
    pub approver: Option<Arc<dyn Approver>>,
}

/// Shared task and cancel tables so a session reopened after idle eviction
/// retains visibility into its delegated subagents (`list`, `poll`, `wait`, `kill`).
#[derive(Clone, Default)]
pub struct SharedSubagentRegistry {
    pub tasks_state: Arc<RwLock<HashMap<String, SubagentTaskRecord>>>,
    pub cancels: Arc<RwLock<HashMap<String, CancellationToken>>>,
    pub controls: Arc<RwLock<HashMap<String, Arc<SubagentControls>>>>,
    pub wake_contexts: Arc<RwLock<HashMap<String, SubagentWakeContext>>>,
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
    controls: Arc<RwLock<HashMap<String, Arc<SubagentControls>>>>,
    /// Launch context for waking a finished child (see [`SharedSubagentRegistry`]).
    wake_contexts: Arc<RwLock<HashMap<String, SubagentWakeContext>>>,
    /// The interactive chat's approval gate, shared by workers and regular delegated children.
    /// A child now asks the same human as the main turn and inherits live auto/plan-mode state,
    /// so it cannot be used to bypass the gate. Only when no gate is attached (headless, `-p`,
    /// eval) does [`subagent_approver`] fall back to the fail-closed `NonInteractive` gate.
    session_approver: Arc<RwLock<Option<Arc<dyn Approver>>>>,
    /// Optional pool of subagent `(provider, reasoning_effort)` pairs configured by an active
    /// orchestrator preset. When non-empty, delegated children draw from this pool.
    subagent_pool: std::sync::RwLock<Vec<SubagentPoolEntry>>,
    subagent_cursor: std::sync::atomic::AtomicUsize,
    /// The ordered `/subagent` fallback list, resolved to clients by the host. When non-empty a
    /// regular child starts on slot 1 and rotates to the next slot on a provider error, continuing
    /// the same child session. An orchestrator pool (`subagent_pool`) and workers still win: they
    /// name their model explicitly, so rotating them onto a `/subagent` selection would be a lie.
    subagent_fallbacks: std::sync::RwLock<Vec<SubagentPoolEntry>>,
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
            controls: Arc::new(RwLock::new(HashMap::new())),
            wake_contexts: Arc::new(RwLock::new(HashMap::new())),
            session_approver: Arc::new(RwLock::new(None)),
            subagent_pool: std::sync::RwLock::new(Vec::new()),
            subagent_cursor: std::sync::atomic::AtomicUsize::new(0),
            subagent_fallbacks: std::sync::RwLock::new(Vec::new()),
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

    /// Replace the ordered `/subagent` fallback list (`/subagent` command). Passing an empty
    /// `Vec` disables rotation: children run on the session provider, as before.
    ///
    /// The list is *not* touched by `set_subagent_pool` or session switches: it is global config,
    /// so an orchestrator activation or a `/model` switch must not silently drop it. The
    /// orchestrator executor hand-off never spawns a child, so it cannot collide with the list.
    pub fn set_subagent_fallbacks(&self, fallbacks: Vec<SubagentPoolEntry>) {
        *self
            .subagent_fallbacks
            .write()
            .unwrap_or_else(|e| e.into_inner()) = fallbacks;
    }

    /// The `/subagent` fallback list in rotation order, cloned out so a spawn never holds the lock
    /// across an `await`.
    fn subagent_fallbacks(&self) -> Vec<SubagentPoolEntry> {
        self.subagent_fallbacks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether an orchestrator pool is active. A pool names its child's model explicitly, so the
    /// `/subagent` list must not rotate those children onto a different model behind the preset's
    /// back; workers likewise keep their profile's provider.
    fn subagent_pool_has_entries(&self) -> bool {
        !self
            .subagent_pool
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// The ordered slots a regular `delegate_task` child runs across: the `/subagent` list when
    /// configured, otherwise the single session/pool provider it has always used.
    fn spawn_slots_for(&self, idx: Option<usize>) -> Vec<SubagentPoolEntry> {
        let fallbacks = self.subagent_fallbacks();
        if !fallbacks.is_empty() && !self.subagent_pool_has_entries() {
            return fallbacks;
        }
        vec![self.subagent_provider_for(idx)]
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

    /// Detach the direct steering queue when the host manages completion delivery itself.
    pub fn clear_steer_handle(&self) {
        if let Ok(mut lock) = self.steer_handle.try_write() {
            *lock = None;
        }
    }

    /// Returns `true` if any delegated subagent task in this session is still running.
    pub fn has_running_tasks(&self) -> bool {
        self.tasks_state
            .try_read()
            .map(|tasks| {
                tasks
                    .values()
                    .any(|record| matches!(record.status, SubagentStatus::Running))
            })
            .unwrap_or(true)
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
        let controls = Arc::new(SubagentControls::new());
        self.controls
            .write()
            .await
            .insert(child_id.clone(), controls.clone());
        self.cancels
            .write()
            .await
            .insert(child_id.clone(), cancel.clone());

        let memory = self.memory.clone();
        let notes = self.notes.clone();
        let tasks_state = self.tasks_state.clone();
        let controls_state = self.controls.clone();
        let wake_contexts_state = self.wake_contexts.clone();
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
        // Persistent wake context: a later talk reuses this exact slot, config and session.
        self.wake_contexts.write().await.insert(
            child_id.clone(),
            SubagentWakeContext {
                slots: vec![slot.clone()],
                config: config.clone(),
                parent_session: parent_session.clone(),
                context: Some(format!("worker profile: {label}")),
                approver: approver.clone(),
            },
        );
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
                Some(controls),
            )
            .await;

            // Persistent: only the cancel token goes. Controls stay so a later talk can
            // queue into the same channel and wake this child on its same session.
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
                &controls_state,
                &wake_contexts_state,
                &cancels,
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

    pub fn with_shared_registry(mut self, shared: &SharedSubagentRegistry) -> Self {
        self.tasks_state = shared.tasks_state.clone();
        self.cancels = shared.cancels.clone();
        self.controls = shared.controls.clone();
        self.wake_contexts = shared.wake_contexts.clone();
        self
    }

    pub async fn list_tasks(&self) -> Vec<SubagentTaskRecord> {
        self.tasks_state.read().await.values().cloned().collect()
    }

    /// Remove a pruned id from every ancillary map, so retention pruning itself
    /// cannot leave a killed id's controls/wake context/cancel token behind.
    async fn cleanup_pruned_ids(&self, pruned: &[String]) {
        remove_pruned_from_ancillary_maps(
            pruned,
            &self.controls,
            &self.wake_contexts,
            &self.cancels,
        )
        .await;
    }

    /// Prune killed finished records beyond the cap and clean their ancillary entries.
    /// Non-killed records are retained for the registry lifetime (see
    /// [`SUBAGENT_FINISHED_HISTORY`]), so this is a no-op in the common case.
    async fn prune_finished_with_cleanup(&self) {
        let killed_ids: HashSet<String> = {
            let controls = self.controls.read().await;
            controls
                .iter()
                .filter(|(_, c)| c.killed.load(Ordering::SeqCst))
                .map(|(id, _)| id.clone())
                .collect()
        };
        if killed_ids.is_empty() {
            return;
        }
        let pruned = {
            let mut tasks = self.tasks_state.write().await;
            prune_finished_tasks(&mut tasks, Some(&killed_ids))
        };
        self.cleanup_pruned_ids(&pruned).await;
    }

    pub async fn kill(&self, id: &str) -> bool {
        // Running/Paused: mark Failed("killed by user") first, so the live row and the
        // in-flight turn resolve as a kill. Finished: preserve the Completed/Failed
        // record untouched so list/poll keep showing the result.
        {
            let mut tasks = self.tasks_state.write().await;
            let Some(record) = tasks.get_mut(id) else {
                return false;
            };
            if matches!(
                record.status,
                SubagentStatus::Running | SubagentStatus::Paused { .. }
            ) {
                record.status = SubagentStatus::Failed {
                    error: "killed by user".to_string(),
                    finished_at: Utc::now(),
                };
            } else if !matches!(
                record.status,
                SubagentStatus::Completed { .. } | SubagentStatus::Failed { .. }
            ) {
                return false;
            }
        }

        // A second kill of an already-killed finished record is a no-op.
        if self
            .controls
            .read()
            .await
            .get(id)
            .is_some_and(|c| c.killed.load(Ordering::SeqCst))
        {
            return false;
        }

        // Terminal for every kill: flag the controls, cancel any in-flight turn, and
        // drop the wake context so no later talk/queue/steer/interrupt/resume can revive
        // this child. The finished record itself is preserved for list/poll.
        if let Some(cancel) = self.cancels.read().await.get(id).cloned() {
            cancel.cancel();
        }
        self.cancels.write().await.remove(id);
        self.wake_contexts.write().await.remove(id);
        if let Some(c) = self.controls.read().await.get(id).cloned() {
            c.killed.store(true, Ordering::SeqCst);
            c.paused.store(false, Ordering::SeqCst);
            c.pause_gate.notify_waiters();
        }
        true
    }

    pub async fn progress_snapshot(&self, id: &str) -> Option<SubagentProgressSnapshot> {
        let c = self.controls.read().await.get(id)?.clone();
        c.note_pending();
        let snap = c.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Some(snap)
    }

    fn is_active_status(status: &SubagentStatus) -> bool {
        matches!(
            status,
            SubagentStatus::Running | SubagentStatus::Paused { .. }
        )
    }

    /// Whether this task is finished but wakeable: `Completed`/`Failed`, not killed.
    /// `kill` is terminal, so a killed child can never be woken even though its record
    /// is also `Failed`.
    fn is_finished_wakeable(status: &SubagentStatus, controls: &SubagentControls) -> bool {
        if controls.killed.load(Ordering::SeqCst) {
            return false;
        }
        matches!(
            status,
            SubagentStatus::Completed { .. } | SubagentStatus::Failed { .. }
        )
    }

    /// Wake a finished child with a new message; `None` if not wakeable right now.
    ///
    /// Guarded by a compare-and-set on the record: only one caller flips
    /// `Completed`/`Failed` → `Running`, so racing talks cannot double-spawn.
    /// The child runs on its retained slot/config/session — the talk is a new turn
    /// on the same child session, so the transcript carries over.
    async fn wake_finished_with_message(
        &self,
        id: &str,
        text: &str,
        goal: &str,
    ) -> Option<SubagentControlOutcome> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let controls = self.controls.read().await.get(id)?.clone();
        if controls.killed.load(Ordering::SeqCst) {
            return None;
        }
        // Claim the transition, remembering the finished status we replaced. Holding
        // the write lock through the check and flip makes the wake atomic against a
        // second talk; if spawn_wake cannot run we restore this status below instead
        // of leaving a stuck Running ghost.
        let prior_status = {
            let mut tasks = self.tasks_state.write().await;
            let record = tasks.get_mut(id)?;
            if !Self::is_finished_wakeable(&record.status, &controls) {
                return None;
            }
            let prior = record.status.clone();
            record.status = SubagentStatus::Running;
            prior
        };
        // The woken turn takes the message as its prompt (same child session, so the
        // transcript carries over). Do not also queue it: the turn loop drains the
        // steer queue mid-turn and would deliver it a second time. Queuing is only
        // for a child that is already running.
        if self.spawn_wake(id, text, goal, controls).await.is_none() {
            // Roll back the claim: only restore if the record is still the Running we
            // flipped (a concurrent kill may have moved it on).
            let mut tasks = self.tasks_state.write().await;
            if let Some(record) = tasks.get_mut(id) {
                if matches!(record.status, SubagentStatus::Running) {
                    record.status = prior_status;
                }
            }
            return None;
        }
        Some(SubagentControlOutcome::ResumedWithMessage)
    }

    /// Spawn the woken turn reusing the retained launch context. No fallbacks:
    /// a finished talk runs on the single first slot only.
    async fn spawn_wake(
        &self,
        id: &str,
        text: &str,
        goal: &str,
        controls: Arc<SubagentControls>,
    ) -> Option<()> {
        let wake = self.wake_contexts.read().await.get(id)?.clone();
        let slot = wake.slots.first()?.clone();
        let config = wake.config.clone();
        let parent_session = wake.parent_session.clone();
        let context = wake.context.clone();
        let approver = wake.approver.clone();
        let memory = self.memory.clone();
        let notes = self.notes.clone();
        let store = self.store.clone();
        let tasks_state = self.tasks_state.clone();
        let controls_state = self.controls.clone();
        let wake_contexts_state = self.wake_contexts.clone();
        let cancels = self.cancels.clone();
        let notifier = self.notifier.clone();
        let steer_handle = session_steer_handle(&self.steer_handle);
        let event_notifier_slot = self.event_notifier.clone();
        let log_path_str = config
            .paths
            .jobs_dir
            .join(format!("{id}.log"))
            .to_string_lossy()
            .to_string();
        let started_at = {
            let state = self.tasks_state.read().await;
            state.get(id).map(|r| r.started_at).unwrap_or_else(Utc::now)
        };
        let cancel = CancellationToken::new();
        self.cancels
            .write()
            .await
            .insert(id.to_string(), cancel.clone());
        let cid = id.to_string();
        let goal_str = goal.to_string();
        let message = text.trim().to_string();
        let event_notifier = current_event_notifier(&event_notifier_slot);
        // Release a pause gate left over from before the finish so the woken turn
        // does not stall at `wait_if_paused`.
        controls.paused.store(false, Ordering::SeqCst);
        controls.pause_gate.notify_waiters();
        // `context` is moved into the run below; keep a clone for the finished record.
        let finished_context = context.clone();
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
                    context,
                    prompt: Some(message),
                },
                cancel,
                event_notifier,
                approver,
                parent_session.clone(),
                Some(controls),
            ))
            .catch_unwind()
            .await;
            let (finished_id, finished_goal, res) = match outcome {
                Ok(finished) => finished,
                Err(_) => (panic_id, panic_goal, Err(PANICKED_SUBAGENT.to_string())),
            };
            // Persistent again: only the cancel token goes; controls stay for the
            // next talk. If this wake was killed, `kill` already set `killed`.
            cancels.write().await.remove(&finished_id);
            let finished_at = Utc::now();
            let status = match res {
                Ok(reply) => SubagentStatus::Completed { reply, finished_at },
                Err(error) => SubagentStatus::Failed { error, finished_at },
            };
            let finished_record = SubagentTaskRecord {
                id: finished_id,
                goal: finished_goal,
                context: finished_context,
                status,
                started_at,
                log_path: Some(log_path_str.clone()),
                parent_session: parent_session.clone(),
            };
            let latest_event_notifier = current_event_notifier(&event_notifier_slot);
            record_subagent_finish(
                &tasks_state,
                &controls_state,
                &wake_contexts_state,
                &cancels,
                &notifier,
                latest_event_notifier.as_ref(),
                &steer_handle,
                finished_record,
                FinishNotice::Summary,
            )
            .await;
        });
        Some(())
    }

    /// `talk` — the explicit wake action for a finished child. On a running/paused
    /// child it behaves like `steer` (guidance lands now); on a finished
    /// `Completed`/`Failed` child it wakes it with the message. A killed child
    /// never wakes.
    pub async fn talk(&self, id: &str, text: &str) -> Option<SubagentControlOutcome> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (status, goal) = {
            let state = self.tasks_state.read().await;
            let rec = state.get(id)?;
            (rec.status.clone(), rec.goal.clone())
        };
        if Self::is_active_status(&status) {
            return self.steer(id, trimmed).await;
        }
        self.wake_finished_with_message(id, trimmed, &goal).await
    }

    /// `resume_full` — resume a paused child, or wake a finished one with no new
    /// message by re-running its goal on the same session. A killed child never wakes.
    pub async fn resume_full(
        &self,
        id: &str,
        text: Option<&str>,
    ) -> Option<SubagentControlOutcome> {
        let (status, goal) = {
            let state = self.tasks_state.read().await;
            let rec = state.get(id)?;
            (rec.status.clone(), rec.goal.clone())
        };
        if matches!(status, SubagentStatus::Paused { .. }) {
            return self.resume(id).await;
        }
        if Self::is_active_status(&status) {
            return Some(SubagentControlOutcome::Resumed);
        }
        let message = text.map(str::trim).filter(|t| !t.is_empty());
        match message {
            Some(msg) => self.wake_finished_with_message(id, msg, &goal).await,
            None => self.wake_finished_with_message(id, &goal, &goal).await,
        }
    }

    /// `queue` — hold until the running turn *finishes*, then wake the
    /// finished child with the message as a fresh turn. Never enters the
    /// steer/interrupt channels, so the running turn cannot see it early.
    /// On an already-finished child this is a talk (wake now); killed refuses.
    pub async fn queue_message(&self, id: &str, text: &str) -> Option<SubagentControlOutcome> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (status, goal) = {
            let state = self.tasks_state.read().await;
            let rec = state.get(id)?;
            (rec.status.clone(), rec.goal.clone())
        };
        if Self::is_active_status(&status) {
            let c = self.controls.read().await.get(id)?.clone();
            if c.killed.load(Ordering::SeqCst) {
                return None;
            }
            c.held_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(trimmed.to_string());
            c.note_pending();
            return Some(SubagentControlOutcome::Queued);
        }
        self.wake_finished_with_message(id, trimmed, &goal).await
    }

    /// `steer` — lands at the child's *next model call / response*: pushed
    /// only into `steer_queue`, which the turn loop drains after the current
    /// tool batch. A running tool is never cut and a streaming call is never
    /// stopped early by steer alone.
    pub async fn steer(&self, id: &str, text: &str) -> Option<SubagentControlOutcome> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (status, goal) = {
            let state = self.tasks_state.read().await;
            let rec = state.get(id)?;
            (rec.status.clone(), rec.goal.clone())
        };
        if !Self::is_active_status(&status) {
            return self.wake_finished_with_message(id, trimmed, &goal).await;
        }
        let c = self.controls.read().await.get(id)?.clone();
        if c.killed.load(Ordering::SeqCst) {
            return None;
        }
        c.steer_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(trimmed.to_string());
        c.note_pending();
        Some(SubagentControlOutcome::SteeredNow)
    }

    /// `interrupt` — literally stops the in-flight model call (or takes the
    /// message at the next round when a tool is running) via the soft
    /// interrupt handle, so the child acts on it in this same turn.
    /// Distinct from steer: no steer_queue entry, no hard cancel of tools.
    pub async fn interrupt(&self, id: &str, text: &str) -> Option<SubagentControlOutcome> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (status, goal) = {
            let state = self.tasks_state.read().await;
            let rec = state.get(id)?;
            (rec.status.clone(), rec.goal.clone())
        };
        if !Self::is_active_status(&status) {
            return self.wake_finished_with_message(id, trimmed, &goal).await;
        }
        let c = self.controls.read().await.get(id)?.clone();
        if c.killed.load(Ordering::SeqCst) {
            return None;
        }
        let outcome = c.interrupt.interrupt(trimmed);
        if matches!(outcome, crate::agent::InterruptOutcome::Idle) {
            // No turn is actually streaming (status raced): hold for the
            // finish-wake like a queue instead of dropping it.
            c.held_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(trimmed.to_string());
            c.note_pending();
            return Some(SubagentControlOutcome::Queued);
        }
        c.note_pending();
        Some(SubagentControlOutcome::Interrupted)
    }

    pub async fn pause(&self, id: &str) -> Option<SubagentControlOutcome> {
        let mut tasks = self.tasks_state.write().await;
        let record = tasks.get_mut(id)?;
        if !matches!(record.status, SubagentStatus::Running) {
            return None;
        }
        record.status = SubagentStatus::Paused { since: Utc::now() };
        drop(tasks);
        if let Some(c) = self.controls.read().await.get(id) {
            c.paused.store(true, Ordering::SeqCst);
            c.note_pending();
        }
        Some(SubagentControlOutcome::Paused)
    }

    pub async fn resume(&self, id: &str) -> Option<SubagentControlOutcome> {
        let (status, goal) = {
            let state = self.tasks_state.read().await;
            let rec = state.get(id)?;
            (rec.status.clone(), rec.goal.clone())
        };
        if matches!(status, SubagentStatus::Paused { .. }) {
            let mut tasks = self.tasks_state.write().await;
            let record = tasks.get_mut(id)?;
            if !matches!(record.status, SubagentStatus::Paused { .. }) {
                return None;
            }
            record.status = SubagentStatus::Running;
            drop(tasks);
            if let Some(c) = self.controls.read().await.get(id) {
                c.paused.store(false, Ordering::SeqCst);
                c.note_pending();
                c.pause_gate.notify_waiters();
            }
            return Some(SubagentControlOutcome::Resumed);
        }
        if matches!(status, SubagentStatus::Running) {
            return Some(SubagentControlOutcome::Resumed);
        }
        // Finished: resume wakes it, re-running the goal on the same session.
        self.wake_finished_with_message(id, &goal, &goal).await
    }

    async fn control_action(
        &self,
        call_id: &str,
        action: &str,
        arguments: &serde_json::Value,
    ) -> ToolResult {
        let Some(task_id) = arguments.get("task_id").and_then(|v| v.as_str()) else {
            return ToolResult::error(call_id, format!("action '{action}' requires task_id"));
        };
        let text = arguments
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let outcome = match action {
            "queue" => self.queue_message(task_id, text).await,
            "steer" => self.steer(task_id, text).await,
            "interrupt" => self.interrupt(task_id, text).await,
            "talk" => self.talk(task_id, text).await,
            "pause" => self.pause(task_id).await,
            "resume" => self.resume(task_id).await,
            "resume_full" => {
                let message = if text.trim().is_empty() {
                    None
                } else {
                    Some(text)
                };
                self.resume_full(task_id, message).await
            }
            "kill" => {
                if self.kill(task_id).await {
                    Some(SubagentControlOutcome::Killed)
                } else {
                    None
                }
            }
            "snapshot" => {
                return match self.progress_snapshot(task_id).await {
                    Some(snap) => ToolResult::success(
                        call_id,
                        serde_json::to_string_pretty(&snap).unwrap_or_default(),
                    ),
                    None => ToolResult::error(
                        call_id,
                        format!("no live control channel for subagent '{task_id}'"),
                    ),
                };
            }
            _ => None,
        };
        match outcome {
            Some(o) => ToolResult::success(call_id, format!("Subagent [{task_id}] {action}: {o:?}. Use poll/list to observe progress.")),
            None => ToolResult::error(call_id, format!("could not {action} subagent '{task_id}': not found, killed, or no live control channel (missing message?)")),
        }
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
    controls: Option<Arc<SubagentControls>>,
) -> (String, String, Result<String, String>) {
    run_subagent_with_fallbacks(
        vec![slot],
        memory,
        notes,
        store,
        config,
        child_session_id,
        task,
        sub_cancel,
        event_notifier,
        approver,
        parent_session,
        controls,
    )
    .await
}

/// Run one child across an ordered provider list, rotating on provider errors.
///
/// The first slot runs the task as before. When a turn dies on a provider error (rate limit,
/// quota, auth, transient) and a next slot exists, the *same* child session continues on the
/// next provider with a handoff prompt — the transcript, its tool effects and its todo list all
/// carry over, so work already done is continued, not redone. The handoff is a fresh turn on the
/// same session rather than a rebind: `Agent` is generic over its provider, so a live rebind is
/// impossible, and a fresh turn replays the stored transcript either way.
#[allow(clippy::too_many_arguments)]
async fn run_subagent_with_fallbacks(
    slots: Vec<SubagentPoolEntry>,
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
    controls: Option<Arc<SubagentControls>>,
) -> (String, String, Result<String, String>) {
    let mut slots = slots.into_iter();
    let Some(first) = slots.next() else {
        return (
            child_session_id,
            task.goal,
            Err("subagent has no provider to run on".to_string()),
        );
    };
    let mut remaining: Vec<SubagentPoolEntry> = slots.collect();
    let goal = task.goal.clone();
    let mut slot = first;
    let mut prompt = subagent_prompt(&task);
    let mut rotation = 0usize;
    loop {
        let (id, _goal, outcome, leg_error) = run_subagent_leg(
            slot.clone(),
            memory.clone(),
            notes.clone(),
            store.clone(),
            config.clone(),
            child_session_id.clone(),
            task.clone(),
            prompt.clone(),
            sub_cancel.clone(),
            event_notifier.clone(),
            approver.clone(),
            parent_session.clone(),
            controls.clone(),
        )
        .await;
        match outcome {
            Ok(reply) => {
                // `queue` held messages only become visible now — after this
                // turn finished. Drain them as the prompt for a fresh turn on
                // the same session (same slot) and keep running; steer and
                // interrupt deliveries already happened inside the turn above.
                let held: Vec<String> = controls
                    .as_ref()
                    .map(|c| c.drain_held())
                    .unwrap_or_default();
                if !held.is_empty() && !sub_cancel.is_cancelled() {
                    prompt = held.join("\n\n");
                    continue;
                }
                return (id, goal, Ok(reply));
            }
            Err(error) => {
                let rotatable = leg_error.as_ref().is_some_and(|e| e.is_provider_failure());
                if sub_cancel.is_cancelled() || remaining.is_empty() || !rotatable {
                    let suffix = if rotation == 0 {
                        String::new()
                    } else {
                        format!(" (after {rotation} provider rotation(s))")
                    };
                    return (id, goal, Err(format!("{error}{suffix}")));
                }
                let next = remaining.remove(0);
                rotation += 1;
                warn!(
                    "subagent {id} rotating to fallback provider '{}' ({}) after error: {error}",
                    next.provider_id, next.model
                );
                if !sub_cancel.is_cancelled() {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                prompt = subagent_rotation_prompt(&task, &next, &slot, rotation);
                slot = next;
            }
        }
    }
}

/// The prompt a rotated child receives: the original goal, why it is continuing on a new model,
/// and an instruction not to redo finished work. The transcript already holds every tool result,
/// so this only frames the hand-off; it does not restate the history.
fn subagent_rotation_prompt(
    task: &SubagentTaskSpec,
    next: &SubagentPoolEntry,
    previous: &SubagentPoolEntry,
    rotation: usize,
) -> String {
    format!(
        "GOAL: {}\n\nCONTEXT:\n{} (rotation {rotation})\n\nYou are continuing an in-progress subagent task on a new provider/model ({} / {}) because the previous provider/model ({} / {}) stopped with a provider error (rate limit, quota, auth or transient failure). Everything above in this conversation \u{2014} your plan, tool calls, tool results, file edits and todo list \u{2014} already happened and is still valid: do not redo finished work, do not re-run commands whose effects are already on disk, and pick up from the last completed step. If a step was only half-done when the error hit, finish that step first, then continue to the goal. Finish with your final report as usual.",
        task.goal,
        task.context.as_deref().unwrap_or(""),
        next.provider_id,
        next.model,
        previous.provider_id,
        previous.model,
    )
}

/// One provider leg of a child run: build the agent, run one turn, report the outcome.
///
/// Extracted from the old single-shot runner so rotation can re-enter with a new provider and a
/// handoff prompt on the same child session. Billing happens per leg: a rotated child bills its
/// first model for the failed leg's usage and each later model for its own turns.
#[allow(clippy::too_many_arguments)]
async fn run_subagent_leg(
    slot: SubagentPoolEntry,
    memory: Arc<dyn MemoryEngine>,
    notes: Arc<dyn NotesEngine>,
    store: Option<Arc<SqliteSessionStore>>,
    config: Config,
    child_session_id: String,
    task: SubagentTaskSpec,
    prompt: String,
    sub_cancel: CancellationToken,
    event_notifier: Option<SubagentTaskEventNotifier>,
    approver: Option<Arc<dyn Approver>>,
    parent_session: Option<String>,
    controls: Option<Arc<SubagentControls>>,
) -> (String, String, Result<String, String>, Option<HarnessError>) {
    let SubagentPoolEntry {
        client: provider,
        effort,
        provider_id,
        model,
    } = slot;
    let child_registry = Arc::new(DefaultToolRegistry::new());
    let child_todo_scope =
        match register_child_tools(&config, &child_session_id, &child_registry).await {
            Ok(scope) => scope,
            Err(e) => {
                warn!(
                    "Failed to register tools for subagent {}: {}",
                    child_session_id, e
                );
                return (
                    child_session_id,
                    task.goal,
                    Err(format!("failed to register child tools: {e}")),
                    None,
                );
            }
        };

    let mut child_cfg = config.agent.clone();
    child_cfg.max_consecutive_failures = 5;
    child_cfg.require_hitl_for_mutation = config.agent.require_hitl_for_mutation;

    let log_path = config
        .paths
        .jobs_dir
        .join(format!("{}.log", child_session_id));
    let logger = SubagentLogger::new(log_path);
    log_subagent_start(&logger, &child_session_id, &task);

    let mut tracker = SubagentActivityTracker::new(
        child_session_id.clone(),
        task.goal.clone(),
        parent_session,
        event_notifier,
    );
    tracker.controls = controls.clone();
    let activity_tracker = tracker.clone();
    let provider = Arc::new(DynProvider {
        inner: provider,
        activity: Some(Arc::new(move |activity| activity_tracker.record(activity))),
        tracker: Some(tracker.clone()),
        logger: Some(logger.clone()),
        controls: tracker.controls.clone(),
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
    )
    .with_todo_scope(child_todo_scope);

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

    if let Some(ref c) = controls {
        agent.set_steer_queue(c.steer_queue.clone());
        agent.set_interrupt_handle(c.interrupt.clone());
        c.note_pending();
    }
    let mut leg_error: Option<HarnessError> = None;
    let run_cancel = sub_cancel.clone();
    let run_future = async move {
        if let Some(ref c) = controls {
            c.wait_if_paused().await;
        }
        let mut leg_cancel = run_cancel.child_token();
        let mut is_continue = false;
        loop {
            let res = if is_continue {
                agent.continue_turn(leg_cancel.clone()).await
            } else {
                agent.run_turn(&prompt, leg_cancel.clone()).await
            };
            match res {
                Err(HarnessError::Cancelled)
                    if !run_cancel.is_cancelled() && agent.take_resume_after_stop() =>
                {
                    // Free-route IP count changed: keep the 1.5s step pace
                    // before launching one `/continue` turn (same logic as
                    // daemon `spawn_session_turn`).
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    if run_cancel.is_cancelled() {
                        return Err(HarnessError::Cancelled);
                    }
                    crate::quota_recovery::set_recovery_stage(crate::quota_recovery::STAGE_RESUMED);
                    leg_cancel = run_cancel.child_token();
                    is_continue = true;
                }
                other => return other,
            }
        }
    };
    let run = match await_subagent_with_inactivity_timeout(
        run_future,
        &tracker,
        Duration::from_secs(SUBAGENT_IDLE_TIMEOUT_SECS),
        &sub_cancel,
    )
    .await
    {
        Ok(Ok(turn)) => Ok(turn),
        Ok(Err(e)) => {
            // Keep the structured error beside its text: rotation classifies on the variant, not
            // on a substring of its Display, which has already changed shape once.
            leg_error = Some(e.clone());
            Err(format!("agent turn error: {e}"))
        }
        Err(e) => Err(e),
    };
    if let Ok(turn) = &run {
        record_subagent_usage(&config, &provider_id, &model, &child_session_id, turn).await;
    }
    let outcome = run.map(|turn| turn.reply);
    // A reasoning-only finish is not a result: the turn loop substitutes NO_TEXT_RESPONSE
    // (or an empty string after tool calls) for the missing final text so the main UI has
    // something to render, but a delegated child that never wrote its answer has nothing
    // to hand back. Report it as the failure it is and point at the log, which holds the
    // reasoning and every tool result the child did produce.
    let outcome = outcome.and_then(|reply| {
        let trimmed = reply.trim();
        if trimmed.is_empty() || trimmed == NO_TEXT_RESPONSE {
            Err(format!(
                "subagent finished with no final text (reasoning only); full log: {}",
                logger.path.display()
            ))
        } else {
            Ok(reply)
        }
    });

    log_subagent_outcome(&logger, &outcome);

    // The log above holds the whole reply; what travels back to the parent is bounded.
    let outcome = outcome.map(|reply| clip_subagent_reply(&reply, &logger.path));

    (child_session_id, task.goal, outcome, leg_error)
}

/// Register the child's tool surface, scoped to its own session so its todos and jobs do not mix
/// with the parent's. Returns the scope so the child agent injects its own unfinished list.
async fn register_child_tools(
    config: &Config,
    child_session_id: &str,
    child_registry: &Arc<DefaultToolRegistry>,
) -> Result<crate::tools::TodoScope, HarnessError> {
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
        todo_scope.clone(),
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
    Ok(todo_scope)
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
                SubagentStatus::Paused { since } => {
                    let dur = since
                        .signed_duration_since(item.started_at)
                        .num_seconds()
                        .max(0);
                    (
                        "Paused",
                        format!(
                            "(paused after {}s; resume with delegate_task action=resume)",
                            dur
                        ),
                    )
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
                    SubagentStatus::Paused { since } => {
                        format!(
                            "Subagent [{}] is paused since {} (Goal: {}). Resume with delegate_task action=resume, or queue/steer guidance for when it continues.",
                            task.id, since, task.goal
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
                .filter(|r| {
                    !matches!(
                        r.status,
                        SubagentStatus::Running | SubagentStatus::Paused { .. }
                    )
                })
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
                        Some(task) => !matches!(
                            task.status,
                            SubagentStatus::Running | SubagentStatus::Paused { .. }
                        ),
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
                        .all(|task| {
                            !matches!(
                                task.status,
                                SubagentStatus::Running | SubagentStatus::Paused { .. }
                            )
                        })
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
                SubagentStatus::Paused { .. } => {
                    out.push_str("**Status:** Paused\n\n");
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
            let slots = self.spawn_slots_for(Some(idx));
            let memory = self.memory.clone();
            let notes = self.notes.clone();
            let store = self.store.clone();
            let config = current_cfg.clone();
            let sub_cancel = cancel_token.child_token();
            let sub_idx = idx + 1;
            let started_at = Utc::now();
            let child_session_id = new_child_session_id();
            let controls = Arc::new(SubagentControls::new());
            self.controls
                .write()
                .await
                .insert(child_session_id.clone(), controls.clone());
            let goal = task.goal.clone();
            let context = task.context.clone();
            let child_event_notifier = event_notifier.clone();
            let parent_session = crate::session_context::current();
            let child_approver = approver.clone();
            // Persistent wake context: retain the slot(s) and config this child ran under.
            self.wake_contexts.write().await.insert(
                child_session_id.clone(),
                SubagentWakeContext {
                    slots: slots.clone(),
                    config: config.clone(),
                    parent_session: parent_session.clone(),
                    context: context.clone(),
                    approver: child_approver.clone(),
                },
            );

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
                let outcome = std::panic::AssertUnwindSafe(run_subagent_with_fallbacks(
                    slots,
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
                    Some(controls),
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
                        // Retention (see SUBAGENT_FINISHED_HISTORY): only prune here with
                        // the killed set, then drop the ancillary maps for pruned ids.
                        drop(tasks);
                        self.prune_finished_with_cleanup().await;
                    }
                    // Persistent: keep controls (only cancels are removed on finish).
                    // A blocking child can be talked to after it returns.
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
        // The concurrency cap is global, not per call: repeated spawn calls must not pile
        // up unbounded children (each a full agent) behind separate per-call allowances.
        let running = self
            .tasks_state
            .read()
            .await
            .values()
            .filter(|record| matches!(record.status, SubagentStatus::Running))
            .count();
        let allowed = self.max_concurrent.saturating_sub(running);
        let not_started = not_started + tasks_to_run.len().saturating_sub(allowed);
        let tasks_to_run: Vec<SubagentTaskSpec> = tasks_to_run.into_iter().take(allowed).collect();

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

        let slots = self.spawn_slots_for(None);
        let memory = self.memory.clone();
        let notes = self.notes.clone();
        let store = self.store.clone();
        let config = current_cfg.clone();
        // Same gate as the blocking path: background children must be able to ask the human
        // rather than inherit the fail-closed background approver.
        let approver = self.attached_approver();
        let sub_cancel = CancellationToken::new();
        let controls = Arc::new(SubagentControls::new());
        self.controls
            .write()
            .await
            .insert(child_session_id.clone(), controls.clone());
        self.cancels
            .write()
            .await
            .insert(child_session_id.clone(), sub_cancel.clone());
        let tasks_state = self.tasks_state.clone();
        let controls_state = self.controls.clone();
        let wake_contexts_state = self.wake_contexts.clone();
        let cancels = self.cancels.clone();
        let notifier = self.notifier.clone();
        let steer_handle = session_steer_handle(&self.steer_handle);
        // Persistent wake context: a later talk reuses this slot, config and session.
        self.wake_contexts.write().await.insert(
            child_session_id.clone(),
            SubagentWakeContext {
                slots: slots.clone(),
                config: config.clone(),
                parent_session: parent_session.clone(),
                context: task.context.clone(),
                approver: approver.clone(),
            },
        );
        let cid = child_session_id.clone();
        let log_path_task = log_path_str;
        let goal_str = task.goal.clone();
        let ctx_opt = task.context.clone();
        let child_event_notifier = event_notifier.cloned();
        let finish_event_notifier = child_event_notifier.clone();

        tokio::spawn(async move {
            let panic_id = cid.clone();
            let panic_goal = goal_str.clone();
            let outcome = std::panic::AssertUnwindSafe(run_subagent_with_fallbacks(
                slots,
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
                Some(controls),
            ))
            .catch_unwind()
            .await;
            // A child that panicked still gets a finished record, so `wait`, `poll`, the live row
            // and the parent's notice all resolve instead of waiting on a `Running` ghost.
            let (id, goal, res) = match outcome {
                Ok(finished) => finished,
                Err(_) => (panic_id, panic_goal, Err(PANICKED_SUBAGENT.to_string())),
            };

            // Persistent: only the cancel token goes. Controls stay so a later talk can
            // queue into the same channel and wake this child on its same session.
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
                &controls_state,
                &wake_contexts_state,
                &cancels,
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
        "Spawn isolated child subagents to execute tasks in parallel without polluting the main conversation. Subagents run asynchronously in the background so you can continue replying and working immediately. A child is stopped only after it makes no model or tool progress for the inactivity timeout; every response or tool event resets that timer. Children are persistent: a completed or failed child keeps its controls and can be woken later with talk/queue/steer/interrupt/resume on the same session; kill is terminal."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "description": "Action to perform: 'spawn' (default), 'list', 'poll', 'wait', 'snapshot', 'queue', 'steer', 'interrupt', 'talk', 'pause', 'resume', 'resume_full', or 'kill'. Finished subagents are persistent: queue/steer/interrupt/talk/resume on a completed or failed child wake it on the same session. 'kill' is terminal.",
                    "enum": ["spawn", "list", "poll", "wait", "snapshot", "queue", "steer", "interrupt", "talk", "pause", "resume", "resume_full", "kill"]
                },
                "tasks": {
                    "type": "array",
                    "description": "List of subagent tasks to execute concurrently (max 4). Required for 'spawn'.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": {
                                "type": "string",
                                "description": "Short (3-7 word) summary label shown on the UI card header (e.g. 'Translate chunk1 knowledge docs')."
                            },
                            "agent": {
                                "type": "string",
                                "description": "Optional subagent role label shown on the card (defaults to 'general')."
                            },
                            "goal": {
                                "type": "string",
                                "description": "Specific task objective (keep concise if 'title' is omitted; put detailed instructions in 'context')."
                            },
                            "context": {
                                "type": "string",
                                "description": "Optional detailed prompt, background info, file paths, constraints, or instructions."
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
                "message": {
                    "type": "string",
                    "description": "Guidance text for queue/steer/interrupt/talk/resume_full actions. On a finished subagent this message wakes it on its same session."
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
        matches!(
            action,
            "spawn"
                | "queue"
                | "steer"
                | "interrupt"
                | "talk"
                | "pause"
                | "resume"
                | "resume_full"
                | "kill"
        )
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
            "queue" | "steer" | "interrupt" | "talk" | "pause" | "resume" | "resume_full" | "kill" | "snapshot" => {
                Ok(self.control_action(call_id, action, arguments).await)
            }
            other => Ok(ToolResult::error(
                call_id,
                format!("unknown action '{}': use spawn, list, poll, wait, snapshot, queue, steer, interrupt, talk, pause, resume, resume_full, or kill", other),
            )),
        }
    }
}

#[cfg(test)]
mod tests;
