//! The todo list, as the composer shows it.
//!
//! The list belongs to the session: the tool keeps one file per conversation, and this
//! module reads that same file back so the user sees the *tasks* — a checklist, with
//! the finished ones ticked — instead of the raw `todo_list` argument dump the model
//! happened to send.
//!
//! Todos render as conversation entries (`todo_list` tool cards), not as a pinned
//! panel above the composer: each call settles into the transcript like any other
//! tool call, carrying the checklist as it stood after the call.

use colored::Colorize;
use harness_core::tools::todo::{read_snapshot, TodoScope, TodoSnapshot, TodoStatus};

use super::ui::ChatUi;

/// The session's list, as it stands right now.
pub fn read_session_snapshot(scope: &TodoScope) -> TodoSnapshot {
    read_snapshot(&scope.path())
}

/// The glyph that carries a task's state.
///
/// The core owns the icons, so the panel and the tool's own output cannot drift
/// apart: a tick for what is finished, a triangle for what is running, an empty
/// circle for what is still open.
pub fn status_icon(status: TodoStatus) -> &'static str {
    status.glyph()
}

/// The icon a `todo_list` call shows in the transcript.
///
/// The call line is one line in a log of tool calls: it says what the call *did*,
/// so the icons differ by action rather than repeating the state glyph.
fn action_icon(action: &str) -> &'static str {
    match action {
        "add" => "○",
        "update" => "▸",
        "remove" => "✖",
        "clear_done" => "⌫",
        _ => "☰",
    }
}

/// Re-read the session's list and redraw the panel.
///
/// The panel is drawn from the file the tool writes, so it shows the list as it
/// stands now rather than as it stood when the turn started.
///
/// A list with nothing left to do retires the panel: a checklist that stays on screen
/// at "3/3 done" is stale chrome the user has to read past. The tasks are not
/// forgotten — the file keeps them, every `todo_list` call stays in the transcript —
/// and the panel comes back the moment the session has open work again.
pub fn refresh_panel(ui: &ChatUi, scope: &TodoScope) {
    let snapshot = read_session_snapshot(scope);
    let finished = snapshot.is_finished();
    let was_visible = ui.has_todo_panel();
    ui.set_todo_panel(if finished {
        None
    } else {
        Some(snapshot.clone())
    });

    // Say why the panel went away, once. A checklist that vanishes silently reads as
    // a bug; a line saying the work is done reads as an ending.
    if finished && !snapshot.items.is_empty() {
        if was_visible {
            let (done, total) = (snapshot.counts().0, snapshot.items.len());
            ui.emit_above(&format!(
                "{} todo list complete ({}/{} done)",
                "✔".green().bold(),
                done,
                total
            ));
        }
        // Purge the completed tasks file from disk so finished tasks do not stay on disk or resurrect!
        let _ = std::fs::remove_file(scope.path());
    }
}

/// Render one `todo_list` call as the task it acts on, rather than as its arguments.
///
/// An `add` names the task it creates; an `update` or a `remove` names the task it
/// touches, which the list itself knows the text of.
pub fn format_call(arguments: &serde_json::Value, scope: &TodoScope) -> String {
    let action = arguments
        .get("action")
        .and_then(|a| a.as_str())
        .unwrap_or("list");

    match action {
        "add" => {
            let texts = added_texts(arguments);
            match texts.split_first() {
                Some((first, rest)) if !rest.is_empty() => {
                    format!("{} {} (+{} more)", action_icon("add"), first, rest.len())
                }
                Some((first, _)) => format!("{} {}", action_icon("add"), first),
                None => format!("{} todo", action_icon("add")),
            }
        }
        "update" => {
            let id = arguments.get("id").and_then(|i| i.as_u64());
            let status = arguments
                .get("status")
                .and_then(|s| s.as_str())
                .and_then(parse_status);
            match id {
                Some(id) => {
                    let known = read_session_snapshot(scope).find(id).cloned();
                    let text = known
                        .as_ref()
                        .map(|item| item.text.clone())
                        .unwrap_or_else(|| "todo".to_string());
                    let status = status.or_else(|| known.as_ref().map(|item| item.status));
                    let status = status.unwrap_or(TodoStatus::Pending);
                    format!("{} #{} {}", status_icon(status), id, text)
                }
                None => format!("{} todo", action_icon("update")),
            }
        }
        "remove" => {
            let id = arguments.get("id").and_then(|i| i.as_u64());
            match id {
                Some(id) => {
                    let text = read_session_snapshot(scope)
                        .find(id)
                        .map(|item| item.text.clone())
                        .unwrap_or_else(|| "todo".to_string());
                    format!("{} #{} {}", action_icon("remove"), id, text)
                }
                None => format!("{} todo", action_icon("remove")),
            }
        }
        "clear_done" => format!("{} cleared done tasks", action_icon("clear_done")),
        _ => {
            let count = read_session_snapshot(scope).items.len();
            format!("{} {} tasks", action_icon("list"), count)
        }
    }
}

