use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::approval::ToolPreview;
use crate::error::HarnessError;
use crate::traits::Tool;
use crate::types::ToolResult;

/// A session's todo list, and where it lives.
///
/// The list belongs to the session, not to the workspace: two conversations in the same
/// workspace must not see each other's tasks, and a new conversation starts with an
/// empty list. The scope is a shared handle, so a host can point it at another session
/// — a fork continues the work of the conversation it was forked from, a new session
/// starts over — without rebuilding the tool registry.
#[derive(Clone, Debug, Default)]
pub struct TodoScope {
    inner: Arc<RwLock<ScopeInner>>,
}

#[derive(Clone, Debug, Default)]
struct ScopeInner {
    dir: PathBuf,
    session: String,
}

impl TodoScope {
    /// A scope for one session, with the lists kept in `dir`.
    pub fn new(dir: impl Into<PathBuf>, session: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(ScopeInner {
                dir: dir.into(),
                session: session.into(),
            })),
        }
    }

    /// Point the scope at another session.
    pub fn set_session(&self, session: impl Into<String>) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.session = session.into();
    }

    /// The session the scope points at.
    pub fn session(&self) -> String {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .session
            .clone()
    }

    /// The file the current session's list lives in.
    pub fn path(&self) -> PathBuf {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let name = if inner.session.trim().is_empty() {
            "unscoped".to_string()
        } else {
            sanitize_file_stem(&inner.session)
        };
        inner.dir.join(format!("{}.json", name))
    }
}

/// Keeps a session id from escaping the directory it names.
fn sanitize_file_stem(session: &str) -> String {
    let cleaned: String = session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "unscoped".to_string()
    } else {
        cleaned
    }
}

/// On-disk shape. `next_id` is the max id ever issued plus one, so ids are stable across
/// removals and never reused (a stale model reference cannot point at a different task).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
struct TodoFile {
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    items: Vec<TodoItem>,
}

/// One task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: u64,
    pub text: String,
    pub status: TodoStatus,
}

/// Where a task stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Done,
}

impl TodoStatus {
    /// The glyph that carries the state: a tick for what is finished, a triangle for
    /// what is running, an empty circle for what is still open.
    ///
    /// They read apart at a glance, which a set of near-identical checkbox outlines
    /// does not.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Pending => "○",
            Self::InProgress => "▸",
            Self::Done => "✔",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "pending" | "todo" | "open" => Some(Self::Pending),
            "in_progress" | "in-progress" | "inprogress" | "doing" | "working" => {
                Some(Self::InProgress)
            }
            "done" | "completed" | "complete" | "finished" | "closed" => Some(Self::Done),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
        }
    }
}

/// A list as it stands on disk, for a reader that only wants to show it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TodoSnapshot {
    #[serde(default)]
    pub items: Vec<TodoItem>,
}

impl TodoSnapshot {
    /// How many tasks are done, in progress and still open.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut done = 0;
        let mut active = 0;
        let mut pending = 0;
        for item in &self.items {
            match item.status {
                TodoStatus::Done => done += 1,
                TodoStatus::InProgress => active += 1,
                TodoStatus::Pending => pending += 1,
            }
        }
        (done, active, pending)
    }

    /// The task with this id, if the list still has it.
    pub fn find(&self, id: u64) -> Option<&TodoItem> {
        self.items.iter().find(|item| item.id == id)
    }

    /// Whether the list has work left, i.e. at least one task that is not finished.
    ///
    /// An empty list is *finished*, not complete: there is nothing to track, so a host that draws a
    /// checklist should retire it either way.
    pub fn is_finished(&self) -> bool {
        self.items
            .iter()
            .all(|item| item.status == TodoStatus::Done)
    }
}

/// Read a list from disk. A missing or unreadable file is an empty list, not an error:
/// the panel is decoration, and decoration must never break the transcript.
pub fn read_snapshot(path: &Path) -> TodoSnapshot {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return TodoSnapshot::default();
    };
    let Ok(file) = serde_json::from_str::<TodoFile>(&raw) else {
        return TodoSnapshot::default();
    };
    TodoSnapshot { items: file.items }
}

impl TodoSnapshot {
    /// Serialize for the renderer's running-card detail channel (see
    /// `push_running_tool_card`): the in-flight `todo_list` step shows the
    /// current list instead of the generic spinner card. `None`-able by
    /// design — a caller with no snapshot passes `None` and renders the
    /// generic card.
    pub fn to_render_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// Parse a [`Self::to_render_json`] payload; anything else is `None`.
    pub fn from_render_json(raw: &str) -> Option<Self> {
        serde_json::from_str(raw).ok()
    }
}

