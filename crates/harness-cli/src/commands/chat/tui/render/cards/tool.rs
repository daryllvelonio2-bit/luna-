//! cards::tool — Tool-call cards: header formatting, live progress parsing, running/completed tool cards.

use super::super::*;
use super::{diff::*, process::*, shared::*, todo::*};
use unicode_width::UnicodeWidthStr;

/// Ids a still-running `todo_list` call is about to touch, from its arguments:
/// the `updates` batch, the single `id`, or the `ids` bulk-remove list. Used
/// to check/highlight the edited rows on the running card before the result
/// lands; an `add` names no existing rows, so nothing is highlighted.
pub(super) fn changed_ids_preview(
    snapshot: &harness_core::tools::todo::TodoSnapshot,
    arguments: Option<&serde_json::Value>,
) -> std::collections::HashSet<u64> {
    let mut changed = std::collections::HashSet::new();
    let Some(args) = arguments else {
        return changed;
    };
    if let Some(arr) = args.get("updates").and_then(|v| v.as_array()) {
        for entry in arr {
            if let Some(id) = entry.get("id").and_then(|v| v.as_u64()) {
                if snapshot.items.iter().any(|it| it.id == id) {
                    changed.insert(id);
                }
            }
        }
    } else if let Some(id) = args.get("id").and_then(|v| v.as_u64()) {
        if snapshot.items.iter().any(|it| it.id == id) {
            changed.insert(id);
        }
    }
    if let Some(arr) = args.get("ids").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(id) = v.as_u64() {
                if snapshot.items.iter().any(|it| it.id == id) {
                    changed.insert(id);
                }
            }
        }
    }
    changed
}

/// Concise verb-driven progress label shown beside the indeterminate shimmer
/// bar inside running tool cards before any output tail arrives.
pub(super) fn running_tool_progress_label(tool_name: &str) -> &'static str {
    match tool_name {
        "patch" | "edit" | "apply_patch" | "edit_file" | "multi_patch" => "preparing diff…",
        "write_file" | "write" => "writing file…",
        "terminal" | "shell" | "bash" => "running…",
        "read_file" | "read" => "reading…",
        "list_files" | "ls" | "search_files" | "grep" | "find" => "scanning…",
        "web_search" | "web_fetch" => "fetching…",
        "todo_list" => "updating tasks…",
        _ => "working…",
    }
}