/// A `todo_list` result as checklist lines for the classic transcript:
/// `[✓] #1 done task`-style rows, with a `To-Do Tasks - [ ] done/total`
/// header. In-progress rows carry the rotating-bar frame `|` (static here;
/// the TUI animates it). Non-list results pass through trimmed.
pub fn format_result_lines(output: &str) -> Vec<String> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed == "[todo list is empty]" {
        return vec!["[ ] No tasks".to_string()];
    }
    let mut rows: Vec<String> = Vec::new();
    let mut done = 0usize;
    let mut total = 0usize;
    for line in trimmed.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix('[') else {
            rows.clear();
            break;
        };
        let Some((id_str, rest)) = rest.split_once(']') else {
            rows.clear();
            break;
        };
        let Ok(id) = id_str.trim().parse::<u64>() else {
            rows.clear();
            break;
        };
        let rest = rest.trim_start();
        let (status, text) = if let Some(t) = rest.strip_prefix("in_progress") {
            (TodoStatus::InProgress, t.trim_start())
        } else if let Some(t) = rest.strip_prefix("pending") {
            (TodoStatus::Pending, t.trim_start())
        } else if let Some(t) = rest.strip_prefix("done") {
            (TodoStatus::Done, t.trim_start())
        } else {
            rows.clear();
            break;
        };
        total += 1;
        if status == TodoStatus::Done {
            done += 1;
        }
        let mark = match status {
            TodoStatus::Done => "[✓]",
            TodoStatus::InProgress => " | ",
            TodoStatus::Pending => "[ ]",
        };
        rows.push(format!("{mark} #{id} {text}"));
    }
    if rows.is_empty() || total == 0 {
        return trimmed.lines().map(|l| l.to_string()).collect();
    }
    let mut out = vec![format!("To-Do Tasks - [ ] {done}/{total} done")];
    out.extend(rows);
    out
}

/// The task texts an `add` call carries, whether they came as a list or as one string.
fn added_texts(arguments: &serde_json::Value) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(items) = arguments.get("tasks").and_then(|t| t.as_array()) {
        for item in items {
            if let Some(text) = item.as_str().map(str::trim).filter(|t| !t.is_empty()) {
                texts.push(text.to_string());
            }
        }
    } else if let Some(text) = arguments
        .get("text")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        texts.push(text.to_string());
    }
    texts
}

