//! Human-readable display formatters for structured tool outputs.
//!
//! Raw JSON payloads and model-facing instructions (e.g. "Use process(action='wait'...)") belong
//! in the transcript sent to the model — not in front of the user. Every function here runs purely
//! in the presentation layer, leaving stored messages and model tool results untouched.

use serde_json::Value;

/// Maximum rows emitted when rendering a structured JSON array for display.
const MAX_DISPLAY_ITEMS: usize = 30;

/// Maximum characters kept for a single free-text value in a summary row.
const MAX_VALUE_CHARS: usize = 120;

/// Length used when shortening Git commit SHAs for display.
const SHORT_SHA_LEN: usize = 7;

/// File-reading / code-editing tools whose output is literal file text and must never be rewritten.
fn is_literal_file_tool(tool_name: Option<&str>) -> bool {
    matches!(
        tool_name,
        Some(
            "read_file"
                | "read"
                | "cat"
                | "view"
                | "write_file"
                | "write"
                | "patch"
                | "multi_patch"
        )
    )
}

/// Convert a structured JSON tool output into direct, human-readable lines when recognizable.
/// Returns `None` for plain text, file reads, or shapes better shown verbatim.
pub(crate) fn format_human_output(tool_name: Option<&str>, raw: &str) -> Option<String> {
    if is_literal_file_tool(tool_name) {
        return None;
    }
    let trimmed = raw.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }

    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return format_value(tool_name, &val);
    }

    // Truncated JSON arrays (e.g. `gh run list --json ... | head -40` cut mid-object): salvage
    // complete leading objects so the user still gets clean rows instead of raw JSON fragments.
    if trimmed.starts_with('[') {
        let (items, truncated) = salvage_json_array_objects(trimmed);
        if !items.is_empty() {
            let mut rendered = format_array(&items)?;
            if truncated {
                rendered.push_str("\n(output truncated)");
            }
            return Some(rendered);
        }
    }

    None
}

/// Single-line human-readable summary for structured JSON tool results.
pub(crate) fn format_human_summary(tool_name: Option<&str>, raw: &str) -> Option<String> {
    if is_literal_file_tool(tool_name) {
        return None;
    }
    let trimmed = raw.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }

    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return summarize_value(tool_name, &val);
    }

    if trimmed.starts_with('[') {
        let (items, _) = salvage_json_array_objects(trimmed);
        if !items.is_empty() {
            return Some(format!("{} items", items.len()));
        }
    }

    None
}

fn format_value(tool_name: Option<&str>, val: &Value) -> Option<String> {
    if let Some(arr) = val.as_array() {
        return format_array(arr);
    }
    let obj = val.as_object()?;

    if let Some(mem) = format_memory_search_display(val) {
        return Some(mem);
    }
    if let Some(job) = format_job_object(obj) {
        return Some(job);
    }
    if let Some(lsp) = format_lsp_object(obj) {
        return Some(lsp);
    }
    if let Some(note) = format_note_object(obj) {
        return Some(note);
    }
    if let Some(saved_mem) = format_saved_memory_object(obj) {
        return Some(saved_mem);
    }
    if let Some(delegate) = format_delegate_object(tool_name, obj) {
        return Some(delegate);
    }
    if let Some(kv) = format_compact_object(obj) {
        return Some(kv);
    }
    None
}