/// The todo block injected into the model context on every turn and tool-loop
/// round, and handed to the compaction summariser as authoritative state.
///
/// `None` when there is nothing unfinished to track: an empty system turn must not
/// pay for a checklist reminder, and a finished list is retired by the hosts
/// anyway. Only unfinished (`pending`/`in_progress`) tasks are listed — done tasks
/// are history, and carrying them forever would bloat every later request.
pub fn unfinished_todo_block(snapshot: &TodoSnapshot) -> Option<String> {
    let open: Vec<&TodoItem> = snapshot
        .items
        .iter()
        .filter(|item| item.status != TodoStatus::Done)
        .collect();
    if open.is_empty() {
        return None;
    }
    let mut on_block = String::from(
        "CURRENT TODO LIST (authoritative — this harness re-sends it every round; do not rely on remembering earlier todo_list calls):\n",
    );
    for item in &open {
        on_block.push_str(&format!(
            "- [{}] {}: {}\n",
            item.id,
            item.status.as_str(),
            item.text
        ));
    }
    on_block.push_str(
        "Keep this list current in real time: call `todo_list(action: \"update\", id: <id>, status: \"in_progress\")` when you start a step and `status: \"done\"` immediately when it is finished and verified. On compaction, copy these unfinished items verbatim into the checkpoint's Todo State section.",
    );
    Some(on_block)
}

pub struct TodoListTool {
    scope: TodoScope,
    /// Serializes read-modify-write cycles so two concurrent calls cannot lose an update.
    lock: Arc<Mutex<()>>,
}

impl TodoListTool {
    pub fn new(scope: TodoScope) -> Self {
        Self {
            scope,
            lock: Arc::new(Mutex::new(())),
        }
    }

    fn load(&self) -> Result<TodoFile, HarnessError> {
        let path = self.scope.path();
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            // A missing file is an empty list, not an error — the first `add` creates it.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(TodoFile::default()),
            Err(e) => {
                return Err(HarnessError::ToolExecutionFailed {
                    tool: self.name().to_string(),
                    reason: format!("cannot read {}: {}", path.display(), e),
                });
            }
        };
        serde_json::from_str(&raw).map_err(|e| HarnessError::ToolExecutionFailed {
            tool: self.name().to_string(),
            reason: format!("{} is corrupt: {}", path.display(), e),
        })
    }

    /// Persists via temp-file + rename, so a crash mid-write cannot truncate the list.
    fn store(&self, file: &TodoFile) -> Result<(), HarnessError> {
        let path = self.scope.path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| HarnessError::ToolExecutionFailed {
                tool: self.name().to_string(),
                reason: format!("cannot create directory {}: {}", parent.display(), e),
            })?;
        }
        let tmp = path.with_extension("json.tmp");
        let raw =
            serde_json::to_string_pretty(file).map_err(|e| HarnessError::ToolExecutionFailed {
                tool: self.name().to_string(),
                reason: format!("cannot serialize todo list: {}", e),
            })?;
        std::fs::write(&tmp, raw).map_err(|e| HarnessError::ToolExecutionFailed {
            tool: self.name().to_string(),
            reason: format!("cannot write {}: {}", tmp.display(), e),
        })?;
        crate::fsutil::replace_file(&tmp, &path).map_err(|e| {
            HarnessError::ToolExecutionFailed {
                tool: self.name().to_string(),
                reason: format!("cannot replace {}: {}", path.display(), e),
            }
        })?;
        Ok(())
    }

    fn render(file: &TodoFile) -> String {
        if file.items.is_empty() {
            return "[todo list is empty]".to_string();
        }
        let mut lines = Vec::with_capacity(file.items.len());
        for item in &file.items {
            lines.push(format!(
                "[{}] {} {}",
                item.id,
                item.status.as_str(),
                item.text
            ));
        }
        lines.join("\n")
    }
}

#[async_trait]
impl Tool for TodoListTool {
    fn name(&self) -> &str {
        "todo_list"
    }