pub(super) fn is_download_command(
    tool_name: &str,
    arguments: Option<&serde_json::Value>,
    fallback_call: Option<&str>,
) -> bool {
    if !matches!(tool_name, "terminal" | "shell" | "bash") {
        return false;
    }
    let cmd = arguments
        .and_then(|a| {
            a.get("command")
                .or_else(|| a.get("cmd"))
                .and_then(|v| v.as_str())
        })
        .or(fallback_call)
        .unwrap_or("");
    let lower = cmd.to_ascii_lowercase();
    lower.contains("gh release download")
        || lower.contains("gh run download")
        || lower.contains("curl ")
        || lower.contains("wget ")
        || lower.contains("aria2c ")
        || lower.contains("pip download")
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParsedToolProgress {
    pub(crate) percent: Option<f32>,
    pub(crate) bytes: Option<String>,
    pub(crate) speed: Option<String>,
    pub(crate) eta: Option<String>,
}

pub(super) fn parse_size_unit_bytes(num_str: &str, unit: &str) -> Option<f64> {
    let val: f64 = num_str.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let mult = match unit.to_ascii_lowercase().as_str() {
        "b" => 1.0,
        "k" | "kb" => 1_000.0,
        "kib" => 1_024.0,
        "m" | "mb" => 1_000_000.0,
        "mib" => 1_048_576.0,
        "g" | "gb" => 1_000_000_000.0,
        "gib" => 1_073_741_824.0,
        _ => return None,
    };
    Some(val * mult)
}

pub(super) fn split_num_and_unit(token: &str) -> Option<(&str, &str)> {
    let t = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.');
    let idx = t.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = t.split_at(idx);
    if num.is_empty() || unit.is_empty() {
        return None;
    }
    Some((num, unit))
}

pub(super) fn is_size_unit(u: &str) -> bool {
    matches!(
        u.to_ascii_lowercase().as_str(),
        "b" | "k" | "kb" | "kib" | "m" | "mb" | "mib" | "g" | "gb" | "gib"
    )
}

pub(crate) fn parse_tool_progress(raw_tail: &[String]) -> Option<ParsedToolProgress> {
    for raw in raw_tail.iter().rev() {
        let line = clean_terminal_text(raw);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        let mut percent: Option<f32> = None;
        let mut bytes: Option<String> = None;
        let mut speed: Option<String> = None;
        let mut eta: Option<String> = None;

        for (i, tok) in tokens.iter().enumerate() {
            let clean_tok =
                tok.trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ',' | ';'));

            // 1. Explicit percentage: `62%`, `62.5%`, `[ 62%]`, `(62%)`
            if percent.is_none() {
                if let Some(num_str) = clean_tok.strip_suffix('%') {
                    if let Ok(p) = num_str.parse::<f32>() {
                        if (0.0..=100.0).contains(&p) {
                            percent = Some(p);
                            continue;
                        }
                    }
                }
            }

            // 2. Speed: `2.1MB/s`, `2.1 MB/s`, `450kB/s`
            if speed.is_none() {
                if let Some(prefix) = clean_tok.strip_suffix("/s") {
                    if let Some((num, unit)) = split_num_and_unit(prefix) {
                        if is_size_unit(unit) && num.parse::<f64>().is_ok() {
                            speed = Some(format!("{num} {unit}/s"));
                            continue;
                        }
                    } else if clean_tok.parse::<f64>().is_err() && num_like(prefix) && i > 0 {
                        // handled below
                    } else if num_like(prefix) && i + 1 < tokens.len() {
                        // e.g. unlikely `2.1/s MB`
                    }
                } else if i + 1 < tokens.len() && num_like(clean_tok) {
                    let next = tokens[i + 1]
                        .trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ',' | ';'));
                    if let Some(unit) = next.strip_suffix("/s") {
                        if is_size_unit(unit) {
                            speed = Some(format!("{clean_tok} {unit}/s"));
                            continue;
                        }
                    }
                }
            }

            // 3. Byte ratio: `14.2MB/22.8MB` or `14.2/22.8 MB` or `14.2 MB / 22.8 MB`
            if bytes.is_none() && clean_tok.contains('/') && !clean_tok.ends_with("/s") {
                if let Some((lhs, rhs)) = clean_tok.split_once('/') {
                    if let (Some((ln, lu)), Some((rn, ru))) =
                        (split_num_and_unit(lhs), split_num_and_unit(rhs))
                    {
                        if let (Some(lb), Some(rb)) =
                            (parse_size_unit_bytes(ln, lu), parse_size_unit_bytes(rn, ru))
                        {
                            if rb > 0.0 && lb <= rb * 1.05 {
                                bytes = Some(format!("{ln} {lu} / {rn} {ru}"));
                                if percent.is_none() {
                                    percent = Some(((lb / rb) * 100.0).clamp(0.0, 100.0) as f32);
                                }
                            }
                        }
                    } else if num_like(lhs) && num_like(rhs) && i + 1 < tokens.len() {
                        let unit = tokens[i + 1]
                            .trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ',' | ';'));
                        if is_size_unit(unit) {
                            if let (Ok(lv), Ok(rv)) = (lhs.parse::<f64>(), rhs.parse::<f64>()) {
                                if rv > 0.0 && lv <= rv * 1.05 {
                                    bytes = Some(format!("{lhs} / {rhs} {unit}"));
                                    if percent.is_none() {
                                        percent =
                                            Some(((lv / rv) * 100.0).clamp(0.0, 100.0) as f32);
                                    }
                                }
                            }
                        }
                    }
                }
            } else if bytes.is_none()
                && i + 4 < tokens.len()
                && num_like(clean_tok)
                && is_size_unit(tokens[i + 1])
                && tokens[i + 2] == "/"
                && num_like(tokens[i + 3])
            {
                let u1 = tokens[i + 1];
                let u2 = tokens[i + 4]
                    .trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ',' | ';'));
                if let (Some(lb), Some(rb)) = (
                    parse_size_unit_bytes(clean_tok, u1),
                    parse_size_unit_bytes(tokens[i + 3], u2),
                ) {
                    if rb > 0.0 && lb <= rb * 1.05 {
                        bytes = Some(format!("{clean_tok} {u1} / {} {u2}", tokens[i + 3]));
                        if percent.is_none() {
                            percent = Some(((lb / rb) * 100.0).clamp(0.0, 100.0) as f32);
                        }
                    }
                }
            }

            // 4. ETA: `eta 6s`, `ETA 00:12`
            if eta.is_none() && clean_tok.eq_ignore_ascii_case("eta") && i + 1 < tokens.len() {
                let val = tokens[i + 1]
                    .trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ',' | ';'));
                if !val.is_empty() {
                    eta = Some(format!("eta {val}"));
                }
            }
        }

        // 5. Fallback single byte count from `[download] file · 14.2 MB · 2.1 MB/s`
        if bytes.is_none() && trimmed.contains("[download]") {
            for i in 0..tokens.len().saturating_sub(1) {
                let n = tokens[i]
                    .trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ',' | ';'));
                let u = tokens[i + 1]
                    .trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ',' | ';'));
                if num_like(n) && is_size_unit(u) {
                    bytes = Some(format!("{n} {u}"));
                    break;
                }
            }
        }

        if percent.is_some()
            || (bytes.is_some() && (speed.is_some() || trimmed.contains("[download]")))
        {
            return Some(ParsedToolProgress {
                percent,
                bytes,
                speed,
                eta,
            });
        }
    }
    None
}

pub(super) fn num_like(s: &str) -> bool {
    !s.is_empty() && s.parse::<f64>().is_ok_and(|v| v.is_finite() && v >= 0.0)
}

