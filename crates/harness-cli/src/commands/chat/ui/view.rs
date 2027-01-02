use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use harness_core::tools::todo::TodoSnapshot;

use super::super::render::OutputBlockKind;
use super::panels::{
    BoxDrawnMetrics, ChatStatus, DelegateTaskRecord, DelegateTaskView, LandingAnimation,
    LiveRegion, MemoryNotice,
};
use super::terminal::PaintInFlight;

#[derive(Clone)]
pub struct ChatUi {
    pub input_buf: Arc<Mutex<String>>,
    pub(super) status: Arc<Mutex<Option<ChatStatus>>>,
    pub(super) live: Arc<Mutex<LiveRegion>>,
    pub(super) last_block: Arc<Mutex<OutputBlockKind>>,
    pub(super) transient_error: Arc<Mutex<Option<(String, std::time::Instant)>>>,
    /// The todo panel's source: the session's list, as it stands.
    ///
    /// The list is kept rather than the rows it was drawn into, so the panel is
    /// rendered at the width the terminal has now — a resize redraws it at the new
    /// width without the list having to be read again.
    pub(super) todo_snapshot: Arc<Mutex<Option<TodoSnapshot>>>,
    /// Whether the panel is folded to a single row.
    pub(super) todo_collapsed: Arc<AtomicBool>,
    /// Messages the user submitted while the agent could not take them yet, still waiting to be
    /// sent. Only the count lives here: the queue itself belongs to the loop that drains it.
    pub(super) queue_depth: Arc<AtomicUsize>,
    /// Delegated children that are still running. These stay visible above the composer after
    /// the main turn ends, so a background task never disappears without a trace.
    pub(super) delegate_tasks: Arc<Mutex<Vec<DelegateTaskView>>>,
    /// Recent delegated children (running or finished) so the subagent modal and inspector can
    /// show live progress and recent history even when the backend is OpenCode rather than
    /// Luna's built-in `delegate_task` tool.
    pub(super) delegate_history: Arc<Mutex<Vec<DelegateTaskRecord>>>,
    /// Memories the detached saver just wrote, shown above the status line until the next turn.
    pub(super) memory_notices: Arc<Mutex<Vec<MemoryNotice>>>,
    /// Whether a turn is in flight. Only the composer's hint reads it: the empty line says
    /// something different depending on whether Luna is idle or working.
    pub(super) turn_active: Arc<AtomicBool>,
    /// Whether the user requested cancel and the TUI is waiting for the daemon
    /// turn to unwind and settle (distinguishes "Stopping…" from "Thinking…").
    pub(super) turn_stopping: Arc<AtomicBool>,
    /// Running background shell jobs for this session, refreshed by the TUI
    /// loop's throttled daemon sync (see `set_background_job_count`).
    pub(super) background_jobs: Arc<AtomicUsize>,
    pub(super) active_background_jobs: Arc<Mutex<Vec<ActiveBackgroundJob>>>,
    pub(super) box_drawn: Arc<AtomicBool>,
    /// The fresh-session mark while its shower is running. `None` once the transcript starts or
    /// the screen is cleared: the mark then stays in the scrollback as the last frame drawn.
    pub(super) landing: Arc<Mutex<Option<LandingAnimation>>>,
    pub(super) drawn_metrics: Arc<Mutex<Option<BoxDrawnMetrics>>>,
    /// Set while an interactive prompt owns the screen.
    ///
    /// Updates arrive from tasks the chat loop is not running — the provider's usage callback, a
    /// delegated child finishing — and a paint there would land on the alternate screen around the
    /// question instead of on the transcript. While this is set the state is still updated, but the
    /// composer is not drawn.
    pub(super) modal_active: Arc<AtomicBool>,
    /// Paints running right now, so a modal can wait for the last one before it takes the screen.
    ///
    /// The flag alone closes the common case: a paint that sees it returns without drawing. A
    /// paint that had already passed the check when the flag went up would still land on the
    /// modal's screen instead of the transcript, so entering the alternate buffer waits for this
    /// to fall to zero first.
    pub(super) paints_in_flight: Arc<AtomicUsize>,
    /// Transcript lines produced while a modal owned the screen, written once it is gone.
    pub(super) pending_above: Arc<Mutex<Vec<String>>>,
    /// Lines a slash command emitted while [`ChatUi::begin_command_capture`] had it open.
    ///
    /// The command's text is already printed above the composer as it runs; this copy is what
    /// lets the chat loop keep the command and its result in the transcript, where a Ctrl+O
    /// redraw can render them again instead of losing them.
    pub(super) command_capture: Arc<Mutex<Option<Vec<String>>>>,
    pub(super) tui_mode: Arc<AtomicBool>,
    pub(super) tui_notify: Arc<tokio::sync::Notify>,
    /// Monotonic counter bumped on every state change that a redraw could show.
    ///
    /// The TUI loop compares this against the value it last painted: if nothing
    /// changed, the expensive snapshot clone (whole reasoning/content strings,
    /// tool tails, status) is skipped entirely. Bumped in [`Self::notify_tui`]
    /// so every existing notifier automatically marks the frame dirty.
    pub(super) snapshot_version: Arc<std::sync::atomic::AtomicU64>,
    pub(super) compaction_completed: Arc<AtomicBool>,
    pub(super) compaction_result:
        Arc<Mutex<Option<(harness_core::CompactionNotice, std::time::Duration)>>>,
    pub is_attended: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TuiPtyPane {
    /// `pty_start · chat`: what the mirror is showing.
    pub title: String,
    /// The terminal screen, oldest line first.
    pub lines: Vec<String>,
    /// Whether a pty call is running right now.
    pub running: bool,
    /// Seconds since the agent last drove this pty.
    pub idle_secs: u64,
}

/// How long a pty mirror stays on screen after the agent stops driving it.
///
/// A pty session is a long-lived window, so the mirror must survive a finished call. It should not
/// survive forever: a pane left from an abandoned session would cover the transcript for the rest
/// of the run. Ten minutes of quiet is the cutoff.
pub const PTY_PANE_IDLE_SECS: u64 = 600;

/// How many chrome rows may sit between the transcript and the composer.
///
/// The chrome is transient status — one line each for a queued message, a compaction, a done todo.
/// Left uncapped it grows with whatever is running and squeezes the transcript down to its floor,
/// which reads as the transcript having been swallowed.
pub const MAX_CHROME_ROWS: usize = 6;

/// How many rows the background-saver card may occupy above the composer.
/// It is its own bounded strip (header + items), separate from the 6-row
/// transient chrome cap, so saver output is never tail-sliced away behind a
/// queue or error line — but a saver pass cannot take the whole screen either.
pub const MAX_SAVER_CARD_ROWS: usize = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveBackgroundJob {
    pub id: String,
    pub elapsed_secs: u64,
    pub tail_lines: Vec<String>,
}

/// One running call as the TUI paints it.
#[derive(Clone, Debug)]
pub struct TuiLiveTool {
    pub call: String,
    pub tool_name: String,
    pub arguments: serde_json::Value,
    pub detail: Option<String>,
    pub elapsed_secs: f32,
    pub output_hidden: usize,
    pub output_raw: Vec<String>,
}

/// The live snapshot the TUI paints: data, never ANSI-styled text.
#[derive(Clone, Debug, Default)]
pub struct TuiLiveSnapshot {
    pub reasoning: String,
    pub reasoning_secs: Option<f32>,
    /// The model is thinking on an encrypted channel (no readable reasoning text):
    /// the card shows elapsed thinking from `reasoning_secs` with no body.
    pub thinking_encrypted: bool,
    pub content: String,
    pub activity_call: Option<String>,
    pub activity_tool_name: Option<String>,
    pub activity_args: Option<serde_json::Value>,
    pub activity_detail: Option<String>,
    pub activity_elapsed_secs: Option<f32>,
    /// Elapsed seconds per in-flight call, keyed by its formatted call line, so a
    /// parallel batch's non-last running cards count from their own starts.
    pub tool_elapsed_secs: Vec<(String, f32)>,
    /// Every in-flight call with its own output tail. A parallel batch can run several
    /// tools at once, and each card must show only that call's output.
    pub running_tools: Vec<TuiLiveTool>,
    pub activity_tool_output_hidden: usize,
    pub activity_tool_output_raw: Vec<String>,
    /// Whether Ctrl+O expanded the live tool tail for the running call.
    pub tool_output_expanded: bool,
    /// The pty session the agent is driving, if one is open and recent enough to show.
    pub pty_pane: Option<TuiPtyPane>,
    pub compacting: Option<(bool, f32)>,
    pub model: String,
    pub tokenharbor_usage: Option<harness_providers::TokenHarborPoolUsage>,
    pub context_used: u32,
    pub context_max: u32,
    pub yolo: bool,
    pub plan_mode: bool,
    pub work_mode: bool,
    pub goal_progress: Option<(usize, usize)>,
    pub session_name: String,
    pub queue_depth: usize,
    pub transient_error: Option<String>,
    pub todo_snapshot: Option<TodoSnapshot>,
    pub todo_collapsed: bool,
    pub delegate_count: usize,
    /// Running background shell jobs owned by this session (daemon queue
    /// list, refreshed on the loop's throttled sync). Drives the footer's
    /// `↓ N shell ·` hint even after the foreground turn that spawned them
    /// has ended — detached jobs outlive their turn.
    pub background_job_count: usize,
    pub active_background_jobs: Vec<ActiveBackgroundJob>,
    pub memory_notices: Vec<(String, String, Option<String>, String)>,
    pub memory_distilling: Option<(String, f32)>,
    /// True after a local cancel fired while the remote turn settle is still pending.
    pub turn_stopping: bool,
}

impl ChatUi {
    pub fn new(is_attended: bool) -> Self {
        Self::new_with_tui_notify(is_attended, Arc::new(tokio::sync::Notify::new()))
    }