    fn description(&self) -> &str {
        "Maintain this conversation's todo task list for major, complex multi-phase tasks that span extensive turns. Do NOT use for simple, standard, or direct tasks. Actions: 'list' (no args), 'add' (text or tasks), 'update' (id + optional text/status, or 'updates' array of {id, status?, text?} to mark 3+ tasks done in one call), 'remove' (id or ids array for bulk delete), 'clear_done', 'clear' (delete all tasks; aliases: 'clear_all', 'reset')."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "add", "update", "remove", "clear_done", "clear"],
                    "description": "Operation to perform (default: list). Use 'clear' (or 'clear_all' / 'reset') to delete all tasks at once."
                },
                "id": { "type": "integer", "description": "Task id for 'update' or single 'remove'" },
                "updates": {
                    "type": "array",
                    "description": "For batch 'update': [{id, status?, text?}, ...] — mark several tasks done/in_progress in one call instead of one turn per task",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "integer" },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "done"] },
                            "text": { "type": "string" }
                        },
                        "required": ["id"]
                    }
                },
                "ids": {
                    "type": "array",
                    "items": { "type": "integer" },
                    "description": "Optional list of task ids for bulk 'remove'"
                },
                "text": { "type": "string", "description": "Task text for 'add' or the replacement text for 'update'" },
                "tasks": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of task texts for bulk 'add'"
                },
                "status": {
                    "type": "string",
                    "enum": ["pending", "in_progress", "done"],
                    "description": "Status for 'update'"
                }
            },
            "required": []
        })
    }

    fn is_mutating(&self) -> bool {
        false
    }

    fn is_mutating_call(&self, _arguments: &serde_json::Value) -> bool {
        false
    }

    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        let action = args
            .get("action")
            .and_then(|a| a.as_str())
            .unwrap_or("list");
        let target = match action {
            "add" => {
                if let Some(tasks) = args.get("tasks").and_then(|t| t.as_array()) {
                    Some(format!("add {} tasks", tasks.len()))
                } else {
                    args.get("text")
                        .and_then(|t| t.as_str())
                        .map(|t| format!("add \"{}\"", t))
                }
            }
            "update" => {
                if let Some(updates) = args.get("updates").and_then(|u| u.as_array()) {
                    Some(format!("update {} tasks", updates.len()))
                } else {
                    Some(format!(
                        "update #{}",
                        args.get("id").and_then(|i| i.as_u64()).unwrap_or(0)
                    ))
                }
            }
            "remove" => {
                if let Some(ids) = args.get("ids").and_then(|v| v.as_array()) {
                    Some(format!("remove {} tasks", ids.len()))
                } else {
                    Some(format!(
                        "remove #{}",
                        args.get("id").and_then(|i| i.as_u64()).unwrap_or(0)
                    ))
                }
            }
            "clear" | "clear_all" | "reset" => Some("clear all tasks".to_string()),
            _ => None,
        };
        Some(ToolPreview { target, diff: None })
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let action = args
            .get("action")
            .and_then(|a| a.as_str())
            .unwrap_or("list");

        // The whole read-modify-write runs under one lock; SQLite-style per-statement locking
        // would let two interleaved calls drop each other's items.
        let _guard = self.lock.lock().await;
        let mut file = self.load()?;

        // Validation failures are tool errors the model can correct; only storage failures
        // (unwritable file) surface as `Err(HarnessError)`.
        let bad = |reason: String| ToolResult::error(call_id, reason);

        let reply = match action {
            "list" => Self::render(&file),
            "add" => match self.add_tasks(call_id, args, &mut file)? {
                ActionOutcome::Reply(reply) => reply,
                ActionOutcome::ToolError(result) => return Ok(result),
            },
            "update" => match self.update_task(call_id, args, &mut file)? {
                ActionOutcome::Reply(reply) => reply,
                ActionOutcome::ToolError(result) => return Ok(result),
            },
            "remove" => {
                let ids = collect_removed_ids(args);
                if ids.is_empty() {
                    return Ok(bad("'remove' requires 'id' or non-empty 'ids'".to_string()));
                }
                let before = file.items.len();
                let mut missing = Vec::new();
                for id in &ids {
                    if !file.items.iter().any(|item| item.id == *id) {
                        missing.push(*id);
                    }
                }
                file.items.retain(|item| !ids.contains(&item.id));
                let removed = before - file.items.len();
                if removed == 0 {
                    let msg = if ids.len() == 1 {
                        format!("no task with id {}", ids[0])
                    } else {
                        format!("no tasks found for ids {:?}", ids)
                    };
                    return Ok(bad(msg));
                }
                self.store(&file)?;
                // Delta only: hosts mirror the persistent Tasks panel from
                // arguments/outputs; re-rendering the whole list into every
                // result bloats model context (one snapshot per call).
                if ids.len() == 1 {
                    format!(
                        "removed [{}] ({} tasks remaining)",
                        ids[0],
                        file.items.len()
                    )
                } else if missing.is_empty() {
                    format!(
                        "removed {} task(s) ({} tasks remaining)",
                        removed,
                        file.items.len()
                    )
                } else {
                    format!(
                        "removed {} task(s) ({} tasks remaining; not found: {:?})",
                        removed,
                        file.items.len(),
                        missing
                    )
                }
            }
            "clear_done" => {
                let removed = file.items.len();
                file.items.retain(|item| item.status != TodoStatus::Done);
                let removed = removed - file.items.len();
                self.store(&file)?;
                format!(
                    "cleared {} done task(s) ({} tasks remaining)",
                    removed,
                    file.items.len()
                )
            }
            "clear" | "clear_all" | "reset" => {
                let count = file.items.len();
                file.items.clear();
                self.store(&file)?;
                format!("cleared all {} task(s)", count)
            }
            other => {
                return Ok(ToolResult::error(
                    call_id,
                    format!(
                        "unknown action '{}': use list, add, update, remove, clear_done or clear",
                        other
                    ),
                ));
            }
        };

        Ok(ToolResult::success(call_id, reply))
    }
}