pub(super) fn build_determinate_progress_spans(
    progress: &ParsedToolProgress,
    fallback_label: &str,
    spinner_tick: usize,
    card_inner_w: usize,
) -> Vec<Span<'static>> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(ref b) = progress.bytes {
        parts.push(b.clone());
    }
    if let Some(ref s) = progress.speed {
        parts.push(s.clone());
    }
    if let Some(ref e) = progress.eta {
        parts.push(e.clone());
    }

    let Some(pct) = progress.percent else {
        let mut label = fallback_label.trim_end_matches('…').to_string();
        if !parts.is_empty() {
            label.push_str(" · ");
            label.push_str(&parts.join(" · "));
        }
        return vec![Span::styled(
            truncate_str(&label, card_inner_w),
            Style::default().fg(text_muted()).bg(bg_surface()),
        )];
    };

    let pct_text = format!("{:.0}%", pct.clamp(0.0, 100.0));
    let tail_meta = if parts.is_empty() {
        String::new()
    } else {
        format!(" · {}", parts.join(" · "))
    };
    let full_meta = format!("{pct_text}{tail_meta}");
    let meta_w = full_meta.width();

    if card_inner_w < pct_text.width() + 12 {
        return vec![Span::styled(
            truncate_str(&full_meta, card_inner_w),
            Style::default()
                .fg(text_primary())
                .bg(bg_surface())
                .add_modifier(Modifier::BOLD),
        )];
    }

    let track_len = card_inner_w.saturating_sub(meta_w + 2).clamp(10, 28);
    let filled = ((pct.clamp(0.0, 100.0) / 100.0) * track_len as f32).round() as usize;
    let filled = filled.min(track_len);
    let pulse_frontier = filled > 0
        && filled < track_len
        && spinner_tick > 0
        && !crate::commands::chat::tui::reduced_motion();

    let mut spans: Vec<Span<'static>> = Vec::with_capacity(5);
    if filled > 0 {
        if pulse_frontier && filled > 1 {
            spans.push(Span::styled(
                "━".repeat(filled - 1),
                Style::default().fg(scanner_color(0)).bg(bg_surface()),
            ));
            spans.push(Span::styled(
                "━",
                Style::default().fg(scanner_color(1)).bg(bg_surface()),
            ));
        } else {
            spans.push(Span::styled(
                "━".repeat(filled),
                Style::default().fg(scanner_color(0)).bg(bg_surface()),
            ));
        }
    }
    if filled < track_len {
        spans.push(Span::styled(
            "─".repeat(track_len - filled),
            Style::default().fg(border_subtle()).bg(bg_surface()),
        ));
    }
    spans.push(Span::styled(
        format!("  {pct_text}"),
        Style::default()
            .fg(text_primary())
            .bg(bg_surface())
            .add_modifier(Modifier::BOLD),
    ));
    if !tail_meta.is_empty() {
        let used_w = track_len + 2 + pct_text.width();
        let rem_w = card_inner_w.saturating_sub(used_w);
        if rem_w > 0 {
            spans.push(Span::styled(
                truncate_str(&tail_meta, rem_w),
                Style::default().fg(text_dim()).bg(bg_surface()),
            ));
        }
    }
    spans
}

