//! cards::todo — Todo cards and panel: snapshot folding, delta parsing, inline cards, and the panel builder.

use super::super::*;
use super::shared::*;
use unicode_width::UnicodeWidthStr;

/// Maximum number of task rows shown in a folded inline to-do card.
pub(crate) const MAX_TODO_PANEL_ROWS: usize = 6;

/// Minimum card width before showing the fold/expand hint on the header row.
pub(super) const TODO_HINT_MIN_WIDTH: usize = 52;

/// Pad a styled line on `bg` so the card surface spans the full `width`.
pub(super) fn pad_todo_line(
    mut spans: Vec<Span<'static>>,
    width: usize,
    bg: Color,
) -> Line<'static> {
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    if width > used {
        spans.push(Span::styled(
            " ".repeat(width - used),
            Style::default().bg(bg),
        ));
    }
    Line::from(spans)
}

pub(super) fn parse_todo_status_word(word: &str) -> Option<harness_core::tools::todo::TodoStatus> {
    use harness_core::tools::todo::TodoStatus;
    match word.trim().to_ascii_lowercase().as_str() {
        "pending" | "todo" | "open" => Some(TodoStatus::Pending),
        "in_progress" | "in-progress" | "inprogress" | "doing" | "working" => {
            Some(TodoStatus::InProgress)
        }
        "done" | "completed" | "complete" | "finished" | "closed" => Some(TodoStatus::Done),
        _ => None,
    }
}

/// Parse a core full-list row: `[id] status text`.
pub(super) fn parse_todo_full_line(
    line: &str,
) -> Option<(u64, harness_core::tools::todo::TodoStatus, String)> {
    let t = line.trim();
    let rest = t.strip_prefix('[')?;
    let (id_str, rest) = rest.split_once(']')?;
    let id = id_str.trim().parse::<u64>().ok()?;
    let rest = rest.trim_start();
    let (status_word, text) = match rest.split_once(char::is_whitespace) {
        Some((w, txt)) => (w, txt.trim()),
        None => (rest, ""),
    };
    let status = parse_todo_status_word(status_word)?;
    Some((id, status, text.to_string()))
}

/// Parse an `add` reply row: `[id] (pending): text` (or `added [id] (pending): text`).
pub(super) fn parse_todo_added_line(
    line: &str,
) -> Option<(u64, harness_core::tools::todo::TodoStatus, String)> {
    let t = line.trim();
    let t = t.strip_prefix("added ").unwrap_or(t).trim();
    let rest = t.strip_prefix('[')?;
    let (id_str, rest) = rest.split_once(']')?;
    let id = id_str.trim().parse::<u64>().ok()?;
    let rest = rest.trim_start();
    let after_paren = rest.strip_prefix('(')?;
    let (status_word, after) = after_paren.split_once(')')?;
    let status = parse_todo_status_word(status_word)?;
    let text = after.trim_start().strip_prefix(':').unwrap_or(after).trim();
    Some((id, status, text.to_string()))
}

/// Strip a trailing ` (x/y tasks completed)` or ` (n tasks remaining)` suffix.
pub(super) fn strip_todo_count_suffix(line: &str) -> &str {
    if line.ends_with(')') {
        if let Some(idx) = line.rfind(" (") {
            let tail = &line[idx..];
            if tail.contains("task") {
                return line[..idx].trim_end();
            }
        }
    }
    line.trim()
}

