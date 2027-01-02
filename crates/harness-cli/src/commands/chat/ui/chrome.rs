use std::sync::atomic::Ordering;

use colored::Colorize;
use harness_core::tools::todo::TodoSnapshot;

use super::super::render::truncate_to_cells;
use super::format::{format_delegate_task_row, format_save_notice};
use super::panels::{DelegateTaskRecord, DelegateTaskView, MemoryNotice, MAX_MEMORY_NOTICES};
use super::terminal::get_terminal_width;
use super::view::{ChatUi, MAX_SAVER_CARD_ROWS};

impl ChatUi {
    /// Record how many background shell jobs are running for this session.
    /// Called by the TUI loop's throttled daemon sync; a changed count
    /// repaints so the footer's `↓ N shell ·` hint appears/disappears live.
    pub fn set_background_job_count(&self, count: usize) {
        if self.background_jobs.swap(count, Ordering::SeqCst) != count {
            self.notify_tui();
        }
    }

    /// Whether any background shell job is currently active, from either the
    /// throttled job count or the live active-job list.
    pub fn has_active_background_jobs(&self) -> bool {
        self.background_jobs.load(Ordering::SeqCst) > 0
            || !self
                .active_background_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    /// Record the active background shell jobs (with live elapsed + output tail)
    /// so detached/backgrounded tool cards keep animating while running.
    pub fn set_active_background_jobs(&self, jobs: Vec<super::view::ActiveBackgroundJob>) {
        let count = jobs.len();
        let prev_count = self.background_jobs.swap(count, Ordering::SeqCst);
        let changed = {
            let mut guard = self
                .active_background_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *guard != jobs {
                *guard = jobs;
                true
            } else {
                false
            }
        };
        if changed || prev_count != count {
            self.notify_tui();
        }
    }

    /// Drop one finished background shell job immediately (e.g. on
    /// `AppEvent::JobCompleted`) so the footer count updates without waiting
    /// for the next daemon poll. Ignores unknown IDs so duplicate completion
    /// events cannot undercount sibling jobs.
    pub fn remove_active_background_job(&self, job_id: &str) {
        let removed_and_len = {
            let mut guard = self
                .active_background_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let before = guard.len();
            guard.retain(|j| j.id != job_id);
            if guard.len() != before {
                Some(guard.len())
            } else {
                None
            }
        };
        if let Some(new_len) = removed_and_len {
            self.background_jobs.store(new_len, Ordering::SeqCst);
            self.notify_tui();
        }
    }

    /// The rows the todo panel is drawn from.
    ///
    /// Todos are conversation entries now (`todo_list` tool cards), not a
    /// pinned panel above the composer, so this always returns empty. The
    /// snapshot is still tracked for compatibility (keys, refresh); it just
    /// has no pinned rendering.
    pub fn todo_panel_rows(&self, _width: usize) -> Vec<String> {
        Vec::new()
    }
    /// Replace the session's list and redraw the composer, so the new list shows at
    /// once.
    ///
    /// The panel is drawn above the composer, so a change to the list is a change to
    /// the box rather than a line in the transcript: it appears in place instead of
    /// scrolling up with the conversation.
    pub fn set_todo_panel(&self, snapshot: Option<TodoSnapshot>) {
        let changed = {
            let mut panel = self.todo_snapshot.lock().unwrap_or_else(|e| e.into_inner());
            if *panel == snapshot {
                false
            } else {
                *panel = snapshot;
                true
            }
        };
        if !changed {
            return;
        }
        if self.is_tui_mode() {
            self.notify_tui();
            return;
        }
        if !self.is_attended {
            // A headless run has no box to redraw, so the list is simply printed.
            for row in self.todo_panel_rows(get_terminal_width()) {
                println!("{}", row);
            }
            return;
        }
        if self.box_drawn.load(Ordering::SeqCst) {
            self.redraw_box();
        }
    }
    /// Whether a todo panel snapshot is active.
    pub fn has_todo_panel(&self) -> bool {
        self.todo_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }
    /// Flip whether the live TUI to-do list strip is folded to one line.
    pub fn toggle_todo_collapsed(&self) -> bool {
        let was = self.todo_collapsed.fetch_xor(true, Ordering::SeqCst);
        let now = !was;
        self.notify_tui();
        now
    }
    /// Show a delegated child above the composer.
    pub fn start_delegate_task(&self, id: &str, goal: &str) {
        let now = std::time::Instant::now();
        let changed = {
            let mut tasks = self
                .delegate_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
                let changed = task.goal != goal || task.activity != "starting";
                task.goal = goal.to_string();
                task.activity = "starting".to_string();
                changed
            } else {
                tasks.push(DelegateTaskView {
                    id: id.to_string(),
                    goal: goal.to_string(),
                    activity: "starting".to_string(),
                    started_at: now,
                    log_tail: Vec::new(),
                });
                true
            }
        };
        {
            let mut history = self
                .delegate_history
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(rec) = history.iter_mut().find(|r| r.id == id) {
                rec.goal = goal.to_string();
                rec.status = "running".to_string();
                rec.activity = "starting".to_string();
            } else {
                history.push(DelegateTaskRecord {
                    id: id.to_string(),
                    goal: goal.to_string(),
                    status: "running".to_string(),
                    activity: "starting".to_string(),
                    elapsed_secs: 0,
                    log_tail: Vec::new(),
                });
                if history.len() > 50 {
                    let drop_n = history.len() - 50;
                    history.drain(..drop_n);
                }
            }
        }
        if changed {
            self.redraw_box();
        }
    }
    /// Update what a running delegated child is doing.
    pub fn update_delegate_task(&self, id: &str, activity: &str) {
        let mut changed = false;
        let mut snapshot_log: Option<(u64, Vec<String>)> = None;
        {
            let mut tasks = self
                .delegate_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
                if task.activity != activity {
                    task.activity = activity.to_string();
                    if task.log_tail.last().map(String::as_str) != Some(activity) {
                        task.log_tail.push(activity.to_string());
                        if task.log_tail.len() > 120 {
                            let drop_n = task.log_tail.len() - 120;
                            task.log_tail.drain(..drop_n);
                        }
                    }
                    snapshot_log =
                        Some((task.started_at.elapsed().as_secs(), task.log_tail.clone()));
                    changed = true;
                }
            }
        }
        if let Some((elapsed, log)) = snapshot_log {
            let mut history = self
                .delegate_history
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(rec) = history.iter_mut().find(|r| r.id == id) {
                rec.activity = activity.to_string();
                rec.elapsed_secs = elapsed;
                rec.log_tail = log;
            }
        }
        if changed {
            self.notify_tui();
        }
    }
    /// Remove a delegated child after it finishes.
    pub fn finish_delegate_task(&self, id: &str) {
        self.finish_delegate_task_with_result(id, true, "");
    }
    /// Remove a delegated child after it finishes, recording its outcome in `delegate_history`.
    pub fn finish_delegate_task_with_result(&self, id: &str, ok: bool, summary: &str) {
        let removed = {
            let mut tasks = self
                .delegate_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let pos = tasks.iter().position(|task| task.id == id);
            pos.map(|idx| tasks.remove(idx))
        };
        let status = if ok { "completed" } else { "failed" };
        let summary_trimmed = summary.trim();
        {
            let mut history = self
                .delegate_history
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(rec) = history.iter_mut().find(|r| r.id == id) {
                rec.status = status.to_string();
                rec.activity = status.to_string();
                if let Some(ref t) = removed {
                    rec.elapsed_secs = t.started_at.elapsed().as_secs();
                    rec.log_tail = t.log_tail.clone();
                }
                if !summary_trimmed.is_empty() {
                    for line in summary_trimmed.lines() {
                        rec.log_tail.push(line.to_string());
                    }
                    if rec.log_tail.len() > 120 {
                        let drop_n = rec.log_tail.len() - 120;
                        rec.log_tail.drain(..drop_n);
                    }
                }
            } else if let Some(ref t) = removed {
                let mut log = t.log_tail.clone();
                if !summary_trimmed.is_empty() {
                    log.extend(summary_trimmed.lines().map(str::to_string));
                }
                history.push(DelegateTaskRecord {
                    id: t.id.clone(),
                    goal: t.goal.clone(),
                    status: status.to_string(),
                    activity: status.to_string(),
                    elapsed_secs: t.started_at.elapsed().as_secs(),
                    log_tail: log,
                });
            }
        }
        if removed.is_some() {
            self.redraw_box();
        }
    }
    /// Reconcile local `delegate_tasks` with a freshly fetched remote subagent list
    /// when attaching to or switching back to a `luna web` session.
    pub fn sync_remote_delegate_tasks(
        &self,
        records: &[harness_core::tools::delegate::SubagentTaskRecord],
    ) {
        use harness_core::tools::delegate::SubagentStatus;
        let running_ids: std::collections::HashSet<&str> = records
            .iter()
            .filter(|r| matches!(r.status, SubagentStatus::Running))
            .map(|r| r.id.as_str())
            .collect();
        let stale_ids: Vec<String> = {
            let tasks = self
                .delegate_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            tasks
                .iter()
                .filter(|t| !running_ids.contains(t.id.as_str()))
                .map(|t| t.id.clone())
                .collect()
        };
        for id in stale_ids {
            if let Some(rec) = records.iter().find(|r| r.id == id) {
                match &rec.status {
                    SubagentStatus::Completed { reply, .. } => {
                        self.finish_delegate_task_with_result(&id, true, reply);
                    }
                    SubagentStatus::Failed { error, .. } => {
                        self.finish_delegate_task_with_result(&id, false, error);
                    }
                    SubagentStatus::Running | SubagentStatus::Paused { .. } => {}
                }
            } else {
                self.finish_delegate_task(&id);
            }
        }
        for rec in records {
            if matches!(rec.status, SubagentStatus::Running) {
                self.start_delegate_task(&rec.id, &rec.goal);
            }
        }
    }
    /// The rows that announce delegated children still running in the background.
    /// Only one is shown in the CLI above the composer; full details for all running subagents
    /// are inspected in the background viewer.
    pub fn delegate_task_rows(&self, width: usize) -> Vec<String> {
        let tasks = self
            .delegate_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(task) = tasks.last() {
            vec![format_delegate_task_row(task, tasks.len() - 1, width)]
        } else {
            Vec::new()
        }
    }
    /// Announce one memory the background saver wrote, with detail.
    pub fn push_memory_notice_with_detail(&self, name: &str, detail: Option<&str>, status: &str) {
        self.push_save_notice("memory", name, detail, status);
    }
    /// Announce a note the background saver wrote, updated, archived, or merged, with detail.
    pub fn push_note_notice_with_detail(&self, name: &str, detail: Option<&str>, status: &str) {
        self.push_save_notice("note", name, detail, status);
    }
    /// The shared notice path: one temporary row per stored item, whatever store it lives in.
    fn push_save_notice(&self, storage: &str, name: &str, detail: Option<&str>, status: &str) {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() || name == "-" {
            return;
        }
        let status = status.trim().to_string();
        let detail = detail
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty());
        let changed = {
            let mut notices = self
                .memory_notices
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // One row per item: a later pass that updates the same record replaces the old
            // status instead of stacking a stale `saved` beside a fresh `updated`.
            if let Some(existing) = notices
                .iter_mut()
                .find(|notice| notice.storage == storage && notice.name == name)
            {
                if existing.status == status && existing.detail == detail {
                    false
                } else {
                    existing.status = status.clone();
                    existing.detail = detail.clone();
                    true
                }
            } else {
                notices.push(MemoryNotice {
                    storage: storage.to_string(),
                    name: name.clone(),
                    detail: detail.clone(),
                    status: status.clone(),
                });
                if notices.len() > MAX_MEMORY_NOTICES {
                    let excess = notices.len() - MAX_MEMORY_NOTICES;
                    notices.drain(..excess);
                }
                true
            }
        };
        if !changed {
            return;
        }
        if self.is_attended {
            self.redraw_box();
        } else {
            // No composer to hold a temporary row, so the run log gets the line instead.
            self.emit_above(&format_save_notice(
                storage,
                &name,
                detail.as_deref(),
                &status,
                get_terminal_width(),
            ));
        }
    }
    /// Drop the background-saver notices. Called only when the user sends a
    /// new message (see the turn-launch paths in `turn.rs` and the remote
    /// launch in `remote.rs`): a saver card must outlive internal turns,
    /// resyncs, and session hydration, which never clear it.
    pub fn clear_memory_notices(&self) {
        let had = {
            let mut notices = self
                .memory_notices
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let had = !notices.is_empty();
            notices.clear();
            had
        };
        if had {
            self.redraw_box();
        }
    }
    /// The background-saver card: a header naming what landed, then one row
    /// per saved memory/note (name, status, and the detail the saver
    /// reported — object value or before→after). Holds until the user sends
    /// another message. Bounded; the newest items win and any overflow is
    /// named on the header.
    pub fn memory_notice_rows(&self, width: usize) -> Vec<String> {
        let notices = self
            .memory_notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if notices.is_empty() {
            return Vec::new();
        }
        let memories = notices.iter().filter(|n| n.storage == "memory").count();
        let notes = notices.len() - memories;
        let mut parts: Vec<String> = Vec::new();
        if memories > 0 {
            parts.push(format!(
                "{memories} memor{}",
                if memories == 1 { "y" } else { "ies" }
            ));
        }
        if notes > 0 {
            parts.push(format!("{notes} note{}", if notes == 1 { "" } else { "s" }));
        }
        let overflow = notices.len().saturating_sub(MAX_SAVER_CARD_ROWS - 1);
        let shown = &notices[overflow..];
        let mut header = format!("🧠 background saver — saved {}", parts.join(" · "));
        if overflow > 0 {
            header.push_str(&format!(" (+{overflow} older)"));
        }
        let budget = width.saturating_sub(2);
        let mut rows = vec![truncate_to_cells(&header, budget).cyan().bold().to_string()];
        rows.extend(shown.iter().map(|notice| {
            format_save_notice(
                &notice.storage,
                &notice.name,
                notice.detail.as_deref(),
                &notice.status,
                width,
            )
        }));
        rows
    }
    pub fn box_row_count(&self) -> usize {
        4 + if self.queue_depth() > 0 { 1 } else { 0 }
            + self.todo_panel_rows(get_terminal_width()).len()
            + self.delegate_task_rows(get_terminal_width()).len()
            + self.memory_notice_rows(get_terminal_width()).len()
    }
    /// How many submitted messages are waiting to be sent.
    pub fn set_queue_depth(&self, depth: usize) {
        self.queue_depth.store(depth, Ordering::SeqCst);
        self.redraw_queue_line();
    }
    pub fn queue_depth(&self) -> usize {
        self.queue_depth.load(Ordering::SeqCst)
    }
}