/// The status names the tool accepts.
fn parse_status(value: &str) -> Option<TodoStatus> {
    match value.trim().to_lowercase().as_str() {
        "pending" | "todo" | "open" => Some(TodoStatus::Pending),
        "in_progress" | "in-progress" | "inprogress" | "doing" | "working" => {
            Some(TodoStatus::InProgress)
        }
        "done" | "completed" | "complete" | "finished" | "closed" => Some(TodoStatus::Done),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scope_with(_unused: serde_json::Value) -> (tempfile::TempDir, TodoScope) {
        let dir = tempfile::tempdir().unwrap();
        let scope = TodoScope::new(dir.path().join("todos"), "s1");
        let file = json!({
            "next_id": 3,
            "items": [
                { "id": 0, "text": "write the parser", "status": "pending" },
                { "id": 1, "text": "test it", "status": "done" },
                { "id": 2, "text": "ship it", "status": "in_progress" }
            ]
        });
        std::fs::create_dir_all(dir.path().join("todos")).unwrap();
        std::fs::write(scope.path(), serde_json::to_string_pretty(&file).unwrap()).unwrap();
        (dir, scope)
    }

    #[test]
    fn result_lines_show_every_task_with_its_check() {
        let output = "[0] pending write the parser\n[1] done test it\n[2] in_progress ship it";
        let lines = format_result_lines(output);
        let text = lines.join("\n");
        assert!(text.contains("To-Do Tasks - [ ] 1/3 done"), "got: {}", text);
        assert!(text.contains("[ ] #0 write the parser"), "got: {}", text);
        assert!(text.contains("[✓] #1 test it"), "got: {}", text);
        assert!(text.contains(" |  #2 ship it"), "got: {}", text);
    }

    #[test]
    fn an_empty_result_has_no_tasks_line() {
        assert_eq!(
            format_result_lines("[todo list is empty]"),
            vec!["[ ] No tasks"]
        );
        assert!(format_result_lines("").is_empty());
    }

    #[test]
    fn an_add_call_names_the_task_it_creates() {
        let dir = tempfile::tempdir().unwrap();
        let scope = TodoScope::new(dir.path().join("todos"), "s1");
        let line = format_call(
            &json!({ "action": "add", "text": "write the parser" }),
            &scope,
        );
        assert_eq!(line, "○ write the parser");

        let many = format_call(
            &json!({ "action": "add", "tasks": ["one", "two", "three"] }),
            &scope,
        );
        assert_eq!(many, "○ one (+2 more)");
    }

    #[test]
    fn an_update_call_shows_the_new_state_and_the_task_text() {
        let (_dir, scope) = scope_with(json!({}));
        let line = format_call(
            &json!({ "action": "update", "id": 1, "status": "done" }),
            &scope,
        );
        assert_eq!(line, "✔ #1 test it");
    }

    #[test]
    fn a_remove_call_shows_the_task_it_removes() {
        let (_dir, scope) = scope_with(json!({}));
        let line = format_call(&json!({ "action": "remove", "id": 1 }), &scope);
        assert_eq!(line, "✖ #1 test it");
    }

    #[test]
    fn a_list_call_counts_the_tasks() {
        let (_dir, scope) = scope_with(json!({}));
        let line = format_call(&json!({ "action": "list" }), &scope);
        assert!(line.contains("3 tasks"), "got: {}", line);
    }

    /// Two sessions must not see each other's list.
    #[test]
    fn each_session_sees_only_its_own_list() {
        let dir = tempfile::tempdir().unwrap();
        let first = TodoScope::new(dir.path().join("todos"), "s1");
        let second = TodoScope::new(dir.path().join("todos"), "s2");
        std::fs::create_dir_all(dir.path().join("todos")).unwrap();
        std::fs::write(
            first.path(),
            serde_json::to_string_pretty(&json!({
                "next_id": 1,
                "items": [{ "id": 0, "text": "mine", "status": "pending" }]
            }))
            .unwrap(),
        )
        .unwrap();

        assert_eq!(read_session_snapshot(&first).items.len(), 1);
        assert_eq!(read_session_snapshot(&second).items.len(), 0);
    }

    /// Write a list of `(text, status)` tasks to the session's file.
    fn write_list(scope: &TodoScope, tasks: &[(&str, &str)]) {
        let items: Vec<serde_json::Value> = tasks
            .iter()
            .enumerate()
            .map(|(id, (text, status))| json!({ "id": id, "text": text, "status": status }))
            .collect();
        std::fs::create_dir_all(scope.path().parent().unwrap()).unwrap();
        std::fs::write(
            scope.path(),
            serde_json::to_string_pretty(&json!({
                "next_id": tasks.len(),
                "items": items,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    /// A finished list drops its snapshot (no pinned panel to retire);
    /// open work tracks again. Display lives in the `todo_list` cards.
    #[test]
    fn a_finished_list_drops_the_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let scope = TodoScope::new(dir.path().join("todos"), "s1");
        let ui = ChatUi::new(false);

        write_list(&scope, &[("one", "done"), ("two", "done")]);
        refresh_panel(&ui, &scope);
        assert!(!ui.has_todo_panel(), "an all-done list has no snapshot");
        assert!(ui.todo_panel_rows(80).is_empty());

        write_list(&scope, &[("one", "done"), ("two", "pending")]);
        refresh_panel(&ui, &scope);
        assert!(ui.has_todo_panel(), "open work tracks again");
        assert!(
            ui.todo_panel_rows(80).is_empty(),
            "todos are conversation cards now, never a pinned panel"
        );

        write_list(&scope, &[]);
        refresh_panel(&ui, &scope);
        assert!(!ui.has_todo_panel());
    }
}