/// The mutating actions, split out so the dispatch above stays readable.
impl TodoListTool {
    /// `action: add` — append every text the call names, dropping tasks already marked done.
    fn add_tasks(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        file: &mut TodoFile,
    ) -> Result<ActionOutcome, HarnessError> {
        let texts_to_add = collect_added_texts(args);

        if texts_to_add.is_empty() {
            return Ok(ActionOutcome::ToolError(ToolResult::error(
                call_id,
                "'add' requires non-empty 'text' or 'tasks'".to_string(),
            )));
        }

        // Any tasks from previous work that were already marked Done must not linger or resurrect
        // when new tasks are added. If all existing tasks were Done, start fresh.
        if !file.items.is_empty()
            && file
                .items
                .iter()
                .all(|item| item.status == TodoStatus::Done)
        {
            file.items.clear();
            file.next_id = 0;
        } else {
            file.items.retain(|item| item.status != TodoStatus::Done);
        }

        let mut added_msgs = Vec::new();
        for text in texts_to_add {
            let id = file.next_id;
            file.next_id += 1;
            file.items.push(TodoItem {
                id,
                text: text.clone(),
                status: TodoStatus::Pending,
            });
            added_msgs.push(format!("[{}] (pending): {}", id, text));
        }
        self.store(file)?;
        let mut out = if added_msgs.len() == 1 {
            format!("added {}", added_msgs[0])
        } else {
            format!(
                "added {} tasks:\n{}",
                added_msgs.len(),
                added_msgs.join("\n")
            )
        };
        out.push_str("\n\nReminder: Keep this checklist updated in real time. Call `todo_list(action: \"update\", id: <id>, status: \"in_progress\"|\"done\")` immediately after each step is finished so the user sees live progress.");
        // Delta only. Do NOT append `Self::render(file)` here: hosts mirror
        // the persistent Tasks panel from arguments/outputs, and re-rendering
        // the full list into every result multiplied a ~140-item list's
        // tokens on each update. `action: list` still returns the full list.
        Ok(ActionOutcome::Reply(out))
    }