pub(crate) fn format_opencode_tool_header(
    tool_name: &str,
    arguments: Option<&serde_json::Value>,
    fallback_call: Option<&str>,
) -> (&'static str, String) {
    let arg_str = |key: &str| -> Option<&str> {
        arguments
            .and_then(|a| a.get(key))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    };
    let arg_num =
        |key: &str| -> Option<u64> { arguments.and_then(|a| a.get(key)).and_then(|v| v.as_u64()) };

    match tool_name {
        "terminal" | "shell" | "bash" => {
            if let Some(cmd) = arg_str("command") {
                let mut header = cmd
                    .trim()
                    .lines()
                    .map(|line| shorten_paths_in_text(line.trim_end()))
                    .filter(|line| !line.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if header.is_empty() {
                    header = shorten_paths_in_text(cmd.trim());
                }
                if let Some(wd) = arg_str("workdir") {
                    header = format!("{header} (in {})", shorten_path(wd));
                }
                return ("$ ", header);
            }
        }
        "search_files" | "grep" | "find" => {
            if let Some(pat) = arg_str("pattern").or_else(|| arg_str("query")) {
                let path = arg_str("path").unwrap_or(".");
                let mut desc = format!("{pat} in {}", shorten_path(path));
                if let Some(glob) = arg_str("file_glob").filter(|g| *g != "*") {
                    desc.push_str(&format!(" ({glob})"));
                }
                return ("⋮ ", desc);
            }
        }
        "read_file" | "read" => {
            if let Some(p) = arg_str("path")
                .or_else(|| arg_str("file"))
                .or_else(|| arg_str("filepath"))
            {
                let short = shorten_path(p);
                let range = match (arg_num("offset"), arg_num("limit")) {
                    (Some(off), Some(lim)) => format!(" L{}-{}", off, off + lim.saturating_sub(1)),
                    (Some(off), None) => format!(" L{off}+"),
                    (None, Some(lim)) => format!(" L1-{lim}"),
                    _ => String::new(),
                };
                return ("→ ", format!("Read {short}{range}"));
            }
        }
        "list_files" | "ls" => {
            let short = shorten_path(arg_str("path").unwrap_or("."));
            return ("→ ", format!("List {short}"));
        }
        "patch" | "edit" | "apply_patch" | "multi_patch" => {
            if let Some(p) = arg_str("path")
                .or_else(|| arg_str("filePath"))
                .or_else(|| arg_str("filepath"))
                .or_else(|| arg_str("file"))
            {
                return ("← ", format!("Edit {}", shorten_path(p)));
            }
            return ("← ", "Edit patch".to_string());
        }
        "write_file" | "write" => {
            if let Some(p) = arg_str("path")
                .or_else(|| arg_str("file"))
                .or_else(|| arg_str("filepath"))
            {
                return ("← ", format!("Write {}", shorten_path(p)));
            }
        }
        "subagent" | "delegate_task" => {
            if let Some(res) = format_subagent_card_header(tool_name, arguments) {
                return res;
            }
        }
        "todo_list" => {
            // `todo::format_call` already prefixes the task line with its
            // action/status glyph (`○`, `▸`, `✔`, `✖`, `⌫`, `☰`); avoid
            // double-prefixing a misleading `"✓ "` when that glyph is present.
            let body = fallback_call
                .map(strip_ansi)
                .unwrap_or_else(|| "Todos".to_string());
            let trimmed = body.trim();
            let already_glyphed = trimmed.starts_with(['○', '▸', '✔', '✓', '✖', '⌫', '☰']);
            if already_glyphed {
                return ("", trimmed.to_string());
            }
            return (todo_header_prefix(arguments), trimmed.to_string());
        }
        "memory_search" => {
            if let Some(q) = arg_str("query") {
                return ("🔍 ", format!("Memory search: \"{q}\""));
            }
            return ("🔍 ", "Memory search".to_string());
        }
        "search_notes" => {
            if let Some(q) = arg_str("query") {
                return ("📝 ", format!("Search notes: \"{q}\""));
            }
            return ("📝 ", "Search notes".to_string());
        }
        "read_note" => {
            if let Some(id) = arg_str("id") {
                return ("📝 ", format!("Read note: {id}"));
            }
            return ("📝 ", "Read note".to_string());
        }
        "save_memory" => {
            if let Some(s) = arg_str("subject") {
                return ("🧠 ", format!("Save memory: {s}"));
            }
            return ("🧠 ", "Save memory".to_string());
        }
        _ => {}
    }

    let cleaned = fallback_call
        .map(strip_ansi)
        .unwrap_or_else(|| tool_name.to_string());
    let cleaned = cleaned
        .trim()
        .trim_end_matches("(success)")
        .trim_end_matches("(failed)")
        .trim();
    if cleaned.is_empty() {
        ("⋮ ", tool_name.to_string())
    } else {
        ("⋮ ", cleaned.to_string())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_background_resume_notice_if_sentinel(
    out: &mut Vec<Line<'static>>,
    query: &str,
    width: usize,
    card_inner_w: usize,
) -> bool {
    let trimmed = query.trim();
    let (title, rest) = if let Some(after) = trimmed.strip_prefix("[background job finished]") {
        ("↳ Background job finished", after)
    } else if let Some(after) = trimmed.strip_prefix("[background subagent finished]") {
        ("↳ Subagent finished", after)
    } else {
        return false;
    };
    let summary = rest
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("Their status and log paths")
                && !line.starts_with("Status/log paths")
        })
        .unwrap_or("");
    push_subagent_finished_card(
        out,
        false,
        title,
        summary,
        width,
        card_inner_w,
        Some(4),
        None,
    );
    out.push(Line::default());
    true
}

pub(crate) fn parse_backgrounded_job_id(
    item: &crate::commands::chat::render::TurnProcessItem,
) -> Option<String> {
    let trimmed = item.output.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    if v.get("is_daemon").and_then(|b| b.as_bool()) == Some(true) {
        return None;
    }
    let is_bg = v.get("backgrounded").and_then(|b| b.as_bool()) == Some(true)
        || v.get("status").and_then(|s| s.as_str()) == Some("running");
    if !is_bg {
        return None;
    }
    v.get("job_id").and_then(|s| s.as_str()).map(str::to_string)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_completed_tool_card(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    item: &crate::commands::chat::render::TurnProcessItem,
    open: bool,
    click_target: TranscriptClickTarget,
    block_limit: Option<usize>,
    width: usize,
    card_inner_w: usize,
    _spinner_tick: Option<usize>,
) {
    if item.is_user_message() {
        let trimmed = item.output.trim();
        if !trimmed.is_empty() {
            let tag = user_message_card_tag(item);
            let limit = if open { None } else { block_limit };
            push_user_card_capped(
                out,
                trimmed,
                width,
                card_inner_w,
                tag,
                limit,
                Some((hit_targets, click_target.clone())),
            );
            out.push(Line::default());
        }
        return;
    }

    if item.is_subagent_finished() || item.is_job_finished() {
        let limit = if open { None } else { block_limit };
        push_subagent_finished_card(
            out,
            item.is_error,
            &item.call_formatted,
            item.output.trim(),
            width,
            card_inner_w,
            limit,
            Some((hit_targets, click_target.clone())),
        );
        out.push(Line::default());
        return;
    }

    // Spawn invocation: plain lines only (✓ + title, spawned status) —
    // no boxed card, matching the running/finished subagent design.
    if is_background_subagent_spawn_card(item) {
        let body = fallback_title_for_subagent(item);
        let start_rows = out.len();
        out.push(Line::from(vec![
            Span::styled("  ", Style::default().bg(bg_canvas())),
            Span::styled("✓ ", Style::default().fg(green_ok()).bg(bg_canvas())),
            Span::styled(
                truncate_str(&clean_terminal_text(&body), card_inner_w),
                Style::default().fg(text_primary()).bg(bg_canvas()),
            ),
        ]));
        push_subagent_background_card_body(
            out,
            hit_targets,
            &click_target,
            item,
            border_subtle(),
            width,
            card_inner_w,
        );
        push_hit_rows(
            hit_targets,
            start_rows,
            out.len() - start_rows,
            &click_target,
        );
        out.push(Line::default());
        return;
    }

    if item.tool_name == "steer" || item.tool_name == "approval" {
        let clean = clean_terminal_text(&item.call_formatted);
        if !clean.trim().is_empty() {
            out.push(Line::from(Span::styled(
                format!("  {}", truncate_str(clean.trim(), card_inner_w)),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            )));
            out.push(Line::default());
        }
        return;
    }

    if item.tool_name == "todo_list" && !item.is_error {
        let mut local_todo = harness_core::tools::todo::TodoSnapshot::default();
        let changed_ids = apply_todo_call_output(&mut local_todo, item);
        let note = todo_action_note(item);
        push_inline_todo_card(
            out,
            hit_targets,
            &click_target,
            &local_todo,
            &changed_ids,
            note.as_ref().map(|(s, c)| (s.as_str(), *c)),
            false,
            open,
            width,
        );
        return;
    }

    let border_color = if item.is_error {
        red_err()
    } else if crate::commands::chat::tui::theme::active_variant()
        == harness_core::ThemeVariant::Colourful
    {
        crate::commands::chat::tui::theme::tool_accent(&item.tool_name)
    } else {
        border_subtle()
    };
    let (prefix, header_body) = format_opencode_tool_header(
        &item.tool_name,
        item.arguments.as_ref(),
        Some(&item.call_formatted),
    );
    // A finished call shows the time it actually ran (measured per call in the core
    // event). Replayed rows carry `None` and show nothing, rather than a fake `0.0s`.
    let header_body = match item.duration_secs {
        Some(secs) if secs > 0.0 => format!("{header_body} ({})", tool_duration_label(secs)),
        _ => header_body,
    };
    let clean_header = clean_terminal_text(&header_body);
    let prefix_w = prefix.width();
    let wrap_w = card_inner_w.saturating_sub(prefix_w).max(8);
    let header_lines = wrap_plain_text(&clean_header, wrap_w);
    let total_header_lines = header_lines.len();
    let visible_header_lines =
        if !open && prefix == "$ " && total_header_lines > COMMAND_HEADER_COLLAPSED_LINES {
            COMMAND_HEADER_COLLAPSED_LINES
        } else {
            total_header_lines
        };
    let hidden_header_lines = total_header_lines.saturating_sub(visible_header_lines);

    let has_diff = !item.diff_lines.is_empty() && !item.is_error;
    let diff_badge = if has_diff {
        let (added, deleted) = item
            .diff_counts
            .unwrap_or_else(|| crate::commands::chat::render::count_diff_lines(&item.diff_lines));
        (added > 0 || deleted > 0).then_some((added, deleted))
    } else {
        None
    };

    push_card_blank_row(
        out,
        Some(hit_targets),
        Some(&click_target),
        border_color,
        width,
    );

    let last_visible_header = visible_header_lines.saturating_sub(1);
    for (i, hline) in header_lines
        .into_iter()
        .take(visible_header_lines)
        .enumerate()
    {
        let lead = if i == 0 {
            prefix.to_string()
        } else {
            " ".repeat(prefix_w)
        };
        let used_w = lead.width() + hline.width();
        let mut row_spans = vec![
            Span::styled(
                lead,
                Style::default()
                    .fg(if item.is_error {
                        red_err()
                    } else {
                        text_primary()
                    })
                    .bg(bg_surface())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                hline,
                Style::default()
                    .fg(text_primary())
                    .bg(bg_surface())
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if i == last_visible_header && hidden_header_lines == 0 {
            if let Some((added, deleted)) = diff_badge {
                let add_text = format!("+{added}");
                let del_text = format!("-{deleted}");
                let badge_w = 2 + add_text.width() + 1 + del_text.width();
                if used_w + badge_w <= card_inner_w {
                    row_spans.push(Span::styled("  ", Style::default().bg(bg_surface())));
                    row_spans.push(Span::styled(
                        add_text,
                        Style::default()
                            .fg(green_ok())
                            .bg(bg_surface())
                            .add_modifier(Modifier::BOLD),
                    ));
                    row_spans.push(Span::styled(" ", Style::default().bg(bg_surface())));
                    row_spans.push(Span::styled(
                        del_text,
                        Style::default()
                            .fg(red_err())
                            .bg(bg_surface())
                            .add_modifier(Modifier::BOLD),
                    ));
                }
            }
        }
        push_card_row(
            out,
            Some(hit_targets),
            Some(&click_target),
            border_color,
            width,
            row_spans,
        );
    }
    if hidden_header_lines > 0 {
        let noun = if hidden_header_lines == 1 {
            "line"
        } else {
            "lines"
        };
        push_card_row(
            out,
            Some(hit_targets),
            Some(&click_target),
            border_color,
            width,
            vec![Span::styled(
                format!(
                    "{}… ({hidden_header_lines} more {noun})",
                    " ".repeat(prefix_w)
                ),
                Style::default().fg(text_dim()).bg(bg_surface()),
            )],
        );
    }

    if has_diff {
        push_card_blank_row(
            out,
            Some(hit_targets),
            Some(&click_target),
            border_color,
            width,
        );
        let collapsed_limit = block_limit.unwrap_or(10);
        let max_diff = if open {
            item.diff_lines.len()
        } else {
            collapsed_limit
        };
        for diff in item.diff_lines.iter().take(max_diff) {
            push_diff_card_row(
                out,
                hit_targets,
                &click_target,
                border_color,
                width,
                card_inner_w,
                diff,
            );
        }
        let diff_more = (item.diff_lines.len().saturating_sub(max_diff)) + item.output_dropped;
        if diff_more > 0 {
            push_card_row(
                out,
                Some(hit_targets),
                Some(&click_target),
                border_color,
                width,
                vec![Span::styled(
                    format!("({diff_more} more diff lines)"),
                    Style::default().fg(text_dim()).bg(bg_surface()),
                )],
            );
        }
    } else if is_background_subagent_spawn_card(item) {
        push_subagent_background_card_body(
            out,
            hit_targets,
            &click_target,
            item,
            border_color,
            width,
            card_inner_w,
        );
    } else if !item.output.trim().is_empty() {
        // A closed card shows `block_limit` lines (default 10); count the rest without
        // allocating a String per line of a potentially huge output. An open card
        // collects everything, as before.
        let collapsed_limit = block_limit.unwrap_or(10);
        let collect_limit = if open { usize::MAX } else { collapsed_limit };
        let mut raw_lines: Vec<String> = Vec::new();
        let mut total_lines = 0usize;
        let mut prev_empty = false;
        let formatted_output =
            crate::commands::chat::render::format_human_output(Some(&item.tool_name), &item.output);
        let display_source = formatted_output.as_deref().unwrap_or(&item.output);
        for line in display_source.trim().lines() {
            let trimmed = line.trim_end();
            let is_empty = trimmed.trim().is_empty();
            if is_empty && prev_empty {
                continue;
            }
            total_lines += 1;
            if raw_lines.len() < collect_limit {
                raw_lines.push(trimmed.to_string());
            }
            prev_empty = is_empty;
        }
        if total_lines > 0 {
            push_card_blank_row(
                out,
                Some(hit_targets),
                Some(&click_target),
                border_color,
                width,
            );
            let max_lines = if open { total_lines } else { collapsed_limit };
            let body_color = if item.is_error && total_lines <= 6 {
                red_err()
            } else {
                text_muted()
            };
            let wrapped_rows: Vec<String> = raw_lines
                .iter()
                .take(max_lines)
                .flat_map(|line| wrap_plain_text(&clean_terminal_text(line), card_inner_w))
                .collect();
            // `max_lines` counts logical lines; wrapped physical rows must stay
            // within the same budget, so long lines wrap into the allowance
            // instead of multiplying rows beyond it.
            let visible_rows = if open {
                wrapped_rows.len()
            } else {
                wrapped_rows.len().min(collapsed_limit)
            };
            for wrapped in wrapped_rows.into_iter().take(visible_rows) {
                push_card_row(
                    out,
                    Some(hit_targets),
                    Some(&click_target),
                    border_color,
                    width,
                    vec![Span::styled(
                        wrapped,
                        Style::default().fg(body_color).bg(bg_surface()),
                    )],
                );
            }
            let more = (total_lines.saturating_sub(max_lines)) + item.output_dropped;
            if more > 0 {
                push_card_row(
                    out,
                    Some(hit_targets),
                    Some(&click_target),
                    border_color,
                    width,
                    vec![Span::styled(
                        format!("({more} more lines)"),
                        Style::default().fg(text_dim()).bg(bg_surface()),
                    )],
                );
            }
        }
    } else if item.is_error && !item.result_formatted.is_empty() {
        push_card_blank_row(
            out,
            Some(hit_targets),
            Some(&click_target),
            border_color,
            width,
        );
        let res_clean = clean_terminal_text(&item.result_formatted);
        push_card_row(
            out,
            Some(hit_targets),
            Some(&click_target),
            border_color,
            width,
            vec![Span::styled(
                truncate_str(res_clean.trim(), card_inner_w),
                Style::default().fg(red_err()).bg(bg_surface()),
            )],
        );
    }

    push_card_blank_row(
        out,
        Some(hit_targets),
        Some(&click_target),
        border_color,
        width,
    );
    out.push(Line::default());
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_running_tool_card(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    click_target: Option<TranscriptClickTarget>,
    open: bool,
    block_limit: Option<usize>,
    tool_name: &str,
    arguments: Option<&serde_json::Value>,
    fallback_call: Option<&str>,
    detail: Option<&str>,
    secs: f32,
    hidden_lines: usize,
    raw_tail: &[String],
    spinner_tick: usize,
    width: usize,
    card_inner_w: usize,
) {
    // A running `todo_list` call is a file write the model already knows the
    // result of: show the list it is about to change (from the live snapshot
    // the observer already mirrors) instead of the generic spinner +
    // single-line "updating tasks…" card. The edited rows are checked once
    // the call lands (`apply_todo_call_output`); while it runs they read as
    // the current list. The caller only reaches here with a snapshot when
    // one exists; a first `add` on an empty list falls through to the
    // generic card (there is nothing to show yet). The snapshot rides in
    // `detail` as a serialized `TodoSnapshot` JSON (see
    // `TodoSnapshot::to_render_json`); absence keeps the generic card.
    if tool_name == "todo_list" {
        if let Some(snapshot) =
            detail.and_then(harness_core::tools::todo::TodoSnapshot::from_render_json)
        {
            if !snapshot.items.is_empty() {
                let changed = changed_ids_preview(&snapshot, arguments);
                let target = click_target
                    .clone()
                    .unwrap_or(TranscriptClickTarget::ToggleLiveToolStep(usize::MAX));
                push_inline_todo_card(
                    out,
                    hit_targets,
                    &target,
                    &snapshot,
                    &changed,
                    None,
                    // `collapsed=false`: the point of the card is the rows;
                    // the fold toggle (`open`) still windows to 6 rows.
                    false,
                    open,
                    width,
                );
                return;
            }
        }
    }
    let spinner = crate::commands::chat::tui::appearance::spinner_frame(spinner_tick);
    let is_subagent = matches!(tool_name, "delegate_task" | "subagent");
    let is_file_edit = matches!(
        tool_name,
        "patch" | "edit" | "apply_patch" | "multi_patch" | "edit_file" | "write_file" | "write"
    );
    let (prefix, header_body) = if is_file_edit {
        let target_file = arguments
            .and_then(|a| {
                a.get("path")
                    .or_else(|| a.get("file_path"))
                    .or_else(|| a.get("filePath"))
                    .or_else(|| a.get("filepath"))
                    .or_else(|| a.get("file"))
                    .and_then(|v| v.as_str())
            })
            .map(shorten_path)
            .filter(|s| !s.is_empty());
        let label = match tool_name {
            "patch" | "apply_patch" | "multi_patch" => "Patch in progress",
            "edit_file" | "edit" => "Edit in progress",
            _ => "Write in progress",
        };
        let title = match target_file {
            Some(file) => format!("{label} - {file}"),
            None => label.to_string(),
        };
        ("", title)
    } else {
        format_opencode_tool_header(tool_name, arguments, fallback_call)
    };
    let suffix = if is_subagent {
        String::new()
    } else if raw_tail.is_empty() && hidden_lines == 0 && secs >= 2.0 {
        // Silent so far (redirected, a long wait, a quiet build): say so
        // instead of a bare spinner, so silence reads as silent rather
        // than a broken stream.
        match detail {
            Some(d) => format!(" {d} · no output yet ({secs:.1}s)"),
            None => format!(" · no output yet ({secs:.1}s)"),
        }
    } else {
        match detail {
            Some(d) => format!(" {d} ({secs:.1}s)"),
            None => format!(" ({secs:.1}s)"),
        }
    };
    let full_header = format!("{header_body}{suffix}");
    let prefix_w = format!("{spinner} {prefix}").width();
    let wrap_w = card_inner_w.saturating_sub(prefix_w).max(8);
    let header_lines = wrap_plain_text(&full_header, wrap_w);
    let total_header_lines = header_lines.len();
    let visible_header_lines =
        if !open && prefix == "$ " && total_header_lines > COMMAND_HEADER_COLLAPSED_LINES {
            COMMAND_HEADER_COLLAPSED_LINES
        } else {
            total_header_lines
        };
    let hidden_header_lines = total_header_lines.saturating_sub(visible_header_lines);

    // Pre-wrap tail rows so we know the exact card height up front and the
    // ping-pong rail pulse glides smoothly over the full card without wrapping.
    // File-edit tails are diff rows (numbered, ANSI-tinted): they render via
    // `push_diff_card_row` below — one physical row per diff line, truncated
    // not wrapped — so they skip the plain wrap entirely.
    let is_diff_tail = is_file_edit && !is_subagent && !raw_tail.is_empty();
    let collapsed_tail = block_limit.unwrap_or(7);
    let wrapped_tail: Vec<String> = if !raw_tail.is_empty() && !is_diff_tail {
        raw_tail
            .iter()
            .flat_map(|line| wrap_plain_text(&clean_terminal_text(line), card_inner_w))
            .collect()
    } else {
        Vec::new()
    };
    let visible_tail = if is_diff_tail {
        if open {
            raw_tail.len()
        } else {
            raw_tail.len().min(collapsed_tail)
        }
    } else if open {
        wrapped_tail.len()
    } else {
        wrapped_tail.len().min(collapsed_tail)
    };
    let has_tail = !raw_tail.is_empty() || hidden_lines > 0;
    let parsed_progress = if !is_subagent {
        parse_tool_progress(raw_tail)
    } else {
        None
    };
    // A collapsed diff tail adds one `({n} more diff lines)` row past the
    // visible rows; count it so the rail pulse height stays exact.
    let diff_more_row = usize::from(is_diff_tail && !open && raw_tail.len() > visible_tail);
    let total_card_rows = 1
        + visible_header_lines
        + usize::from(hidden_header_lines > 0)
        + if has_tail {
            1 + usize::from(parsed_progress.is_some())
                + usize::from(hidden_lines > 0)
                + visible_tail
                + diff_more_row
        } else {
            usize::from(parsed_progress.is_some())
        }
        + 1;

    let mut rail_row = 0usize;
    let mut next_rail = || -> Color {
        let base = running_rail_color(rail_row, total_card_rows, spinner_tick);
        let c = crate::commands::chat::tui::appearance::wave_rail_color(
            base,
            rail_row,
            width,
            spinner_tick,
            crate::commands::chat::tui::appearance::WaveSurface::Tool,
        );
        rail_row += 1;
        c
    };

    let card_start = out.len();
    if !is_subagent {
        push_card_blank_row(
            out,
            Some(hit_targets),
            click_target.as_ref(),
            next_rail(),
            width,
        );
    }
    for (i, hline) in header_lines
        .into_iter()
        .take(visible_header_lines)
        .enumerate()
    {
        if i == 0 {
            if is_subagent {
                out.push(Line::from(vec![
                    Span::styled("  ", Style::default().bg(bg_canvas())),
                    Span::styled(
                        format!("{spinner} "),
                        Style::default()
                            .fg(crate::commands::chat::tui::theme::tool_accent(tool_name))
                            .bg(bg_canvas()),
                    ),
                    Span::styled(
                        truncate_str(&clean_terminal_text(&hline), card_inner_w),
                        Style::default()
                            .fg(text_primary())
                            .bg(bg_canvas())
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
            } else {
                push_card_row(
                    out,
                    Some(hit_targets),
                    click_target.as_ref(),
                    next_rail(),
                    width,
                    vec![
                        Span::styled(
                            format!("{spinner} "),
                            Style::default()
                                .fg(crate::commands::chat::tui::theme::tool_accent(tool_name))
                                .bg(bg_surface()),
                        ),
                        Span::styled(
                            prefix.to_string(),
                            Style::default()
                                .fg(text_primary())
                                .bg(bg_surface())
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            hline,
                            Style::default()
                                .fg(text_primary())
                                .bg(bg_surface())
                                .add_modifier(Modifier::BOLD),
                        ),
                    ],
                );
            }
        } else if is_subagent {
            out.push(Line::from(vec![
                Span::styled("    ", Style::default().bg(bg_canvas())),
                Span::styled(
                    truncate_str(&clean_terminal_text(&hline), card_inner_w),
                    Style::default()
                        .fg(text_primary())
                        .bg(bg_canvas())
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        } else {
            push_card_row(
                out,
                Some(hit_targets),
                click_target.as_ref(),
                next_rail(),
                width,
                vec![
                    Span::styled(" ".repeat(prefix_w), Style::default().bg(bg_surface())),
                    Span::styled(
                        hline,
                        Style::default()
                            .fg(text_primary())
                            .bg(bg_surface())
                            .add_modifier(Modifier::BOLD),
                    ),
                ],
            );
        }
    }
    if hidden_header_lines > 0 {
        let noun = if hidden_header_lines == 1 {
            "line"
        } else {
            "lines"
        };
        if is_subagent {
            out.push(Line::from(vec![
                Span::styled("    ", Style::default().bg(bg_canvas())),
                Span::styled(
                    format!("… ({hidden_header_lines} more {noun})"),
                    Style::default().fg(text_dim()).bg(bg_canvas()),
                ),
            ]));
        } else {
            push_card_row(
                out,
                Some(hit_targets),
                click_target.as_ref(),
                next_rail(),
                width,
                vec![Span::styled(
                    format!(
                        "{}… ({hidden_header_lines} more {noun}){suffix}",
                        " ".repeat(prefix_w)
                    ),
                    Style::default().fg(text_dim()).bg(bg_surface()),
                )],
            );
        }
    }

    let progress_label = if is_download_command(tool_name, arguments, fallback_call) {
        "downloading…"
    } else {
        running_tool_progress_label(tool_name)
    };

    if has_tail {
        if !is_subagent {
            push_card_blank_row(
                out,
                Some(hit_targets),
                click_target.as_ref(),
                next_rail(),
                width,
            );
        }
        if let Some(ref prog) = parsed_progress {
            push_card_row(
                out,
                Some(hit_targets),
                click_target.as_ref(),
                next_rail(),
                width,
                build_determinate_progress_spans(prog, progress_label, spinner_tick, card_inner_w),
            );
        }
        if hidden_lines > 0 {
            if is_subagent {
                out.push(Line::from(vec![
                    Span::styled("  ", Style::default().bg(bg_canvas())),
                    Span::styled(
                        format!("({hidden_lines} earlier lines)"),
                        Style::default().fg(text_muted()).bg(bg_canvas()),
                    ),
                ]));
            } else {
                push_card_row(
                    out,
                    Some(hit_targets),
                    click_target.as_ref(),
                    next_rail(),
                    width,
                    vec![Span::styled(
                        format!("({hidden_lines} earlier lines)"),
                        Style::default().fg(text_muted()).bg(bg_surface()),
                    )],
                );
            }
        }
        for wrapped in wrapped_tail.into_iter().take(visible_tail) {
            if is_subagent {
                out.push(Line::from(vec![
                    Span::styled("  ", Style::default().bg(bg_canvas())),
                    Span::styled(wrapped, Style::default().fg(text_muted()).bg(bg_canvas())),
                ]));
            } else {
                push_card_row(
                    out,
                    Some(hit_targets),
                    click_target.as_ref(),
                    next_rail(),
                    width,
                    vec![Span::styled(
                        wrapped,
                        Style::default().fg(text_muted()).bg(bg_surface()),
                    )],
                );
            }
        }
        // Diff preview for a running file edit: the same numbered, tinted
        // rows the completed card shows, so the change is readable (and its
        // green/red design survives hover) while the tool is still in flight.
        if is_diff_tail {
            if let Some(target) = click_target.as_ref() {
                let shown = raw_tail.iter().take(visible_tail);
                for raw in shown {
                    push_diff_card_row(
                        out,
                        hit_targets,
                        target,
                        next_rail(),
                        width,
                        card_inner_w,
                        raw,
                    );
                }
                let diff_more = raw_tail.len().saturating_sub(visible_tail);
                if diff_more > 0 {
                    push_card_row(
                        out,
                        Some(hit_targets),
                        click_target.as_ref(),
                        next_rail(),
                        width,
                        vec![Span::styled(
                            format!("({diff_more} more diff lines)"),
                            Style::default().fg(text_dim()).bg(bg_surface()),
                        )],
                    );
                }
            }
        }
    } else if let Some(ref prog) = parsed_progress {
        push_card_row(
            out,
            Some(hit_targets),
            click_target.as_ref(),
            next_rail(),
            width,
            build_determinate_progress_spans(prog, progress_label, spinner_tick, card_inner_w),
        );
    }

    if !is_subagent {
        push_card_blank_row(
            out,
            Some(hit_targets),
            click_target.as_ref(),
            next_rail(),
            width,
        );
        for (row_off, line) in out[card_start..].iter_mut().enumerate() {
            let original = std::mem::take(line);
            *line = crate::commands::chat::tui::appearance::apply_wave_to_line(
                original,
                row_off,
                width,
                spinner_tick,
                crate::commands::chat::tui::appearance::WaveSurface::Tool,
            );
        }
    }
    out.push(Line::default());
}