    pub fn new_with_tui_notify(is_attended: bool, tui_notify: Arc<tokio::sync::Notify>) -> Self {
        Self {
            input_buf: Arc::new(Mutex::new(String::new())),
            status: Arc::new(Mutex::new(None)),
            live: Arc::new(Mutex::new(LiveRegion::default())),
            last_block: Arc::new(Mutex::new(OutputBlockKind::None)),
            transient_error: Arc::new(Mutex::new(None)),
            todo_snapshot: Arc::new(Mutex::new(None)),
            todo_collapsed: Arc::new(AtomicBool::new(false)),
            queue_depth: Arc::new(AtomicUsize::new(0)),
            delegate_tasks: Arc::new(Mutex::new(Vec::new())),
            delegate_history: Arc::new(Mutex::new(Vec::new())),
            memory_notices: Arc::new(Mutex::new(Vec::new())),
            turn_active: Arc::new(AtomicBool::new(false)),
            turn_stopping: Arc::new(AtomicBool::new(false)),
            background_jobs: Arc::new(AtomicUsize::new(0)),
            active_background_jobs: Arc::new(Mutex::new(Vec::new())),
            box_drawn: Arc::new(AtomicBool::new(false)),
            landing: Arc::new(Mutex::new(None)),
            drawn_metrics: Arc::new(Mutex::new(None)),
            modal_active: Arc::new(AtomicBool::new(false)),
            paints_in_flight: Arc::new(AtomicUsize::new(0)),
            pending_above: Arc::new(Mutex::new(Vec::new())),
            command_capture: Arc::new(Mutex::new(None)),
            tui_mode: Arc::new(AtomicBool::new(false)),
            tui_notify,
            snapshot_version: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            compaction_completed: Arc::new(AtomicBool::new(false)),
            compaction_result: Arc::new(Mutex::new(None)),
            is_attended,
        }
    }
    pub fn set_tui_mode(&self, on: bool) {
        self.tui_mode.store(on, Ordering::SeqCst);
    }
    pub fn is_tui_mode(&self) -> bool {
        self.tui_mode.load(Ordering::SeqCst)
    }
    pub fn tui_notifier(&self) -> Arc<tokio::sync::Notify> {
        self.tui_notify.clone()
    }
    /// Mark the TUI snapshot dirty without waking the event-loop notifier.
    ///
    /// Used inside `animation.tick()` so elapsed timers refresh on the next draw without causing a
    /// self-wake back into the `tui_notifier.notified()` arm.
    pub fn bump_snapshot_version(&self) {
        self.snapshot_version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn notify_tui(&self) {
        self.bump_snapshot_version();
        if self.is_tui_mode() {
            self.tui_notify.notify_one();
        }
    }
    /// Current snapshot version: cheap dirty-check for the TUI loop.
    pub fn snapshot_version(&self) -> u64 {
        self.snapshot_version
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn active_delegate_tasks(&self) -> Vec<(String, String, String)> {
        let tasks = self
            .delegate_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        tasks
            .iter()
            .map(|t| (t.id.clone(), t.goal.clone(), t.activity.clone()))
            .collect()
    }
    pub fn delegate_task_records(&self) -> Vec<DelegateTaskRecord> {
        let tasks = self
            .delegate_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let history = self
            .delegate_history
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(tasks.len() + history.len());
        let mut seen = std::collections::HashSet::new();
        for t in tasks.iter() {
            seen.insert(t.id.clone());
            out.push(DelegateTaskRecord {
                id: t.id.clone(),
                goal: t.goal.clone(),
                status: "running".to_string(),
                activity: t.activity.clone(),
                elapsed_secs: t.started_at.elapsed().as_secs(),
                log_tail: t.log_tail.clone(),
            });
        }
        for rec in history.iter().rev() {
            if seen.insert(rec.id.clone()) {
                out.push(rec.clone());
            }
        }
        out
    }
    /// Tell the UI that a modal owns the screen, or that it has been given back.
    ///
    /// While a modal is up the composer must not be painted: updates can arrive from tasks the
    /// chat loop is not running, and a paint there would land on the alternate screen around the
    /// question. Giving the screen back flushes any transcript lines that arrived meanwhile; the
    /// caller repaints the composer if it needs to show state that changed under the modal.
    pub fn set_modal_active(&self, active: bool) {
        let was = self.modal_active.swap(active, Ordering::SeqCst);
        if was && !active {
            let pending: Vec<String> = {
                let mut pending = self.pending_above.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *pending)
            };
            for text in pending {
                self.emit_above(&text);
            }
        }
    }
    /// Whether an interactive prompt currently owns the screen.
    pub fn modal_active(&self) -> bool {
        self.modal_active.load(Ordering::SeqCst)
    }
    /// Start recording everything [`Self::emit_above`] writes.
    ///
    /// Called around a slash command so the chat loop can turn what the command printed into a
    /// transcript turn. A capture already open is replaced: only the innermost command owns it.
    pub fn begin_command_capture(&self) {
        *self
            .command_capture
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Vec::new());
    }
    /// Stop recording and return the captured lines, or `None` when no capture was open.
    pub fn end_command_capture(&self) -> Option<Vec<String>> {
        self.command_capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
    /// Count one paint as running until the returned guard is dropped.
    ///
    /// Taken before [`Self::modal_active`] is read: a paint that started before the flag went up
    /// is then visible to [`Self::wait_for_paints`], and one that starts after it sees the flag.
    pub(super) fn paint_in_flight(&self) -> PaintInFlight {
        self.paints_in_flight.fetch_add(1, Ordering::SeqCst);
        PaintInFlight(self.paints_in_flight.clone())
    }
    /// Wait, briefly, for a paint that was already running when the modal went up.
    ///
    /// `set_modal_active(true)` must be called first: new paints then bail out at the flag while
    /// the ones already printing finish. The wait is bounded — a wedged paint must not keep the
    /// question off the screen forever.
    pub async fn wait_for_paints(&self) {
        const MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(50);
        const POLL: std::time::Duration = std::time::Duration::from_millis(1);
        let start = std::time::Instant::now();
        while self.paints_in_flight.load(Ordering::SeqCst) > 0 && start.elapsed() < MAX_WAIT {
            tokio::time::sleep(POLL).await;
        }
    }
    pub fn set_transient_error(&self, err: Option<String>) {
        *self
            .transient_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = err.map(|m| (m, std::time::Instant::now()));
        self.notify_tui();
    }
    pub fn transient_error(&self) -> Option<String> {
        let mut guard = self
            .transient_error
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((_, at)) = *guard {
            if at.elapsed().as_secs() >= 8 {
                *guard = None;
            }
        }
        guard.as_ref().map(|(msg, _)| msg.clone())
    }
    pub fn clear_transient_error(&self) {
        *self
            .transient_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.notify_tui();
    }
    pub fn has_status(&self) -> bool {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }
    pub fn clear_live_state(&self) {
        self.turn_stopping.store(false, Ordering::SeqCst);
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.reasoning.clear();
        live.reasoning_started = None;
        live.thinking_encrypted = false;
        live.content.clear();
        live.rows.clear();
        live.activities.clear();
        live.tool_output_expanded = false;
        live.compaction = None;
        drop(live);
        self.notify_tui();
    }
    pub fn tui_snapshot(&self, _width: usize) -> TuiLiveSnapshot {
        let mut snap = TuiLiveSnapshot::default();
        {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            snap.reasoning = live.reasoning.clone();
            snap.reasoning_secs = live
                .reasoning_started
                .map(|started| started.elapsed().as_secs_f32());
            snap.thinking_encrypted = live.thinking_encrypted;
            snap.content = live.content.clone();
            let tail_limit = if live.tool_output_expanded {
                40
            } else {
                // Honor the display block limit when set; the running
                // card caps physical rows again at render time.
                live.block_limit.unwrap_or(7)
            };
            snap.tool_elapsed_secs = live
                .activities
                .iter()
                .map(|a| (a.call.clone(), a.started.elapsed().as_secs_f32()))
                .collect();
            snap.running_tools = live
                .activities
                .iter()
                .map(|act| {
                    let (hidden, raw_lines) = act.output.raw_tail(tail_limit);
                    TuiLiveTool {
                        call: act.call.clone(),
                        tool_name: act.tool_name.clone(),
                        arguments: act.arguments.clone(),
                        detail: act.detail.clone(),
                        elapsed_secs: act.started.elapsed().as_secs_f32(),
                        output_hidden: hidden,
                        output_raw: raw_lines,
                    }
                })
                .collect();
            if let Some(act) = snap.running_tools.last() {
                snap.activity_call = Some(act.call.clone());
                snap.activity_tool_name = Some(act.tool_name.clone());
                snap.activity_args = Some(act.arguments.clone());
                snap.activity_detail = act.detail.clone();
                snap.activity_elapsed_secs = Some(act.elapsed_secs);
                snap.activity_tool_output_hidden = act.output_hidden;
                snap.activity_tool_output_raw = act.output_raw.clone();
                snap.tool_output_expanded = live.tool_output_expanded;
            }
            if let Some(comp) = &live.compaction {
                snap.compacting = Some((comp.forced, comp.started.elapsed().as_secs_f32()));
            }
            if let Some(dist) = &live.memory_distillation {
                snap.memory_distilling =
                    Some((dist.model.clone(), dist.started.elapsed().as_secs_f32()));
            }
            let pty_expired = live.pty_pane.as_ref().is_some_and(|pane| {
                !pane.running && pane.last_activity.elapsed().as_secs() >= PTY_PANE_IDLE_SECS
            });
            if pty_expired {
                live.pty_pane = None;
            }
            if let Some(pane) = &live.pty_pane {
                snap.pty_pane = Some(TuiPtyPane {
                    title: pane.title.clone(),
                    lines: pane.lines.clone(),
                    running: pane.running,
                    idle_secs: pane.last_activity.elapsed().as_secs(),
                });
            }
        }
        if let Some(st) = self
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            snap.model = st.model.clone();
            snap.tokenharbor_usage = st.tokenharbor_usage.clone();
            snap.context_used = st.context_used;
            snap.context_max = st.context_max;
            snap.yolo = st.yolo;
            snap.plan_mode = st.plan_mode;
            snap.work_mode = st.work_mode;
            snap.goal_progress = st.goal_progress;
            snap.session_name = st.session_name.clone();
        }
        snap.queue_depth = self.queue_depth.load(Ordering::SeqCst);
        snap.turn_stopping = self.turn_stopping.load(Ordering::SeqCst);
        snap.transient_error = self.transient_error();
        snap.background_job_count = self.background_jobs.load(Ordering::SeqCst);
        snap.active_background_jobs = self
            .active_background_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        snap.todo_snapshot = self
            .todo_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        snap.todo_collapsed = self.todo_collapsed.load(Ordering::SeqCst);
        {
            let tasks = self
                .delegate_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            snap.delegate_count = tasks.len();
        }
        {
            let notices = self
                .memory_notices
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            snap.memory_notices = notices
                .iter()
                .map(|n| {
                    (
                        n.storage.clone(),
                        n.name.clone(),
                        n.detail.clone(),
                        n.status.clone(),
                    )
                })
                .collect();
        }
        snap
    }
}