/// Collect task IDs removed by a `remove` call from arguments or reply text.
pub(super) fn removed_ids_from_call(
    item: &crate::commands::chat::render::TurnProcessItem,
    first_line: &str,
) -> Vec<u64> {
    let mut ids = Vec::new();
    if let Some(args) = item.arguments.as_ref() {
        if let Some(arr) = args.get("ids").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(id) = v.as_u64() {
                    ids.push(id);
                }
            }
        } else if let Some(id) = args.get("id").and_then(|v| v.as_u64()) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        if let Some(rest) = first_line.strip_prefix("removed [") {
            if let Some((id_str, _)) = rest.split_once(']') {
                if let Ok(id) = id_str.trim().parse::<u64>() {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Apply one settled `todo_list` call onto `state` and return the IDs added or
/// modified by that call so the inline card highlights exactly what changed.
pub(crate) fn apply_todo_call_output(
    state: &mut harness_core::tools::todo::TodoSnapshot,
    item: &crate::commands::chat::render::TurnProcessItem,
) -> std::collections::HashSet<u64> {
    use harness_core::tools::todo::{TodoItem, TodoStatus};
    use std::collections::{HashMap, HashSet};

    let output = item.output.trim();
    if output.is_empty() {
        return HashSet::new();
    }
    if output == "[todo list is empty]" {
        state.items.clear();
        return HashSet::new();
    }

    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let first = lines.first().copied().unwrap_or("");

    // 1. Legacy full-list output (either `action: list` or old confirmation + full render).
    // A single-row `update` delta matches `[id] status text` once the `(x/y tasks completed)`
    // suffix is stripped — never treat it as a 1-item full replacement of the whole list.
    // A batch `updated N tasks:` reply is also a delta (header + touched rows +
    // count line): its rows parse like a full list, so it must be excluded
    // before the full-list branch below, or the card would shrink to just the
    // touched rows. Handle it in the `update` delta branch (§5) instead.
    let is_batch_update = first.starts_with("updated ") && first.contains("tasks:");
    let is_update_delta = lines.len() == 1
        && (item
            .arguments
            .as_ref()
            .and_then(|a| a.get("action"))
            .and_then(|v| v.as_str())
            == Some("update")
            || (first.ends_with(')') && first.contains("tasks completed")));
    let full_source =
        if lines.len() > 1 && first.ends_with(')') && first.contains("tasks completed") {
            &lines[1..]
        } else {
            &lines[..]
        };
    let full_rows: Vec<(u64, TodoStatus, String)> = full_source
        .iter()
        .filter_map(|l| parse_todo_full_line(strip_todo_count_suffix(l)))
        .collect();
    let is_legacy_multi = !is_batch_update && lines.len() > 1 && full_rows.len() >= 2;
    let is_pure_full_list = !is_batch_update
        && !is_update_delta
        && !full_rows.is_empty()
        && full_rows.len() == full_source.len();
    if is_pure_full_list || is_legacy_multi {
        let prev_by_id: HashMap<u64, &TodoItem> =
            state.items.iter().map(|it| (it.id, it)).collect();
        let mut changed = HashSet::new();
        let mut next_items: Vec<TodoItem> = Vec::with_capacity(full_rows.len());
        for (id, status, text) in full_rows {
            let is_changed = match prev_by_id.get(&id) {
                None => true,
                Some(prev) => prev.status != status || prev.text != text,
            };
            if is_changed {
                changed.insert(id);
            }
            if let Some(existing) = next_items.iter_mut().find(|it| it.id == id) {
                existing.status = status;
                existing.text = text;
            } else {
                next_items.push(TodoItem { id, text, status });
            }
        }
        // For pure `list` calls (no mutating action), avoid highlighting every item
        // if nothing actually changed vs `state`.
        if is_pure_full_list
            && prev_by_id.is_empty()
            && item.arguments.as_ref().is_some_and(|a| {
                a.get("action").and_then(|v| v.as_str()).unwrap_or("list") == "list"
            })
        {
            changed.clear();
        }
        state.items = next_items;
        return changed;
    }

    // 2. `add` delta: mirror `TodoListTool::add_tasks` (drops already-done items).
    if first.starts_with("added") {
        if !state.items.is_empty() && state.items.iter().all(|it| it.status == TodoStatus::Done) {
            state.items.clear();
        } else {
            state.items.retain(|it| it.status != TodoStatus::Done);
        }
        let mut changed = HashSet::new();
        let parsed: Vec<(u64, TodoStatus, String)> = lines
            .iter()
            .filter_map(|l| parse_todo_added_line(l))
            .collect();
        if !parsed.is_empty() {
            for (id, status, text) in parsed {
                if let Some(existing) = state.items.iter_mut().find(|it| it.id == id) {
                    existing.status = status;
                    existing.text = text;
                } else {
                    state.items.push(TodoItem { id, text, status });
                }
                changed.insert(id);
            }
            return changed;
        }
        // Fallback when only argument texts are available.
        let mut next_id = state.items.iter().map(|it| it.id + 1).max().unwrap_or(0);
        if let Some(args) = item.arguments.as_ref() {
            let texts: Vec<String> = args
                .get("tasks")
                .or_else(|| args.get("items"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                        .map(str::to_string)
                        .collect()
                })
                .or_else(|| {
                    args.get("text").and_then(|v| v.as_str()).map(|t| {
                        t.lines()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                })
                .unwrap_or_default();
            for text in texts {
                let id = next_id;
                next_id += 1;
                state.items.push(TodoItem {
                    id,
                    text,
                    status: TodoStatus::Pending,
                });
                changed.insert(id);
            }
        }
        return changed;
    }

    // 3. `remove` delta.
    if first.starts_with("removed") {
        let ids = removed_ids_from_call(item, first);
        if !ids.is_empty() {
            state.items.retain(|it| !ids.contains(&it.id));
        }
        return HashSet::new();
    }

    // 4. `cleared ...` delta.
    if first.starts_with("cleared all") {
        state.items.clear();
        return HashSet::new();
    }
    if first.starts_with("cleared") {
        state.items.retain(|it| it.status != TodoStatus::Done);
        return HashSet::new();
    }

    // 5. `update` delta(s): one row `[id] status text (x/y tasks completed)`,
    // or a batch: `updated N tasks:` header + one row per touched task + the
    // trailing count line. Apply every row found, highlight all of them.
    {
        let mut changed = HashSet::new();
        let mut applied = false;
        for line in &lines {
            // The batch header and the trailing count line carry no row.
            if line.starts_with("updated ") && line.contains("tasks:") {
                continue;
            }
            let clean = strip_todo_count_suffix(line);
            let Some((id, status, text)) = parse_todo_full_line(clean) else {
                continue;
            };
            applied = true;
            if let Some(existing) = state.items.iter_mut().find(|it| it.id == id) {
                existing.status = status;
                if !text.is_empty() {
                    existing.text = text;
                }
            } else {
                state.items.push(TodoItem { id, text, status });
            }
            changed.insert(id);
        }
        if applied {
            return changed;
        }
    }

    HashSet::new()
}

/// Replay `todo_list` calls across `turns` to seed the next turn's snapshot.
pub(crate) fn fold_todo_snapshot_through_turns(
    turns: &[crate::commands::chat::render::TurnRecord],
) -> harness_core::tools::todo::TodoSnapshot {
    let mut state = harness_core::tools::todo::TodoSnapshot::default();
    for turn in turns {
        for item in &turn.tool_items {
            if item.tool_name == "todo_list" && !item.is_error {
                let _ = apply_todo_call_output(&mut state, item);
            }
        }
    }
    state
}

/// Optional concise header tag for removal/clear events (never an `action add` dump).
pub(crate) fn todo_action_note(
    item: &crate::commands::chat::render::TurnProcessItem,
) -> Option<(String, Color)> {
    let first = item.output.lines().map(str::trim).find(|l| !l.is_empty())?;
    let clean = strip_todo_count_suffix(first);
    if clean.starts_with("removed") || clean.starts_with("cleared") {
        Some((clean.to_string(), red_err()))
    } else if clean == "[todo list is empty]" {
        Some(("empty".to_string(), text_dim()))
    } else {
        None
    }
}

/// Build the clean, collapsible to-do list lines shared by inline conversation cards
/// and unit tests. Uses `TodoStatus::glyph()` (`○`, `▸`, `✔`) with no `[ ]`/`[✓]` boxes.
/// Changed/updated/added items highlight with `bg_selection()`, bold, and status color.
pub(crate) fn build_todo_card_lines(
    snapshot: &harness_core::tools::todo::TodoSnapshot,
    changed_ids: &std::collections::HashSet<u64>,
    collapsed: bool,
    open: bool,
    show_when_empty: bool,
    note: Option<(&str, Color)>,
    width: usize,
) -> Vec<Line<'static>> {
    use harness_core::tools::todo::TodoStatus;

    if width < 8 || (snapshot.items.is_empty() && !show_when_empty) {
        return Vec::new();
    }

    let (done, active, _pending) = snapshot.counts();
    let total = snapshot.items.len();
    let bg = bg_surface();

    let short_count = format!("  {done}/{total}");
    let full_count = if active > 0 {
        format!("{short_count} · {active} active")
    } else {
        short_count.clone()
    };

    let mut header_spans = vec![
        Span::styled("│ ", Style::default().fg(accent_plan()).bg(bg)),
        Span::styled(
            "Todos",
            Style::default()
                .fg(accent_plan())
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let title_w: usize = header_spans.iter().map(|s| s.content.width()).sum();
    let count_rem = width.saturating_sub(title_w);
    if count_rem > 0 {
        let count_text = if full_count.width() <= count_rem {
            full_count
        } else if short_count.width() <= count_rem {
            short_count
        } else {
            truncate_str(&short_count, count_rem)
        };
        header_spans.push(Span::styled(
            count_text,
            Style::default().fg(text_muted()).bg(bg),
        ));
    }

    if let Some((tag, tag_color)) = note {
        let used_now: usize = header_spans.iter().map(|s| s.content.width()).sum();
        let sep = " · ";
        let rem = width.saturating_sub(used_now + sep.width());
        if rem >= 3 {
            header_spans.push(Span::styled(sep, Style::default().fg(text_dim()).bg(bg)));
            header_spans.push(Span::styled(
                truncate_str(tag, rem),
                Style::default().fg(tag_color).bg(bg),
            ));
        }
    }

    if snapshot.items.is_empty() {
        return vec![pad_todo_line(header_spans, width, bg)];
    }

    if collapsed {
        let focus = snapshot
            .items
            .iter()
            .find(|it| changed_ids.contains(&it.id))
            .or_else(|| {
                snapshot
                    .items
                    .iter()
                    .find(|it| it.status == TodoStatus::InProgress)
            })
            .or_else(|| {
                snapshot
                    .items
                    .iter()
                    .find(|it| it.status == TodoStatus::Pending)
            })
            .or_else(|| snapshot.items.last());
        let used: usize = header_spans.iter().map(|s| s.content.width()).sum();
        if let Some(item) = focus {
            let changed = changed_ids.contains(&item.id);
            let fg = todo_status_color(item.status);
            let sep = "  · ";
            let lead = format!("{} #{} ", item.status.glyph(), item.id);
            let avail = width.saturating_sub(used + sep.width() + lead.width());
            if avail >= 3 {
                let mods = if changed || item.status == TodoStatus::InProgress {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                };
                header_spans.push(Span::styled(sep, Style::default().fg(text_dim()).bg(bg)));
                header_spans.push(Span::styled(
                    lead,
                    Style::default().fg(fg).bg(bg).add_modifier(mods),
                ));
                header_spans.push(Span::styled(
                    truncate_str(&item.text, avail),
                    Style::default()
                        .fg(if changed { fg } else { text_primary() })
                        .bg(bg)
                        .add_modifier(mods),
                ));
            }
        }
        return vec![pad_todo_line(header_spans, width, bg)];
    }

    let window_len = if open {
        total
    } else {
        total.min(MAX_TODO_PANEL_ROWS)
    };
    let clipped = total > window_len;
    if (clipped || open && total > MAX_TODO_PANEL_ROWS) && width >= TODO_HINT_MIN_WIDTH {
        let hint = if open { "fold" } else { "expand" };
        let used: usize = header_spans.iter().map(|s| s.content.width()).sum();
        let hint_w = hint.width();
        if used + 2 + hint_w <= width {
            header_spans.push(Span::styled(
                " ".repeat(width - used - hint_w),
                Style::default().bg(bg),
            ));
            header_spans.push(Span::styled(hint, Style::default().fg(text_dim()).bg(bg)));
        }
    }

    let mut lines = vec![pad_todo_line(header_spans, width, bg)];

    let anchor = snapshot
        .items
        .iter()
        .position(|it| changed_ids.contains(&it.id))
        .or_else(|| {
            snapshot
                .items
                .iter()
                .position(|it| it.status == TodoStatus::InProgress)
        })
        .or_else(|| {
            snapshot
                .items
                .iter()
                .position(|it| it.status == TodoStatus::Pending)
        })
        .unwrap_or(0);

    let window_start = if open {
        0
    } else {
        anchor
            .saturating_sub(window_len / 2)
            .min(total.saturating_sub(window_len))
    };
    let window_end = window_start + window_len;

    for item in &snapshot.items[window_start..window_end] {
        let is_changed = changed_ids.contains(&item.id);
        let row_bg = if is_changed { bg_selection() } else { bg };
        let status_fg = todo_status_color(item.status);
        let rail_fg = if is_changed {
            status_fg
        } else {
            border_subtle()
        };
        let text_fg = if is_changed {
            status_fg
        } else {
            match item.status {
                TodoStatus::Done => text_dim(),
                TodoStatus::InProgress => text_primary(),
                TodoStatus::Pending => text_muted(),
            }
        };
        let mods = if is_changed || item.status == TodoStatus::InProgress {
            Modifier::BOLD
        } else {
            Modifier::empty()
        };
        let prefix_rail = "│  ";
        let prefix_glyph = format!("{} ", item.status.glyph());
        let prefix_id = format!("#{} ", item.id);
        let prefix_w = prefix_rail.width() + prefix_glyph.width() + prefix_id.width();

        if width <= prefix_w {
            let compact = format!("│ {} #{}", item.status.glyph(), item.id);
            lines.push(pad_todo_line(
                vec![Span::styled(
                    truncate_str(&compact, width),
                    Style::default().fg(status_fg).bg(row_bg).add_modifier(mods),
                )],
                width,
                row_bg,
            ));
            continue;
        }

        let shown_text = truncate_str(&item.text, width - prefix_w);
        lines.push(pad_todo_line(
            vec![
                Span::styled(prefix_rail, Style::default().fg(rail_fg).bg(row_bg)),
                Span::styled(
                    prefix_glyph,
                    Style::default().fg(status_fg).bg(row_bg).add_modifier(mods),
                ),
                Span::styled(
                    prefix_id,
                    Style::default()
                        .fg(if is_changed { status_fg } else { text_dim() })
                        .bg(row_bg)
                        .add_modifier(if is_changed {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(
                    shown_text,
                    Style::default().fg(text_fg).bg(row_bg).add_modifier(mods),
                ),
            ],
            width,
            row_bg,
        ));
    }

    let hidden = window_start + total.saturating_sub(window_end);
    if hidden > 0 {
        let footer = truncate_str(&format!("… {hidden} more"), width.saturating_sub(3));
        lines.push(pad_todo_line(
            vec![
                Span::styled("│  ", Style::default().fg(border_subtle()).bg(bg)),
                Span::styled(footer, Style::default().fg(text_dim()).bg(bg)),
            ],
            width,
            bg,
        ));
    }

    lines
}

/// Emit an inline to-do list card straight into the conversation transcript
/// (no sticky panel, no `action: add` / `todo_list` header row).
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_inline_todo_card(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    click_target: &TranscriptClickTarget,
    snapshot: &harness_core::tools::todo::TodoSnapshot,
    changed_ids: &std::collections::HashSet<u64>,
    note: Option<(&str, Color)>,
    collapsed: bool,
    open: bool,
    width: usize,
) {
    let lines = build_todo_card_lines(snapshot, changed_ids, collapsed, open, true, note, width);
    let start = out.len();
    out.extend(lines);
    let count = out.len() - start;
    push_hit_rows(hit_targets, start, count, click_target);
    out.push(Line::default());
}

#[cfg(test)]
pub(crate) fn build_todo_panel_lines(
    snapshot: &harness_core::tools::todo::TodoSnapshot,
    diff: &TodoDiffState,
    collapsed: bool,
    width: usize,
) -> Vec<Line<'static>> {
    if snapshot.is_finished() {
        return Vec::new();
    }
    build_todo_card_lines(
        snapshot,
        &diff.changed_ids,
        collapsed,
        false,
        false,
        None,
        width,
    )
}

pub(super) fn todo_header_prefix(arguments: Option<&serde_json::Value>) -> &'static str {
    let action = arguments
        .and_then(|a| a.get("action"))
        .and_then(|a| a.as_str())
        .unwrap_or("list");
    match action {
        "add" => "○ ",
        "update" => match arguments
            .and_then(|a| a.get("status"))
            .and_then(|s| s.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("done" | "completed" | "complete" | "finished" | "closed") => "✔ ",
            Some("in_progress" | "in-progress" | "inprogress" | "doing" | "working") => "▸ ",
            _ => "○ ",
        },
        "remove" => "✖ ",
        "clear_done" | "clear" | "clear_all" | "reset" => "⌫ ",
        _ => "☰ ",
    }
}