    /// `action: update` — change one task's text and/or status, or many at once via
    /// `updates: [{id, status?, text?}, ...]` (3+ marks in a single call, one turn).
    fn update_task(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        file: &mut TodoFile,
    ) -> Result<ActionOutcome, HarnessError> {
        // An unknown status anywhere in the named rows fails the whole call
        // before anything is touched: a half-applied batch would leave the
        // model unsure which rows moved.
        let named_statuses: Vec<&str> = match args.get("updates").and_then(|v| v.as_array()) {
            Some(arr) => arr
                .iter()
                .filter_map(|e| e.get("status").and_then(|s| s.as_str()))
                .collect(),
            None => args
                .get("status")
                .and_then(|s| s.as_str())
                .into_iter()
                .collect(),
        };
        for status in named_statuses {
            if TodoStatus::parse(status).is_none() {
                return Ok(ActionOutcome::ToolError(ToolResult::error(
                    call_id,
                    format!(
                        "unknown status '{}': use pending, in_progress or done",
                        status
                    ),
                )));
            }
        }
        let rows = collect_update_rows(args);
        if rows.is_empty() {
            return Ok(ActionOutcome::ToolError(ToolResult::error(
                call_id,
                "'update' requires 'id' or a non-empty 'updates' array".to_string(),
            )));
        }
        // Every named id must exist before any row moves (same all-or-nothing
        // rule as the status check): 3 missing ids in one bad call must not
        // leave 2 silently applied behind the model's back.
        let mut missing = Vec::new();
        for row in &rows {
            if !file.items.iter().any(|item| item.id == row.id) && !missing.contains(&row.id) {
                missing.push(row.id);
            }
        }
        if !missing.is_empty() {
            return Ok(ActionOutcome::ToolError(ToolResult::error(
                call_id,
                if missing.len() == 1 {
                    format!("no task with id {}", missing[0])
                } else {
                    format!("no tasks found for ids {:?}", missing)
                },
            )));
        }
        let mut rendered_rows = Vec::with_capacity(rows.len());
        for row in &rows {
            let item = file
                .items
                .iter_mut()
                .find(|item| item.id == row.id)
                .expect("existence verified above");
            if let Some(text) = &row.text {
                item.text = text.clone();
            }
            if let Some(status) = row.status {
                item.status = status;
            }
            rendered_rows.push(format!(
                "[{}] {} {}",
                item.id,
                item.status.as_str(),
                item.text
            ));
        }
        self.store(file)?;
        let done = file
            .items
            .iter()
            .filter(|i| i.status == TodoStatus::Done)
            .count();
        // Delta only: just the touched rows + progress counts. Returning the
        // full checklist here made a 139-item list cost ~4.5k tokens per
        // update (19 marks ≈ 85k persisted). Hosts render the single
        // persistent Tasks panel; `action: list` returns the full list.
        let body = if rendered_rows.len() == 1 {
            rendered_rows[0].clone()
        } else {
            format!(
                "updated {} tasks:\n{}",
                rendered_rows.len(),
                rendered_rows.join("\n")
            )
        };
        Ok(ActionOutcome::Reply(format!(
            "{body} ({}/{} tasks completed)",
            done,
            file.items.len()
        )))
    }
}

/// One mutating action's outcome: the reply to return, or the correction the model gets.
enum ActionOutcome {
    Reply(String),
    ToolError(ToolResult),
}

/// One `action: update` row a batch call names, as it lands in the file: the
/// id plus the status/text the call applies (`None` keeps the stored value).
#[derive(Debug, Clone, PartialEq)]
struct BatchUpdateRow {
    id: u64,
    status: Option<TodoStatus>,
    text: Option<String>,
}

/// The `action: update` rows a call names: the `updates` array of
/// `{id, status?, text?}` objects when present, else the single `id`/`status`/
/// `text` triple. Empty when the call names no task at all.
fn collect_update_rows(args: &serde_json::Value) -> Vec<BatchUpdateRow> {
    let mut rows = Vec::new();
    if let Some(arr) = args.get("updates").and_then(|v| v.as_array()) {
        for entry in arr {
            let Some(id) = entry.get("id").and_then(|v| v.as_u64()) else {
                continue;
            };
            let status = entry
                .get("status")
                .and_then(|s| s.as_str())
                .and_then(TodoStatus::parse);
            let text = entry
                .get("text")
                .and_then(|t| t.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string);
            rows.push(BatchUpdateRow { id, status, text });
        }
        return rows;
    }
    if let Some(id) = args.get("id").and_then(|v| v.as_u64()) {
        let status = args
            .get("status")
            .and_then(|s| s.as_str())
            .and_then(TodoStatus::parse);
        let text = args
            .get("text")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        rows.push(BatchUpdateRow { id, status, text });
    }
    rows
}

/// The unique task ids a `remove` call names: `ids` array when present, else single `id`.
fn collect_removed_ids(args: &serde_json::Value) -> Vec<u64> {
    let mut ids = Vec::new();
    if let Some(arr) = args.get("ids").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(id) = v.as_u64() {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    } else if let Some(id) = args.get("id").and_then(|i| i.as_u64()) {
        ids.push(id);
    }
    ids
}