fn summarize_value(tool_name: Option<&str>, val: &Value) -> Option<String> {
    if let Some(arr) = val.as_array() {
        if arr.is_empty() {
            return Some("0 items".to_string());
        }
        if arr.iter().all(|v| v.get("job_id").is_some()) {
            let running = arr
                .iter()
                .filter(|v| v.get("status").and_then(Value::as_str) == Some("running"))
                .count();
            return Some(if running > 0 {
                format!("{} job(s) ({running} running)", arr.len())
            } else {
                format!("{} job(s)", arr.len())
            });
        }
        return Some(format!("{} item(s)", arr.len()));
    }
    let obj = val.as_object()?;

    if let Some(job_id) = obj.get("job_id").and_then(Value::as_str) {
        let status = obj
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("running");
        let is_daemon = obj
            .get("is_daemon")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        return Some(format_job_status_line(job_id, status, is_daemon, obj));
    }

    if let Some(diags) = obj.get("diagnostics").and_then(Value::as_array) {
        let src = obj.get("source").and_then(Value::as_str).unwrap_or("lsp");
        return Some(format!("{} diagnostic(s) ({src})", diags.len()));
    }
    if let Some(syms) = obj.get("symbols").and_then(Value::as_array) {
        let src = obj.get("source").and_then(Value::as_str).unwrap_or("lsp");
        return Some(format!("{} symbol(s) ({src})", syms.len()));
    }
    if let Some(locs) = obj.get("locations").and_then(Value::as_array) {
        return Some(format!("{} location(s)", locs.len()));
    }
    if let Some(title) = obj.get("title").and_then(Value::as_str) {
        let id_suffix = obj
            .get("id")
            .and_then(Value::as_str)
            .map(|id| format!(" ({id})"))
            .unwrap_or_default();
        return Some(format!("Note \"{title}\" saved{id_suffix}"));
    }
    if let Some(status_str) = obj.get("status").and_then(Value::as_str) {
        if status_str == "updated" || status_str == "saved" {
            let mem_id = obj
                .get("new_memory_id")
                .or_else(|| obj.get("memory_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let object = obj.get("object").and_then(Value::as_str).unwrap_or("");
            let obj_str = if !object.is_empty() {
                format!(": \"{}\"", clip(object, 40))
            } else {
                String::new()
            };
            return Some(format!("Memory \"{mem_id}\" {status_str}{obj_str}"));
        }
    }
    if obj.contains_key("results") || obj.contains_key("notes") {
        let mems = obj
            .get("results")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let notes = obj
            .get("notes")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        return Some(match (mems > 0, notes > 0) {
            (true, true) => format!("{mems} memories, {notes} notes found"),
            (true, false) => format!("{mems} memory match(es)"),
            (false, true) => format!("{notes} note(s) found"),
            (false, false) => "0 matches found".to_string(),
        });
    }
    if matches!(tool_name, Some("delegate_task" | "subagent")) {
        if let Some(status) = obj.get("status").and_then(Value::as_str) {
            let id = obj
                .get("id")
                .or_else(|| obj.get("task_id"))
                .and_then(Value::as_str)
                .unwrap_or("subagent");
            return Some(format!("{id} · {status}"));
        }
    }
    None
}

pub(crate) fn format_memory_search_display(val: &Value) -> Option<String> {
    let results = val.get("results").and_then(Value::as_array);
    let notes = val.get("notes").and_then(Value::as_array);
    if results.is_none() && notes.is_none() {
        return None;
    }
    let mut lines = Vec::new();
    if let Some(recs) = results {
        for r in recs {
            let subj = r.get("subject").and_then(Value::as_str).unwrap_or("");
            let obj = r.get("object").and_then(Value::as_str).unwrap_or("");
            if !subj.is_empty() && !obj.is_empty() {
                lines.push(format!("• [Memory] {subj}: {obj}"));
            } else if let Some(txt) = r.get("text").and_then(Value::as_str) {
                let first = txt.lines().next().unwrap_or(txt);
                lines.push(format!("• [Memory] {first}"));
            }
        }
    }
    if let Some(note_arr) = notes {
        for n in note_arr {
            let title = n.get("title").and_then(Value::as_str).unwrap_or("Untitled");
            let summary = n
                .get("summary_pointer")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !summary.is_empty() && summary != title {
                lines.push(format!("• [Note] \"{title}\" — {summary}"));
            } else {
                lines.push(format!("• [Note] \"{title}\""));
            }
        }
    }
    if lines.is_empty() {
        let q = val.get("query").and_then(Value::as_str).unwrap_or("");
        if !q.is_empty() {
            lines.push(format!("No memories or notes found for \"{q}\"."));
        } else {
            lines.push("0 memories or notes found.".to_string());
        }
    }
    Some(lines.join("\n"))
}

fn format_job_status_line(
    job_id: &str,
    status: &str,
    is_daemon: bool,
    obj: &serde_json::Map<String, Value>,
) -> String {
    let label = match status {
        "running" if is_daemon => "Daemon running in background",
        "running" => "Running in background",
        "queued" => "Queued in background",
        "completed" | "finished" | "done" | "exited" => {
            if let Some(code) = obj.get("exit_code").and_then(Value::as_i64) {
                if code == 0 {
                    return format!("Done · {job_id} (exit 0)");
                }
                return format!("Failed · {job_id} (exit {code})");
            }
            "Done"
        }
        "failed" | "error" => "Failed",
        "killed" | "stopped" | "cancelled" => "Stopped",
        other => other,
    };
    format!("{label} · {job_id}")
}

fn format_job_object(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let job_id = obj.get("job_id").and_then(Value::as_str)?;
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("running");
    let is_daemon = obj
        .get("is_daemon")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut lines = vec![format_job_status_line(job_id, status, is_daemon, obj)];

    if let Some(tail) = obj
        .get("output")
        .or_else(|| obj.get("tail"))
        .and_then(Value::as_str)
    {
        let clean = tail.trim();
        if !clean.is_empty() {
            lines.push(clean.to_string());
        }
    }
    Some(lines.join("\n"))
}

fn format_note_object(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let title = obj.get("title").and_then(Value::as_str)?;
    if !obj.contains_key("summary_pointer") && !obj.contains_key("id") {
        return None;
    }
    let id_suffix = obj
        .get("id")
        .and_then(Value::as_str)
        .map(|id| format!(" ({id})"))
        .unwrap_or_default();
    Some(format!("Note \"{title}\" saved{id_suffix}"))
}

fn format_saved_memory_object(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let status = obj.get("status").and_then(Value::as_str)?;
    if status != "updated" && status != "saved" {
        return None;
    }
    if !(obj.contains_key("memory_id") || obj.contains_key("new_memory_id")) {
        return None;
    }
    let mem_id = obj
        .get("new_memory_id")
        .or_else(|| obj.get("memory_id"))
        .and_then(Value::as_str)
        .unwrap_or("memory");
    let object = obj.get("object").and_then(Value::as_str).unwrap_or("");
    if object.is_empty() {
        Some(format!("Memory \"{mem_id}\" {status}"))
    } else {
        Some(format!(
            "Memory \"{mem_id}\" {status}: \"{}\"",
            clip(object, 80)
        ))
    }
}

fn format_lsp_object(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let source = obj.get("source").and_then(Value::as_str);
    if let Some(diags) = obj.get("diagnostics").and_then(Value::as_array) {
        if diags.is_empty() {
            let label = source.unwrap_or("lsp");
            return Some(format!("No diagnostics ({label})"));
        }
        let mut lines = Vec::new();
        for d in diags.iter().take(MAX_DISPLAY_ITEMS) {
            let line = d.get("line").and_then(Value::as_u64).unwrap_or(0);
            let col = d.get("character").and_then(Value::as_u64).unwrap_or(0);
            let sev = d.get("severity").and_then(Value::as_str).unwrap_or("info");
            let msg = d.get("message").and_then(Value::as_str).unwrap_or("");
            let code = d
                .get("code")
                .and_then(Value::as_str)
                .map(|c| format!(" [{c}]"))
                .unwrap_or_default();
            lines.push(format!("{line}:{col} · {sev} · {msg}{code}"));
        }
        if diags.len() > MAX_DISPLAY_ITEMS {
            lines.push(format!("(+{} more)", diags.len() - MAX_DISPLAY_ITEMS));
        }
        return Some(lines.join("\n"));
    }
    if let Some(syms) = obj.get("symbols").and_then(Value::as_array) {
        if syms.is_empty() {
            return Some("No symbols found".to_string());
        }
        let mut lines = Vec::new();
        for s in syms.iter().take(MAX_DISPLAY_ITEMS) {
            let name = s.get("name").and_then(Value::as_str).unwrap_or("?");
            let kind = s.get("kind").and_then(Value::as_str).unwrap_or("symbol");
            let line = s.get("line").and_then(Value::as_u64);
            match line {
                Some(l) => lines.push(format!("• {kind} {name} (L{l})")),
                None => lines.push(format!("• {kind} {name}")),
            }
        }
        if syms.len() > MAX_DISPLAY_ITEMS {
            lines.push(format!("(+{} more)", syms.len() - MAX_DISPLAY_ITEMS));
        }
        return Some(lines.join("\n"));
    }
    if let Some(locs) = obj.get("locations").and_then(Value::as_array) {
        if locs.is_empty() {
            return Some("No locations found".to_string());
        }
        let mut lines = Vec::new();
        for l in locs.iter().take(MAX_DISPLAY_ITEMS) {
            let path = l.get("path").and_then(Value::as_str).unwrap_or("?");
            let line = l.get("line").and_then(Value::as_u64).unwrap_or(0);
            let col = l.get("character").and_then(Value::as_u64).unwrap_or(0);
            let preview = l
                .get("preview")
                .and_then(Value::as_str)
                .map(|p| format!(" — {}", clip(p, 80)))
                .unwrap_or_default();
            lines.push(format!("• {path}:{line}:{col}{preview}"));
        }
        if locs.len() > MAX_DISPLAY_ITEMS {
            lines.push(format!("(+{} more)", locs.len() - MAX_DISPLAY_ITEMS));
        }
        return Some(lines.join("\n"));
    }
    None
}

fn format_delegate_object(
    tool_name: Option<&str>,
    obj: &serde_json::Map<String, Value>,
) -> Option<String> {
    if !matches!(tool_name, Some("delegate_task" | "subagent")) {
        return None;
    }
    let id = obj
        .get("id")
        .or_else(|| obj.get("task_id"))
        .and_then(Value::as_str)?;
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("running");
    let mut lines = vec![format!("Subagent {id} · {status}")];
    if let Some(goal) = obj
        .get("goal")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        lines.push(clip(goal, MAX_VALUE_CHARS));
    }
    if let Some(reply) = obj
        .get("result")
        .or_else(|| obj.get("summary"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        lines.push(reply.trim().to_string());
    }
    Some(lines.join("\n"))
}

fn format_array(items: &[Value]) -> Option<String> {
    if items.is_empty() {
        return Some("(none)".to_string());
    }
    // Only reformat arrays of objects; leave plain string/number arrays compact.
    if !items.iter().all(Value::is_object) {
        return None;
    }

    let mut lines = Vec::new();
    for item in items.iter().take(MAX_DISPLAY_ITEMS) {
        let Some(obj) = item.as_object() else {
            continue;
        };
        lines.push(format_array_row(obj));
    }
    if items.len() > MAX_DISPLAY_ITEMS {
        lines.push(format!("(+{} more)", items.len() - MAX_DISPLAY_ITEMS));
    }
    Some(lines.join("\n"))
}

fn format_array_row(obj: &serde_json::Map<String, Value>) -> String {
    // Background job list rows (`process(action="list")`).
    if let Some(job_id) = obj.get("job_id").and_then(Value::as_str) {
        let status = obj
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let cmd = obj
            .get("command")
            .and_then(Value::as_str)
            .map(strip_rtk_prefix)
            .map(|c| format!(" · {}", clip(c, 70)))
            .unwrap_or_default();
        return format!("• {job_id} · {status}{cmd}");
    }

    let id = first_scalar(obj, &["number", "databaseId", "id", "run_id", "key"]);
    let status = first_scalar(obj, &["conclusion", "status", "state", "phase"]);
    let title = first_scalar(
        obj,
        &[
            "displayTitle",
            "title",
            "name",
            "subject",
            "summary",
            "message",
        ],
    );
    let sha = first_scalar(obj, &["headSha", "sha", "commit"]).map(|s| shorten_sha(&s));
    let extra = first_scalar(obj, &["headBranch", "headRefName", "branch"]);

    let mut parts = Vec::new();
    if let Some(i) = id {
        parts.push(i);
    }
    if let Some(st) = status {
        parts.push(st);
    }
    if let Some(t) = title {
        parts.push(clip(&t, MAX_VALUE_CHARS));
    }
    if parts.is_empty() {
        // Generic fallback: show up to 3 concise scalar fields without JSON braces.
        for (k, v) in obj.iter().take(3) {
            if let Some(s) = scalar_to_string(v) {
                parts.push(format!("{k}: {}", clip(&s, 60)));
            }
        }
        return format!("• {}", parts.join(" · "));
    }

    let mut line = format!("• {}", parts.join(" · "));
    let mut tags = Vec::new();
    if let Some(b) = extra {
        tags.push(b);
    }
    if let Some(h) = sha {
        tags.push(h);
    }
    if !tags.is_empty() {
        line.push_str(&format!(" ({})", tags.join(" ")));
    }
    line
}

fn format_compact_object(obj: &serde_json::Map<String, Value>) -> Option<String> {
    if obj.is_empty() {
        return None;
    }
    // Avoid flattening deeply nested JSON configs/manifests.
    if obj.values().any(|v| v.is_object() || v.is_array()) {
        return None;
    }
    let mut lines = Vec::new();
    for (k, v) in obj {
        // Drop model-facing instruction prose and redundant fields already in the card header.
        if k == "command" || k == "log_path" || k == "already_delivered" {
            continue;
        }
        let Some(s) = scalar_to_string(v) else {
            continue;
        };
        if s.trim().is_empty() || is_model_instruction(&s) {
            continue;
        }
        lines.push(format!("{k}: {}", clip(&s, MAX_VALUE_CHARS)));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn is_model_instruction(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("end your turn to be notified")
        || lower.contains("use process(action=")
        || lower.contains("use delegate_task(action=")
        || lower.contains("output already delivered once")
}

fn strip_rtk_prefix(cmd: &str) -> &str {
    let trimmed = cmd.trim();
    trimmed.strip_prefix("rtk ").unwrap_or(trimmed)
}

fn first_scalar(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(s) = scalar_to_string(v) {
                if !s.trim().is_empty() {
                    return Some(s);
                }
            }
        }
    }
    None
}

fn scalar_to_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn shorten_sha(sha: &str) -> String {
    let s = sha.trim();
    if s.len() > SHORT_SHA_LEN && s.chars().all(|c| c.is_ascii_hexdigit()) {
        s[..SHORT_SHA_LEN].to_string()
    } else {
        s.to_string()
    }
}

fn clip(s: &str, max_chars: usize) -> String {
    let single_line = s.lines().next().unwrap_or(s).trim();
    if single_line.chars().count() <= max_chars {
        single_line.to_string()
    } else {
        let mut out: String = single_line
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        out.push('…');
        out
    }
}

/// Salvage complete top-level JSON objects from a truncated JSON array (`[{...},{...`),
/// returning `(parsed_objects, was_truncated)`.
fn salvage_json_array_objects(raw: &str) -> (Vec<Value>, bool) {
    let mut items = Vec::new();
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    let mut i = 0;
    while i < chars.len() && chars[i].1.is_whitespace() {
        i += 1;
    }
    if i >= chars.len() || chars[i].1 != '[' {
        return (items, false);
    }
    i += 1;

    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut obj_start: Option<usize> = None;

    while i < chars.len() {
        let (byte_idx, c) = chars[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    obj_start = Some(byte_idx);
                }
                depth += 1;
            }
            '}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(start) = obj_start.take() {
                            let end = byte_idx + c.len_utf8();
                            if let Ok(val) = serde_json::from_str::<Value>(&raw[start..end]) {
                                items.push(val);
                            }
                        }
                    }
                }
            }
            ']' if depth == 0 => return (items, false),
            _ => {}
        }
        i += 1;
    }

    (items, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_background_job_json_without_model_instructions_or_rtk_command() {
        let raw = r#"{
            "command": "rtk gh run watch 52080657002 --exit-status --interval 30; echo \"WATCH_EXIT:$?\"",
            "is_daemon": false,
            "job_id": "job_00001f",
            "message": "Task running in background. Use process(action='wait'|'poll'|'send_input'|'kill', job_id='job_00001f') or end your turn to be notified on completion.",
            "status": "running"
        }"#;
        let out = format_human_output(Some("terminal"), raw).unwrap();
        assert_eq!(out, "Running in background · job_00001f");
        assert!(!out.contains("rtk "));
        assert!(!out.contains("Use process("));
    }

    #[test]
    fn formats_truncated_gh_run_list_json_array() {
        let raw = r#"[{"databaseId":52080657002,"displayTitle":"WIP: pending changes before CI build (122 files)","headSha":"dfd225b1ee41b6276fc2b40c624e41a329e1bac8","status":"in_progress"},{"databaseId":51900473841,"displayTitle":"Repair clipped lines in ChildRunTest","headSha":"302a9a2275cb35286687512143a57bcb05f68514","status":"completed"},{"databaseI"#;
        let out = format_human_output(Some("terminal"), raw).unwrap();
        assert!(out.contains("• 52080657002 · in_progress · WIP: pending changes before CI build (122 files) (dfd225b)"), "{out}");
        assert!(
            out.contains(
                "• 51900473841 · completed · Repair clipped lines in ChildRunTest (302a9a2)"
            ),
            "{out}"
        );
        assert!(out.contains("(output truncated)"), "{out}");
        assert!(!out.contains("databaseId"), "{out}");
    }

    #[test]
    fn skips_literal_read_file_json() {
        let raw = r#"{"name": "luna-web", "version": "0.1.17"}"#;
        assert!(format_human_output(Some("read_file"), raw).is_none());
    }

    #[test]
    fn formats_lsp_diagnostics_and_symbols() {
        let diag = r#"{"source":"lsp:rust-analyzer","path":"src/main.rs","diagnostics":[{"line":12,"character":5,"severity":"error","message":"expected semicolon","code":"E0308"}]}"#;
        let out = format_human_output(Some("lsp"), diag).unwrap();
        assert_eq!(out, "12:5 · error · expected semicolon [E0308]");

        let syms = r#"{"source":"structural-fallback","path":"src/lib.rs","symbols":[{"name":"Engine","kind":"struct","line":4}]}"#;
        let out = format_human_output(Some("lsp"), syms).unwrap();
        assert_eq!(out, "• struct Engine (L4)");
    }

    #[test]
    fn strips_model_boilerplate_in_compact_objects() {
        let raw = r#"{"status":"ok","message":"Done. End your turn to be notified.","command":"rtk ls","note":"Output already delivered once"}"#;
        let out = format_human_output(Some("process"), raw).unwrap();
        assert_eq!(out, "status: ok");
    }
}