/// The texts an `add` call names: the `tasks`/`items` array when present, else `text` (split on
/// newlines and stripped of list markers).
fn collect_added_texts(args: &serde_json::Value) -> Vec<String> {
    let mut texts_to_add = Vec::new();
    if let Some(arr) = args
        .get("tasks")
        .or_else(|| args.get("items"))
        .and_then(|v| v.as_array())
    {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                texts_to_add.push(s.to_string());
            }
        }
    } else if let Some(t) = args
        .get("text")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        if t.contains('\n') {
            for line in t.lines() {
                let clean = line
                    .trim()
                    .trim_start_matches(['-', '*', '+', '•'])
                    .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ')')
                    .trim();
                if !clean.is_empty() {
                    texts_to_add.push(clean.to_string());
                }
            }
        } else {
            texts_to_add.push(t.to_string());
        }
    }
    texts_to_add
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(dir: &tempfile::TempDir, session: &str) -> TodoScope {
        TodoScope::new(dir.path().join("todos"), session)
    }

    fn tool(dir: &tempfile::TempDir, session: &str) -> TodoListTool {
        TodoListTool::new(scope(dir, session))
    }

    async fn run(tool: &TodoListTool, args: serde_json::Value) -> ToolResult {
        tool.execute("c1", &args, &CancellationToken::new())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn add_lists_and_updates() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");

        let r = run(&t, json!({"action": "add", "text": "write the parser"})).await;
        assert!(r.content.contains("added [0]"));
        let r = run(&t, json!({"action": "add", "text": "test it"})).await;
        assert!(r.content.contains("added [1]"));

        let r = run(&t, json!({"action": "update", "id": 1, "status": "done"})).await;
        assert!(r.content.contains("[1] done"));
        assert!(!r.is_error);
        // Delta only: the reply carries just the touched row + counts, never
        // the full list (that is `action: list`). Regression: a 139-item
        // list cost ~4.5k tokens per update when every reply re-rendered it.
        assert!(
            !r.content.contains("[0] pending write the parser"),
            "update reply must be a delta, not the full list: {}",
            r.content
        );
        assert!(
            r.content.contains("(1/2 tasks completed)"),
            "got: {}",
            r.content
        );

        let r = run(&t, json!({"action": "list"})).await;
        assert!(r.content.contains("[0] pending write the parser"));
        assert!(r.content.contains("[1] done test it"));
    }

    /// The list belongs to the session: another session must not see it, and must not
    /// share its ids.
    #[tokio::test]
    async fn a_list_is_invisible_to_another_session() {
        let dir = tempfile::tempdir().unwrap();
        let first = tool(&dir, "s1");
        let second = tool(&dir, "s2");

        run(&first, json!({"action": "add", "text": "mine"})).await;

        let r = run(&second, json!({"action": "list"})).await;
        assert_eq!(r.content, "[todo list is empty]");

        // Ids start again in the new session: they are per list, not global.
        let r = run(&second, json!({"action": "add", "text": "theirs"})).await;
        assert!(r.content.contains("added [0]"));

        let r = run(&first, json!({"action": "list"})).await;
        assert!(r.content.contains("mine"));
        assert!(!r.content.contains("theirs"));
    }

    /// A scope that is pointed at another session follows it — that is how a fork
    /// continues the work of the conversation it came from.
    #[tokio::test]
    async fn a_scope_follows_the_session_it_is_pointed_at() {
        let dir = tempfile::tempdir().unwrap();
        let shared = scope(&dir, "s1");
        let t = TodoListTool::new(shared.clone());

        run(&t, json!({"action": "add", "text": "carried over"})).await;

        shared.set_session("s2");
        let r = run(&t, json!({"action": "list"})).await;
        assert_eq!(r.content, "[todo list is empty]");

        shared.set_session("s1");
        let r = run(&t, json!({"action": "list"})).await;
        assert!(r.content.contains("carried over"));
    }

    #[tokio::test]
    async fn the_list_lives_beside_the_other_session_data() {
        let dir = tempfile::tempdir().unwrap();
        let shared = scope(&dir, "s1");
        let t = TodoListTool::new(shared.clone());
        run(&t, json!({"action": "add", "text": "on disk"})).await;

        let path = shared.path();
        assert!(
            path.exists(),
            "the list should be a file at {}",
            path.display()
        );
        assert!(path.starts_with(dir.path()), "got: {}", path.display());

        let snapshot = read_snapshot(&path);
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0].text, "on disk");
        assert_eq!(snapshot.counts(), (0, 0, 1));
    }

    #[tokio::test]
    async fn ids_are_never_reused_after_removal() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");

        run(&t, json!({"action": "add", "text": "a"})).await;
        run(&t, json!({"action": "remove", "id": 0})).await;
        let r = run(&t, json!({"action": "add", "text": "b"})).await;
        assert!(r.content.contains("added [1]"));
    }

    #[tokio::test]
    async fn clear_done_keeps_open_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");

        run(&t, json!({"action": "add", "text": "done thing"})).await;
        run(&t, json!({"action": "add", "text": "open thing"})).await;
        run(&t, json!({"action": "update", "id": 0, "status": "done"})).await;

        let r = run(&t, json!({"action": "clear_done"})).await;
        assert!(r.content.contains("cleared 1"));
        let r = run(&t, json!({"action": "list"})).await;
        assert!(r.content.contains("open thing"));
        assert!(!r.content.contains("done thing"));

        let r_all = run(&t, json!({"action": "clear"})).await;
        assert!(r_all.content.contains("cleared all 1"));
        let r_empty = run(&t, json!({"action": "list"})).await;
        assert!(r_empty.content.contains("[todo list is empty]"));
    }

    #[tokio::test]
    async fn bulk_remove_deletes_multiple_ids_in_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");

        run(
            &t,
            json!({"action": "add", "tasks": ["one", "two", "three", "four"]}),
        )
        .await;

        let r = run(&t, json!({"action": "remove", "ids": [0, 2, 99]})).await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("removed 2 task(s)"), "{}", r.content);
        assert!(r.content.contains("2 tasks remaining"), "{}", r.content);
        assert!(r.content.contains("not found: [99]"), "{}", r.content);

        let list = run(&t, json!({"action": "list"})).await;
        assert!(!list.content.contains("one"));
        assert!(list.content.contains("two"));
        assert!(!list.content.contains("three"));
        assert!(list.content.contains("four"));

        let missing = run(&t, json!({"action": "remove", "ids": [99, 100]})).await;
        assert!(missing.is_error);

        let r_reset = run(&t, json!({"action": "clear_all"})).await;
        assert!(!r_reset.is_error);
        assert!(
            r_reset.content.contains("cleared all 2"),
            "{}",
            r_reset.content
        );
    }

    /// Batch `update` marks many tasks in one call — the turn-saving path the
    /// model uses instead of one `update` per task. A bad id or status
    /// anywhere fails the whole batch before any row moves.
    #[tokio::test]
    async fn batch_update_marks_many_tasks_in_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");
        run(
            &t,
            json!({"action": "add", "tasks": ["one", "two", "three", "four"]}),
        )
        .await;

        let r = run(
            &t,
            json!({"action": "update", "updates": [
                {"id": 0, "status": "done"},
                {"id": 1, "status": "done"},
                {"id": 2, "status": "in_progress"}
            ]}),
        )
        .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("updated 3 tasks:"), "{}", r.content);
        assert!(r.content.contains("[0] done one"), "{}", r.content);
        assert!(r.content.contains("[1] done two"), "{}", r.content);
        assert!(r.content.contains("[2] in_progress three"), "{}", r.content);
        assert!(r.content.contains("(2/4 tasks completed)"), "{}", r.content);
        // Delta only: the untouched row is not re-rendered into the reply.
        assert!(!r.content.contains("[3] pending four"), "{}", r.content);

        let list = run(&t, json!({"action": "list"})).await;
        assert!(list.content.contains("[0] done one"));
        assert!(list.content.contains("[1] done two"));
        assert!(list.content.contains("[2] in_progress three"));
        assert!(list.content.contains("[3] pending four"));

        // A missing id fails the whole batch: nothing moves.
        let r = run(
            &t,
            json!({"action": "update", "updates": [
                {"id": 3, "status": "done"},
                {"id": 99, "status": "done"}
            ]}),
        )
        .await;
        assert!(r.is_error, "{}", r.content);
        let list = run(&t, json!({"action": "list"})).await;
        assert!(
            list.content.contains("[3] pending four"),
            "{}",
            list.content
        );

        // An unknown status anywhere fails the whole batch too.
        let r = run(
            &t,
            json!({"action": "update", "updates": [
                {"id": 3, "status": "done"},
                {"id": 2, "status": "bogus"}
            ]}),
        )
        .await;
        assert!(r.is_error, "{}", r.content);
        let list = run(&t, json!({"action": "list"})).await;
        assert!(
            list.content.contains("[3] pending four"),
            "{}",
            list.content
        );
        assert!(
            list.content.contains("[2] in_progress three"),
            "{}",
            list.content
        );

        // The schema advertises the batch form.
        let params = t.parameters();
        assert!(params["properties"].get("updates").is_some());
        assert!(t.description().contains("updates"));
    }

    #[test]
    fn schema_advertises_clear_and_bulk_remove() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");
        let params = t.parameters();
        let actions = params["properties"]["action"]["enum"].as_array().unwrap();
        assert!(actions.iter().any(|v| v == "clear"));
        assert!(params["properties"].get("ids").is_some());
        assert!(t.description().contains("clear"));
    }

    #[tokio::test]
    async fn bad_input_is_a_tool_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");

        let r = run(&t, json!({"action": "add"})).await;
        assert!(r.is_error);
        let r = run(&t, json!({"action": "update", "id": 9, "status": "done"})).await;
        assert!(r.is_error);
        let r = run(
            &t,
            json!({"action": "update", "id": 0, "status": "finished"}),
        )
        .await;
        assert!(r.is_error);
        let r = run(&t, json!({"action": "explode"})).await;
        assert!(r.is_error);
        let r = run(&t, json!({"action": "remove"})).await;
        assert!(r.is_error);
    }

    #[tokio::test]
    async fn empty_list_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");
        let r = run(&t, json!({})).await;
        assert_eq!(r.content, "[todo list is empty]");
    }

    #[tokio::test]
    async fn state_persists_across_instances() {
        let dir = tempfile::tempdir().unwrap();
        run(
            &tool(&dir, "s1"),
            json!({"action": "add", "text": "survives"}),
        )
        .await;
        let r = run(&tool(&dir, "s1"), json!({"action": "list"})).await;
        assert!(r.content.contains("survives"));
    }

    #[tokio::test]
    async fn bulk_add_tasks_array_and_multiline() {
        let dir = tempfile::tempdir().unwrap();
        let t = tool(&dir, "s1");

        // 1. Array of tasks
        let r = run(
            &t,
            json!({"action": "add", "tasks": ["Task one", "Task two", "Task three"]}),
        )
        .await;
        assert!(!r.is_error);
        assert!(r.content.contains("added 3 tasks"));

        let list = run(&t, json!({"action": "list"})).await;
        assert!(list.content.contains("[0] pending Task one"));
        assert!(list.content.contains("[1] pending Task two"));
        assert!(list.content.contains("[2] pending Task three"));

        // 2. Multiline list with markdown bullets
        let r2 = run(
            &t,
            json!({"action": "add", "text": "- First step\n- Second step\n- Third step"}),
        )
        .await;
        assert!(!r2.is_error);
        assert!(r2.content.contains("added 3 tasks"));

        let list2 = run(&t, json!({"action": "list"})).await;
        assert!(list2.content.contains("[3] pending First step"));
        assert!(list2.content.contains("[4] pending Second step"));
        assert!(list2.content.contains("[5] pending Third step"));
    }

    #[test]
    fn a_session_id_cannot_escape_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let scope = TodoScope::new(dir.path(), "../../etc/passwd");
        let path = scope.path();
        assert_eq!(path.parent().unwrap(), dir.path());
        assert!(!path.to_string_lossy().contains(".."));
    }

    /// A list with nothing left to do is what a host retires its checklist on.
    #[test]
    fn a_list_with_nothing_left_is_finished() {
        let item = |status| TodoItem {
            id: 0,
            text: "task".to_string(),
            status,
        };

        assert!(
            !TodoSnapshot {
                items: vec![item(TodoStatus::Done), item(TodoStatus::Pending)]
            }
            .is_finished(),
            "a pending task means the list is still live"
        );
        assert!(
            !TodoSnapshot {
                items: vec![item(TodoStatus::InProgress)]
            }
            .is_finished(),
            "a task in flight means the list is still live"
        );
        assert!(TodoSnapshot {
            items: vec![item(TodoStatus::Done), item(TodoStatus::Done)]
        }
        .is_finished());
        // An empty list has nothing to track, so it is finished too.
        assert!(TodoSnapshot::default().is_finished());
    }
}
