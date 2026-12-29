//! cards

use super::*;

const COMMAND_HEADER_COLLAPSED_LINES: usize = 3;

/// Smooth triangle wave in `0..=max_pos` (no abrupt wrap-around jump).
pub(crate) fn ping_pong(step: usize, max_pos: usize) -> usize {
    if max_pos == 0 {
        return 0;
    }
    let period = max_pos * 2;
    let pos = step % period;
    if pos <= max_pos {
        pos
    } else {
        period - pos
    }
}

/// Unified vertical scanner pulse along any live left rail (`│`): used by
/// running tool cards, active thinking blocks, and the idle chrome row so all
/// in-flight surfaces share one coherent motion language. Deterministic at
/// `spinner_tick == 0` and static under `LUNA_REDUCED_MOTION=1`.
fn running_rail_color(row: usize, total_rows: usize, spinner_tick: usize) -> Color {
    if spinner_tick == 0 || crate::commands::chat::tui::reduced_motion() {
        return scanner_color(row.min(3));
    }
    let max_pos = total_rows.saturating_sub(1).max(3);
    let head = ping_pong(spinner_tick / 2, max_pos);
    let dist = head.abs_diff(row).min(3);
    scanner_color(dist)
}

/// Concise verb-driven progress label shown beside the indeterminate shimmer
/// bar inside running tool cards before any output tail arrives.
fn running_tool_progress_label(tool_name: &str) -> &'static str {
    match tool_name {
        "patch" | "edit" | "apply_patch" | "edit_file" => "preparing diff…",
        "write_file" | "write" => "writing file…",
        "terminal" | "shell" | "bash" => "running…",
        "read_file" | "read" => "reading…",
        "list_files" | "ls" | "search_files" | "grep" | "find" => "scanning…",
        "web_search" | "web_fetch" => "fetching…",
        "todo_list" => "updating tasks…",
        _ => "working…",
    }
}

fn is_download_command(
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

fn parse_size_unit_bytes(num_str: &str, unit: &str) -> Option<f64> {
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

fn split_num_and_unit(token: &str) -> Option<(&str, &str)> {
    let t = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.');
    let idx = t.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = t.split_at(idx);
    if num.is_empty() || unit.is_empty() {
        return None;
    }
    Some((num, unit))
}

fn is_size_unit(u: &str) -> bool {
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

fn num_like(s: &str) -> bool {
    !s.is_empty() && s.parse::<f64>().is_ok_and(|v| v.is_finite() && v >= 0.0)
}

fn build_determinate_progress_spans(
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

/// Smooth ease-out unfold curve for newly completed tool cards (80ms/tick):
/// frame 0 anchors the completed header + arrival rail glow, then smoothly
/// unfolds body/diff rows into the settled card without ever clipping the
/// card's bottom frame.
fn unfold_visible_body(age: usize, body_rows: usize) -> usize {
    if body_rows == 0 {
        return 0;
    }
    let shown = match age {
        0 => 0,
        1 => 2,
        2 => 4,
        3 => 7,
        4 => 11,
        n => 11 + (n - 4) * 5,
    };
    shown.min(body_rows)
}

/// Whether `line` is a card blank padding/separator row (`│` followed only by
/// spaces on `bg_surface()`).
fn is_card_blank_row(line: &Line<'_>) -> bool {
    let Some(first) = line.spans.first() else {
        return false;
    };
    if first.content.as_ref() != "│" {
        return false;
    }
    line.spans
        .iter()
        .skip(1)
        .all(|s| s.content.chars().all(|c| c == ' '))
}

/// Compute `(unfold_header_rows, unfold_footer_rows)` for a rendered item.
/// Boxed tool cards always begin with top blank padding + header rows and end
/// with bottom blank padding + trailing canvas gap (`2` footer rows).
fn completed_card_unfold_bounds(lines: &[Line<'_>]) -> (usize, usize) {
    let total = lines.len();
    if total < 4
        || !is_card_blank_row(&lines[0])
        || !is_card_blank_row(&lines[total - 2])
        || !lines[total - 1].spans.is_empty()
    {
        return (total, 0);
    }
    let footer_rows = 2;
    let body_end = total - footer_rows;
    // The header runs from row 1 up to the first blank separator row (or the
    // bottom padding row when the card has no body).
    let header_end = (1..body_end)
        .find(|&idx| is_card_blank_row(&lines[idx]))
        .unwrap_or(body_end);
    (header_end, footer_rows)
}

/// Clone `line` with its leading `"│"` rail span recolored to `rail_color`.
fn recolor_card_rail(line: &Line<'static>, rail_color: Color) -> Line<'static> {
    let Some(first) = line.spans.first() else {
        return line.clone();
    };
    if first.content.as_ref() != "│" {
        return line.clone();
    }
    let mut spans = line.spans.clone();
    spans[0].style = spans[0].style.fg(rail_color);
    Line::from(spans)
}

/// Emit a cached active-turn item, applying smooth card unfolding and a brief
/// top-to-bottom left-rail settlement glow when the item just arrived.
fn emit_cached_active_item(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    entry: &crate::commands::chat::tui::state::ActiveTurnItemCache,
    spinner_tick: usize,
) {
    let base = out.len();
    let Some(start) = entry
        .arrived_at_tick
        .filter(|_| spinner_tick > 0 && !crate::commands::chat::tui::reduced_motion())
    else {
        out.extend(entry.lines.iter().cloned());
        for (rel, target) in &entry.hit_targets {
            hit_targets.push((base + rel, target.clone()));
        }
        return;
    };

    let age = spinner_tick.saturating_sub(start);
    let total = entry.lines.len();
    let header = entry.unfold_header_rows.min(total);
    let footer = entry.unfold_footer_rows.min(total.saturating_sub(header));
    let body_total = total.saturating_sub(header + footer);
    let visible_body = unfold_visible_body(age, body_total);
    let still_unfolding = visible_body < body_total;
    const SETTLE_TICKS: usize = 5;
    let rail_settling = entry.arrival_accent.is_some() && age < SETTLE_TICKS;

    if !still_unfolding && !rail_settling {
        out.extend(entry.lines.iter().cloned());
        for (rel, target) in &entry.hit_targets {
            hit_targets.push((base + rel, target.clone()));
        }
        return;
    }

    let footer_start = total - footer;
    let emitted_card_rows = header + visible_body + footer.saturating_sub(1);
    let accent = entry.arrival_accent;

    let mut emit_row = |src_idx: usize, pos_in_card: usize| {
        let line = &entry.lines[src_idx];
        let tinted = accent.and_then(|acc| {
            if still_unfolding || age <= 1 {
                Some(acc)
            } else {
                // Smooth top-to-bottom wipe off the card during ticks 2..5.
                let wipe_rows = (age.saturating_sub(1) * emitted_card_rows.max(1)) / 3;
                if pos_in_card >= wipe_rows {
                    Some(acc)
                } else {
                    None
                }
            }
        });
        match tinted {
            Some(c) => out.push(recolor_card_rail(line, c)),
            None => out.push(line.clone()),
        }
    };

    let mut pos = 0usize;
    for src_idx in 0..(header + visible_body) {
        emit_row(src_idx, pos);
        pos += 1;
    }
    for src_idx in footer_start..total {
        emit_row(src_idx, pos);
        pos += 1;
    }

    for (rel, target) in &entry.hit_targets {
        if *rel < header + visible_body {
            hit_targets.push((base + rel, target.clone()));
        } else if *rel >= footer_start {
            let mapped = header + visible_body + (*rel - footer_start);
            hit_targets.push((base + mapped, target.clone()));
        }
    }
}

pub(crate) fn build_chrome_lines(
    st: &TuiState,
    snap: &TuiLiveSnapshot,
    in_flight_tools: &[crate::commands::chat::render::TurnProcessItem],
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    // The launch-time update no longer spawns a landing/chrome line: it opens
    // the `UpdateAvailable` popup, and the settings row morphs in place.
    if let Some(ref err) = snap.transient_error {
        lines.push(Line::from(vec![
            Span::styled("✖ ", Style::default().fg(red_err()).bg(bg_canvas())),
            Span::styled(
                truncate_str(&strip_ansi(err), width.saturating_sub(3)),
                Style::default().fg(red_err()).bg(bg_canvas()),
            ),
        ]));
    }
    // No compaction or memory-distillation row here: folds draw as cards in the
    // conversation (`push_compaction_running_card`), and background memory saving
    // runs silently (the subtle footer badge remains while active).
    for (storage, name, detail, status) in &snap.memory_notices {
        let status_color = match status.as_str() {
            "saved" => green_ok(),
            "updated" => yellow_warn(),
            "deleted" => red_err(),
            "merged" => cyan_link(),
            _ => text_muted(),
        };
        let (icon, storage_color) = if storage == "note" {
            ("📝 ", note_accent())
        } else {
            ("🧠 ", cyan_link())
        };
        let max_name_len = 32.min(width.saturating_sub(20));
        let short_name = truncate_str(name, max_name_len);
        let mut spans = vec![
            Span::styled(icon, Style::default().bg(bg_canvas())),
            Span::styled(
                format!("{storage} "),
                Style::default().fg(storage_color).bg(bg_canvas()),
            ),
            Span::styled(
                short_name.to_string(),
                Style::default()
                    .fg(text_primary())
                    .add_modifier(Modifier::BOLD)
                    .bg(bg_canvas()),
            ),
            Span::styled(
                format!(" {status}"),
                Style::default().fg(status_color).bg(bg_canvas()),
            ),
        ];
        if let Some(ref d) = detail {
            let used_w = 3 + storage.width() + 1 + short_name.width() + 1 + status.width() + 2;
            let avail = width.saturating_sub(used_w);
            if avail >= 8 {
                spans.push(Span::styled(
                    format!(": {}", truncate_str(d, avail)),
                    Style::default().fg(text_muted()).bg(bg_canvas()),
                ));
            }
        }
        lines.push(Line::from(spans));
    }
    if !st.queue.is_empty() {
        let n = st.queue.len();
        // Name the state and show what is actually waiting: the first queued
        // message (truncated to the row), plus a `+N more` tail when there are
        // several. A bare count forced the user to guess which message waited.
        let next = st.queue.front().map(|s| s.trim()).unwrap_or("");
        let n_word = if n == 1 {
            "1 queued".to_string()
        } else {
            format!("{n} queued")
        };
        let mut spans = vec![
            Span::styled("⏸ ", Style::default().fg(yellow_warn()).bg(bg_canvas())),
            Span::styled(
                n_word,
                Style::default()
                    .fg(yellow_warn())
                    .bg(bg_canvas())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " — will run next",
                Style::default().fg(text_muted()).bg(bg_canvas()),
            ),
        ];
        if !next.is_empty() {
            let used = spans.iter().map(|s| s.content.width()).sum::<usize>();
            // Room for ": first-line" plus the "+N more" tail.
            let tail_w = if n > 1 {
                format!(" (+{} more)", n - 1).width()
            } else {
                0
            };
            let avail = width.saturating_sub(used + 2 + tail_w).saturating_sub(1);
            if avail >= 4 {
                spans.push(Span::styled(
                    ": ".to_string(),
                    Style::default().fg(text_dim()).bg(bg_canvas()),
                ));
                spans.push(Span::styled(
                    truncate_str(next, avail),
                    Style::default().fg(text_muted()).bg(bg_canvas()),
                ));
                if n > 1 {
                    spans.push(Span::styled(
                        format!(" (+{} more)", n - 1),
                        Style::default().fg(text_dim()).bg(bg_canvas()),
                    ));
                }
            }
        }
        lines.push(Line::from(spans));
    }
    if let Some(armed_at) = st.ctrl_c_armed {
        if armed_at.elapsed().as_secs() < 2 {
            lines.push(Line::from(Span::styled(
                "Press Ctrl+C again to exit Luna",
                Style::default().fg(yellow_warn()).bg(bg_canvas()),
            )));
        }
    }
    if let Some(armed_at) = st.esc_armed {
        if armed_at.elapsed().as_secs() < 2 {
            lines.push(Line::from(Span::styled(
                "Press Esc again to stop the agent",
                Style::default().fg(yellow_warn()).bg(bg_canvas()),
            )));
        }
    }
    if let Some((message, at)) = &st.selection_notice {
        if at.elapsed().as_secs() < 3 {
            lines.push(Line::from(vec![
                Span::styled("✓ ", Style::default().fg(green_ok()).bg(bg_canvas())),
                Span::styled(
                    truncate_str(message, width.saturating_sub(3)),
                    Style::default().fg(green_ok()).bg(bg_canvas()),
                ),
            ]));
        }
    }
    // The live "Luna: …" status is the LAST chrome row, pinned directly above
    // the composer. It used to be the last line of the scrollable active-turn
    // transcript, so every tool card / thinking block / prose item appended
    // above it pushed it down the screen (the transcript is top-aligned until
    // it fills the viewport). As the final chrome row it sits at a fixed
    // offset from the composer — the transcript + chrome heights sum to a
    // constant — so appends above it never move it, and the `MAX_CHROME_ROWS`
    // tail-slice keeps it visible even when other notices crowd the strip.
    // Shown only in the idle gaps of a turn: no reasoning, no streaming
    // content, and no running tool call (those render in the transcript).
    if st.is_turn_active()
        && snap.content.trim().is_empty()
        && snap.reasoning.trim().is_empty()
        && snap.activity_call.is_none()
    {
        let spinner = crate::commands::chat::tui::appearance::spinner_frame(st.spinner_tick);
        let status = luna_thinking_line(
            snap,
            in_flight_tools,
            st.spinner_tick,
            st.turn_start.elapsed().as_secs_f32(),
        );
        let rail_color = running_rail_color(0, 4, st.spinner_tick);
        lines.push(Line::from(vec![
            Span::styled("  │ ", Style::default().fg(rail_color).bg(bg_canvas())),
            Span::styled(
                format!("{spinner} {status}"),
                Style::default().fg(thinking_accent()).bg(bg_canvas()),
            ),
        ]));
    }
    lines
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_single_settled_turn(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    idx: usize,
    turn: &crate::commands::chat::render::TurnRecord,
    meta: Option<&TurnMeta>,
    process_expanded: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    expanded_thinking: &std::collections::HashSet<(usize, usize)>,
    expanded_tools: &std::collections::HashSet<(usize, usize)>,
    expanded_turns: &std::collections::HashSet<usize>,
    collapsed_turns: &std::collections::HashSet<usize>,
    fallback_mode: &str,
    fallback_model: &str,
    width: usize,
    card_inner_w: usize,
) {
    render_single_settled_turn_with_jobs(
        out,
        hit_targets,
        idx,
        turn,
        meta,
        process_expanded,
        auto_hide_thinking,
        block_limit,
        expanded_thinking,
        expanded_tools,
        expanded_turns,
        collapsed_turns,
        fallback_mode,
        fallback_model,
        width,
        card_inner_w,
        &[],
        None,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_single_settled_turn_with_jobs(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    idx: usize,
    turn: &crate::commands::chat::render::TurnRecord,
    meta: Option<&TurnMeta>,
    process_expanded: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    expanded_thinking: &std::collections::HashSet<(usize, usize)>,
    expanded_tools: &std::collections::HashSet<(usize, usize)>,
    expanded_turns: &std::collections::HashSet<usize>,
    collapsed_turns: &std::collections::HashSet<usize>,
    fallback_mode: &str,
    fallback_model: &str,
    width: usize,
    card_inner_w: usize,
    active_jobs: &[crate::commands::chat::ui::ActiveBackgroundJob],
    spinner_tick: Option<usize>,
) {
    let mut local_todo = harness_core::tools::todo::TodoSnapshot::default();
    render_single_settled_turn_with_todo(
        out,
        hit_targets,
        idx,
        turn,
        meta,
        process_expanded,
        auto_hide_thinking,
        block_limit,
        expanded_thinking,
        expanded_tools,
        expanded_turns,
        collapsed_turns,
        fallback_mode,
        fallback_model,
        width,
        card_inner_w,
        active_jobs,
        spinner_tick,
        &mut local_todo,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_single_settled_turn_with_todo(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    idx: usize,
    turn: &crate::commands::chat::render::TurnRecord,
    meta: Option<&TurnMeta>,
    process_expanded: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    expanded_thinking: &std::collections::HashSet<(usize, usize)>,
    expanded_tools: &std::collections::HashSet<(usize, usize)>,
    expanded_turns: &std::collections::HashSet<usize>,
    collapsed_turns: &std::collections::HashSet<usize>,
    fallback_mode: &str,
    fallback_model: &str,
    width: usize,
    card_inner_w: usize,
    active_jobs: &[crate::commands::chat::ui::ActiveBackgroundJob],
    spinner_tick: Option<usize>,
    todo_state: &mut harness_core::tools::todo::TodoSnapshot,
    todo_collapsed: bool,
) {
    let is_compaction = turn.user_query == "Compaction" || turn.user_query == "/compact";
    // A replayed auto-compaction checkpoint is a lone `__compaction__` marker
    // turn (empty query/reply). It renders through the normal turn path below
    // so it lands inside the turn's Process block instead of as a stray line
    // between turns.
    let is_checkpoint =
        turn.tool_items.len() == 1 && turn.tool_items.first().is_some_and(|it| it.is_compaction());
    // 1. User message card (`#1e1e20` + coral `▎` left bar). Harness-owned
    // background-completion resume turns use the compact arrow-down notice
    // instead of a user box. A compaction turn has no user card: it renders
    // below as one card with its summary inside it.
    if !is_compaction
        && !turn.user_query.trim().is_empty()
        && !push_background_resume_notice_if_sentinel(out, &turn.user_query, width, card_inner_w)
    {
        push_user_card(out, &turn.user_query, width, card_inner_w);
        out.push(Line::default());
    }

    // 2 & 3. Chronological reasoning, prose, & OpenCode tool cards (clickable, or Ctrl+O to toggle all)
    render_completed_turn_process_with_todo(
        out,
        hit_targets,
        idx,
        turn,
        process_expanded,
        auto_hide_thinking,
        block_limit,
        expanded_thinking,
        expanded_tools,
        expanded_turns,
        collapsed_turns,
        width,
        card_inner_w,
        active_jobs,
        spinner_tick,
        todo_state,
        todo_collapsed,
    );

    // 4. Assistant reply (markdown, or verbatim for slash command output). A compaction
    // turn's reply is the folded summary, rendered inside its card instead.
    let display_reply = reply_for_display(&turn.reply);
    if is_compaction {
        push_compaction_card(out, hit_targets, display_reply, width, card_inner_w);
    } else if is_checkpoint {
        // The checkpoint's summary lives in the marker's output; per the
        // requested design only the marker line itself renders here.
        let _ = display_reply;
    } else if !display_reply.trim().is_empty() {
        if !turn.reasoning.as_deref().unwrap_or("").is_empty() || !turn.tool_items.is_empty() {
            out.push(Line::default());
        }
        let (rendered, code_blocks) = if turn.command_output {
            (render_verbatim(display_reply, card_inner_w), Vec::new())
        } else {
            render_markdown_with_code(display_reply, card_inner_w)
        };
        let md_base = out.len();
        for mline in rendered {
            let mut spans = vec![Span::styled("  ", Style::default().bg(bg_canvas()))];
            spans.extend(mline.spans);
            out.push(Line::from(spans));
        }
        for block in code_blocks {
            hit_targets.push((
                md_base + block.first_line,
                TranscriptClickTarget::CopyCodeBlock(block.code),
            ));
        }
    }

    // 5. Turn footer (`Build · Model Name · 8:46:12pm → 8:47:03pm · 51s ·
    //     13.5k tok (↑12.1k ↓1.4k) · 5 rounds · 27.4 tok/s · +a/-d`).
    // Live-settled turns carry `TurnStats` (captured before the settle
    // replay dropped the event payload); replayed turns have none and keep
    // the bare `Mode · Model` footer. Parts come from the shared
    // `turn_footer_parts` so this line and the classic REPL's cannot drift.
    let stats = if turn.command_output {
        None
    } else {
        meta.and_then(|m| m.stats.as_ref()).or(turn.stats.as_ref())
    };
    let mode_str = if is_compaction {
        "Compacted"
    } else if is_checkpoint {
        "Context compacted"
    } else {
        meta.map(|m| m.mode.as_str()).unwrap_or(fallback_mode)
    };
    // The footer keeps the mode's coral instead of the warning yellow: the divider above is
    // muted, and a yellow "Compacted" would reintroduce the alarm the redesign removed.
    let mode_color = if is_compaction || is_checkpoint {
        accent_coral()
    } else {
        mode_accent(mode_str)
    };
    let model_raw = meta.map(|m| m.model.as_str()).unwrap_or(fallback_model);
    let model_disp = friendly_model_name(model_raw);
    let dur_secs = stats
        .map(|s| s.duration)
        .unwrap_or(turn.duration)
        .as_secs_f64();
    // Replayed turns carry no measured duration (`Duration::ZERO` rebuilt from history):
    // show nothing rather than a fake `0.0s` a resumed session would contradict.
    let dur_part = if dur_secs <= 0.0 {
        String::new()
    } else if dur_secs < 60.0 {
        format!(" · {dur_secs:.1}s")
    } else {
        format!(
            " · {}",
            format_elapsed_secs(stats.map(|s| s.duration).unwrap_or(turn.duration).as_secs())
        )
    };

    let mut footer_spans = vec![
        Span::styled("  ", Style::default().bg(bg_canvas())),
        Span::styled(
            mode_str.to_string(),
            Style::default().fg(mode_color).bg(bg_canvas()),
        ),
        Span::styled(
            format!(" · {model_disp}{dur_part}"),
            Style::default().fg(text_muted()).bg(bg_canvas()),
        ),
    ];
    if let Some(stats) = stats {
        use crate::commands::chat::render::FooterPart;
        for part in crate::commands::chat::render::turn_footer_parts(stats) {
            // Duration already rendered above from the same measurement;
            // skip the duplicate part here.
            if matches!(part, FooterPart::Duration(_)) {
                continue;
            }
            footer_spans.push(Span::styled(
                format!(" · {}", part.as_text()),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            ));
        }
        // Cancelled/interrupted turns know their clock but not their
        // tokens: mark them so they never read as completed (classic parity).
        // `Some(0)` is the remote wire's unreported default (see
        // `TurnStats::total_tokens`), so it counts as unknown here too —
        // otherwise an unreported remote settle reads as a completed
        // zero-token turn in the TUI while the classic footer stays bare.
        let tokens_unknown = |t: Option<u32>| t.is_none_or(|n| n == 0);
        if tokens_unknown(stats.prompt_tokens)
            && tokens_unknown(stats.completion_tokens)
            && stats.duration > std::time::Duration::ZERO
        {
            footer_spans.push(Span::styled(
                " · interrupted",
                Style::default().fg(text_dim()).bg(bg_canvas()),
            ));
        }
    } else if let Some(toks) = meta.and_then(|m| m.output_tokens) {
        // Legacy path: completion tokens without full stats (older meta).
        if dur_secs > 0.05 && toks > 0 {
            let tps = toks as f64 / dur_secs;
            footer_spans.push(Span::styled(
                format!(" · {tps:.1} tok/s"),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            ));
        }
    }
    let (turn_added, turn_deleted) = crate::commands::chat::render::turn_diff_counts(turn);
    if turn_added > 0 || turn_deleted > 0 {
        footer_spans.push(Span::styled(
            " · ",
            Style::default().fg(text_muted()).bg(bg_canvas()),
        ));
        footer_spans.push(Span::styled(
            format!("+{turn_added}"),
            Style::default().fg(green_ok()).bg(bg_canvas()),
        ));
        footer_spans.push(Span::styled(" ", Style::default().bg(bg_canvas())));
        footer_spans.push(Span::styled(
            format!("-{turn_deleted}"),
            Style::default().fg(red_err()).bg(bg_canvas()),
        ));
    }
    // Width-aware footer with explicit drop priority, lowest value first:
    // 1) the whole diff segment (` · +a -d`) as ONE unit — popping raw tail
    //    spans could leave a lone `+2` with deletions silently gone;
    // 2) tail spans (averages, then rates). A dropped span may orphan its
    //    " · " separator, which goes with it. `width` is the card width.
    let max_w = width.saturating_sub(2);
    let mut total: usize = footer_spans.iter().map(|s| s.content.width()).sum();
    if total > max_w && turn_added + turn_deleted > 0 {
        // Diff segment is the last 4 spans: " · ", "+a", " ", "-d".
        let n = footer_spans.len();
        if n >= 4 {
            let seg: Vec<_> = footer_spans.drain(n - 4..).collect();
            total -= seg.iter().map(|s| s.content.width()).sum::<usize>();
        }
    }
    while total > max_w && footer_spans.len() > 3 {
        let Some(dropped) = footer_spans.pop() else {
            break;
        };
        total -= dropped.content.width();
        if matches!(footer_spans.last().map(|s| s.content.as_ref()), Some(" · ")) {
            if let Some(sep) = footer_spans.pop() {
                total -= sep.content.width();
            }
        }
    }
    if total > max_w {
        // Ellipsis-truncate the joined line as a last resort (mode/model
        // segment only survives at extreme widths).
        let joined: String = footer_spans.iter().map(|s| s.content.as_ref()).collect();
        let cut = crate::commands::chat::render::truncate_to_cells(&joined, max_w.max(1));
        footer_spans = vec![Span::styled(
            cut,
            Style::default().fg(text_muted()).bg(bg_canvas()),
        )];
    }
    out.push(Line::default());
    out.push(Line::from(footer_spans));
    out.push(Line::default());
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn ensure_settled_transcript(
    st: &mut TuiState,
    info: &FooterInfo<'_>,
    width: usize,
    card_inner_w: usize,
) {
    ensure_settled_transcript_with_jobs(st, info, width, card_inner_w, &[], 0);
}

fn any_turn_has_active_bg_job(
    turns: &[crate::commands::chat::render::TurnRecord],
    active_jobs: &[crate::commands::chat::ui::ActiveBackgroundJob],
) -> bool {
    if active_jobs.is_empty() {
        return false;
    }
    turns.iter().any(|t| {
        t.tool_items.iter().any(|item| {
            parse_backgrounded_job_id(item).is_some_and(|id| active_jobs.iter().any(|j| j.id == id))
        })
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn ensure_settled_transcript_with_jobs(
    st: &mut TuiState,
    info: &FooterInfo<'_>,
    width: usize,
    card_inner_w: usize,
    active_jobs: &[crate::commands::chat::ui::ActiveBackgroundJob],
    spinner_tick: usize,
) {
    ensure_settled_transcript_with_jobs_and_todo(
        st,
        info,
        width,
        card_inner_w,
        active_jobs,
        spinner_tick,
        false,
    );
}

pub(crate) fn ensure_settled_transcript_with_jobs_and_todo(
    st: &mut TuiState,
    info: &FooterInfo<'_>,
    width: usize,
    card_inner_w: usize,
    active_jobs: &[crate::commands::chat::ui::ActiveBackgroundJob],
    spinner_tick: usize,
    todo_collapsed: bool,
) {
    let has_active_bg_jobs = any_turn_has_active_bg_job(&st.turns, active_jobs);
    let cache_valid = st.settled_cache.session_id == info.session_id
        && st.settled_cache.width == width
        && st.settled_cache.card_inner_w == card_inner_w
        && st.settled_cache.process_expanded == st.process_expanded
        && st.settled_cache.auto_hide_thinking == st.auto_hide_thinking
        && st.settled_cache.block_limit == st.block_limit
        && st.settled_cache.theme == crate::commands::chat::tui::theme::active_theme()
        && st.settled_cache.theme_variant == crate::commands::chat::tui::theme::active_variant()
        && st.settled_cache.expanded_thinking == st.expanded_thinking
        && st.settled_cache.expanded_tools == st.expanded_tools
        && st.settled_cache.expanded_turns == st.expanded_turns
        && st.settled_cache.collapsed_turns == st.collapsed_turns
        && st.settled_cache.todo_collapsed == todo_collapsed
        && !has_active_bg_jobs
        && !st.settled_cache.has_active_bg_jobs;

    if cache_valid && st.settled_cache.turns_len == st.turns.len() {
        return;
    }

    let start_idx = if cache_valid && st.turns.len() > st.settled_cache.turns_len {
        st.settled_cache.turns_len
    } else {
        st.settled_cache.session_id = info.session_id.to_string();
        st.settled_cache.width = width;
        st.settled_cache.card_inner_w = card_inner_w;
        st.settled_cache.process_expanded = st.process_expanded;
        st.settled_cache.auto_hide_thinking = st.auto_hide_thinking;
        st.settled_cache.block_limit = st.block_limit;
        st.settled_cache.theme = crate::commands::chat::tui::theme::active_theme();
        st.settled_cache.theme_variant = crate::commands::chat::tui::theme::active_variant();
        st.settled_cache.expanded_thinking = st.expanded_thinking.clone();
        st.settled_cache.expanded_tools = st.expanded_tools.clone();
        st.settled_cache.expanded_turns = st.expanded_turns.clone();
        st.settled_cache.collapsed_turns = st.collapsed_turns.clone();
        st.settled_cache.todo_collapsed = todo_collapsed;
        st.settled_cache.has_active_bg_jobs = has_active_bg_jobs;
        st.settled_cache.lines.clear();
        st.settled_cache.hit_targets.clear();
        st.settled_cache.turn_starts.clear();
        st.settled_cache.turns_len = 0;
        0
    };

    let fallback_mode = st.mode.label().to_string();
    let fallback_model = info.model.to_string();
    let mut todo_state = fold_todo_snapshot_through_turns(&st.turns[..start_idx]);

    for idx in start_idx..st.turns.len() {
        st.settled_cache
            .turn_starts
            .push(st.settled_cache.lines.len());
        let turn = &st.turns[idx];
        let meta = st.turn_meta.get(idx).cloned();
        render_single_settled_turn_with_todo(
            &mut st.settled_cache.lines,
            &mut st.settled_cache.hit_targets,
            idx,
            turn,
            meta.as_ref(),
            st.process_expanded,
            st.auto_hide_thinking,
            st.block_limit,
            &st.expanded_thinking,
            &st.expanded_tools,
            &st.expanded_turns,
            &st.collapsed_turns,
            &fallback_mode,
            &fallback_model,
            width,
            card_inner_w,
            active_jobs,
            Some(spinner_tick),
            &mut todo_state,
            todo_collapsed,
        );
    }
    st.settled_cache.turns_len = st.turns.len();
    st.settled_cache.has_active_bg_jobs = has_active_bg_jobs;
}

pub(crate) fn build_active_and_notice_lines(
    st: &mut TuiState,
    snap: &TuiLiveSnapshot,
    info: &FooterInfo<'_>,
    width: usize,
    card_inner_w: usize,
    pty_pane_open: bool,
) -> (
    Vec<Line<'static>>,
    Vec<Line<'static>>,
    Vec<(usize, TranscriptClickTarget)>,
) {
    let turn_active = st.is_turn_active();
    let mut notice_lines: Vec<Line<'static>> = Vec::new();

    // A fold in flight is a card in the conversation — after the settled turns and
    // before whatever is streaming next — never a chrome row above the composer.
    // It rides the uncached notice lines so the spinner and elapsed time animate
    // every frame, including between turns (a manual `/compact` has no active turn).
    if let Some((forced, secs)) = snap.compacting {
        push_compaction_running_card(&mut notice_lines, forced, secs, st.spinner_tick, width);
        notice_lines.push(Line::default());
    }

    let mut active_lines: Vec<Line<'static>> = Vec::new();
    let mut active_hit_targets: Vec<(usize, TranscriptClickTarget)> = Vec::new();

    if turn_active {
        // `/continue` is a wake-up command, not a user message: keep it out
        // of the transcript and just let the resumed turn stream.
        if !st.current_query.trim().is_empty()
            && st.current_query.trim() != "/continue"
            && !push_background_resume_notice_if_sentinel(
                &mut active_lines,
                &st.current_query,
                width,
                card_inner_w,
            )
        {
            push_user_card(&mut active_lines, &st.current_query, width, card_inner_w);
            active_lines.push(Line::default());
        }

        let mut initial_todo = fold_todo_snapshot_through_turns(&st.turns);
        render_active_turn_process_inner(
            &mut active_lines,
            &mut active_hit_targets,
            &mut st.live_content_cache,
            &mut st.live_reasoning_cache,
            &mut st.active_item_cache,
            snap,
            info.in_flight_tools,
            st.process_expanded,
            st.auto_hide_thinking,
            st.block_limit,
            &st.expanded_live_thinking,
            &st.expanded_live_tools,
            st.live_thinking_view,
            st.spinner_tick,
            st.turn_start.elapsed().as_secs_f32(),
            width,
            card_inner_w,
            pty_pane_open,
            st.scroll_from_bottom > 0,
            &mut initial_todo,
            snap.todo_collapsed,
        );
        active_lines.push(Line::default());
    }

    (notice_lines, active_lines, active_hit_targets)
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_completed_turn_process(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    turn_idx: usize,
    turn: &crate::commands::chat::render::TurnRecord,
    process_expanded: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    expanded_thinking: &std::collections::HashSet<(usize, usize)>,
    expanded_tools: &std::collections::HashSet<(usize, usize)>,
    expanded_turns: &std::collections::HashSet<usize>,
    collapsed_turns: &std::collections::HashSet<usize>,
    width: usize,
    card_inner_w: usize,
) {
    render_completed_turn_process_with_jobs(
        out,
        hit_targets,
        turn_idx,
        turn,
        process_expanded,
        auto_hide_thinking,
        block_limit,
        expanded_thinking,
        expanded_tools,
        expanded_turns,
        collapsed_turns,
        width,
        card_inner_w,
        &[],
        None,
    );
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_completed_turn_process_with_jobs(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    turn_idx: usize,
    turn: &crate::commands::chat::render::TurnRecord,
    process_expanded: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    expanded_thinking: &std::collections::HashSet<(usize, usize)>,
    expanded_tools: &std::collections::HashSet<(usize, usize)>,
    expanded_turns: &std::collections::HashSet<usize>,
    collapsed_turns: &std::collections::HashSet<usize>,
    width: usize,
    card_inner_w: usize,
    active_jobs: &[crate::commands::chat::ui::ActiveBackgroundJob],
    spinner_tick: Option<usize>,
) {
    let mut local_todo = harness_core::tools::todo::TodoSnapshot::default();
    render_completed_turn_process_with_todo(
        out,
        hit_targets,
        turn_idx,
        turn,
        process_expanded,
        auto_hide_thinking,
        block_limit,
        expanded_thinking,
        expanded_tools,
        expanded_turns,
        collapsed_turns,
        width,
        card_inner_w,
        active_jobs,
        spinner_tick,
        &mut local_todo,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_completed_turn_process_with_todo(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    turn_idx: usize,
    turn: &crate::commands::chat::render::TurnRecord,
    process_expanded: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    expanded_thinking: &std::collections::HashSet<(usize, usize)>,
    expanded_tools: &std::collections::HashSet<(usize, usize)>,
    expanded_turns: &std::collections::HashSet<usize>,
    collapsed_turns: &std::collections::HashSet<usize>,
    width: usize,
    card_inner_w: usize,
    active_jobs: &[crate::commands::chat::ui::ActiveBackgroundJob],
    spinner_tick: Option<usize>,
    todo_state: &mut harness_core::tools::todo::TodoSnapshot,
    todo_collapsed: bool,
) {
    let has_reasoning = turn
        .reasoning
        .as_ref()
        .map(|r| !r.trim().is_empty())
        .unwrap_or(false)
        || turn.tool_items.iter().any(|it| it.is_thinking());
    let tool_items: Vec<_> = turn
        .tool_items
        .iter()
        .filter(|it| {
            !it.is_thinking()
                && !it.is_assistant_text()
                && !it.is_user_message()
                && !it.is_compaction()
        })
        .collect();
    let has_tools = !turn.tools.is_empty() || !tool_items.is_empty();
    // A lone compaction checkpoint has no tools to count; its Process block
    // below exists only to hold the marker line inside the turn.
    let is_checkpoint =
        turn.tool_items.len() == 1 && turn.tool_items.first().is_some_and(|it| it.is_compaction());
    if !has_reasoning && !has_tools && !is_checkpoint {
        return;
    }

    let has_active_bg_job = !active_jobs.is_empty()
        && tool_items.iter().any(|item| {
            parse_backgrounded_job_id(item).is_some_and(|id| active_jobs.iter().any(|j| j.id == id))
        });
    let is_turn_expanded = if process_expanded || has_active_bg_job {
        !collapsed_turns.contains(&turn_idx)
    } else {
        expanded_turns.contains(&turn_idx)
    };
    if !is_turn_expanded {
        // Still advance the replayed todo state across collapsed turns so
        // later expanded turns see the true list.
        for item in &turn.tool_items {
            if item.tool_name == "todo_list" && !item.is_error {
                let _ = apply_todo_call_output(todo_state, item);
            }
        }
    }

    let tool_names: Vec<String> = if !turn.tools.is_empty() {
        turn.tools.iter().map(|t| t.name.clone()).collect()
    } else {
        tool_items.iter().map(|it| it.tool_name.clone()).collect()
    };
    let tools_count = if !turn.tools.is_empty() {
        turn.tools.len()
    } else {
        tool_items.len()
    };

    let glyph = if is_turn_expanded { "▼" } else { "▶" };
    let hint = if is_turn_expanded {
        " · Ctrl+O to collapse"
    } else {
        " · Ctrl+O to expand"
    };

    // Shared with the classic REPL header (`format_process_header_for_width`):
    // full meta when it fits the card, else compact count-only meta, else
    // glyph/label/hint — never an over-wide line at narrow widths.
    let plain_header = |meta: &str| -> String { format!("{glyph} Process{meta}{hint}") };
    let full_meta = crate::commands::chat::render::process_header_parts(
        tools_count,
        &tool_names,
        Some(turn.duration),
        has_reasoning,
    );
    let max_header_w = card_inner_w.saturating_sub(2);
    let meta = if dialoguer::console::measure_text_width(&plain_header(&full_meta)) <= max_header_w
    {
        full_meta
    } else {
        let mut compact_parts = Vec::new();
        if tools_count > 0 {
            compact_parts.push(if tools_count == 1 {
                "1 tool".to_string()
            } else {
                format!("{tools_count} tools")
            });
        }
        let compact_meta = if compact_parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", compact_parts.join(" · "))
        };
        if dialoguer::console::measure_text_width(&plain_header(&compact_meta)) <= max_header_w {
            compact_meta
        } else {
            String::new()
        }
    };

    let header_idx = out.len();
    out.push(Line::from(vec![
        Span::styled("  ", Style::default().bg(bg_canvas())),
        Span::styled(
            glyph,
            Style::default()
                .fg(cyan_link())
                .add_modifier(Modifier::BOLD)
                .bg(bg_canvas()),
        ),
        Span::styled(
            " Process",
            Style::default()
                .fg(text_primary())
                .add_modifier(Modifier::BOLD)
                .bg(bg_canvas()),
        ),
        Span::styled(meta, Style::default().fg(text_muted()).bg(bg_canvas())),
        Span::styled(hint, Style::default().fg(text_dim()).bg(bg_canvas())),
    ]));
    hit_targets.push((
        header_idx,
        TranscriptClickTarget::ToggleTurnProcess(turn_idx),
    ));
    out.push(Line::default());

    if !is_turn_expanded {
        return;
    }

    let mut thinking_idx = 0usize;
    let mut tool_group_idx = 0usize;
    if let Some(ref reasoning) = turn.reasoning {
        let trimmed = reasoning.trim();
        if !trimmed.is_empty() {
            let explicitly_expanded = expanded_thinking.contains(&(turn_idx, thinking_idx));
            let open = !auto_hide_thinking || explicitly_expanded;
            let thinking_limit = if explicitly_expanded {
                None
            } else {
                block_limit
            };
            push_settled_thinking_block(
                out,
                hit_targets,
                trimmed,
                None,
                open,
                thinking_limit,
                TranscriptClickTarget::ToggleTurnThinking(turn_idx, thinking_idx),
                card_inner_w,
            );
            thinking_idx += 1;
        }
    }

    for item in turn.tool_items.iter() {
        // `todo_list` calls render as one-line tool rows (the header line
        // names the touched task); the checklist itself lives in the
        // persistent Tasks panel, not in a per-call card in the transcript.
        if item.is_thinking() {
            let trimmed = item.output.trim();
            if !trimmed.is_empty() {
                let explicitly_expanded = expanded_thinking.contains(&(turn_idx, thinking_idx));
                let open = !auto_hide_thinking || explicitly_expanded;
                let thinking_limit = if explicitly_expanded {
                    None
                } else {
                    block_limit
                };
                push_settled_thinking_block(
                    out,
                    hit_targets,
                    trimmed,
                    item.duration_secs,
                    open,
                    thinking_limit,
                    TranscriptClickTarget::ToggleTurnThinking(turn_idx, thinking_idx),
                    card_inner_w,
                );
                thinking_idx += 1;
            }
        } else if item.is_assistant_text() {
            let trimmed = item.output.trim();
            if !trimmed.is_empty() {
                let (rendered, code_blocks) = render_markdown_with_code(trimmed, card_inner_w);
                let md_base = out.len();
                for mline in rendered {
                    let mut spans = vec![Span::styled("  ", Style::default().bg(bg_canvas()))];
                    spans.extend(mline.spans);
                    out.push(Line::from(spans));
                }
                for block in code_blocks {
                    hit_targets.push((
                        md_base + block.first_line,
                        TranscriptClickTarget::CopyCodeBlock(block.code),
                    ));
                }
                out.push(Line::default());
            }
        } else if item.is_user_message() {
            let trimmed = item.output.trim();
            if !trimmed.is_empty() {
                let explicitly_expanded = expanded_thinking.contains(&(turn_idx, thinking_idx));
                let limit = if explicitly_expanded {
                    None
                } else {
                    block_limit
                };
                let tag = user_message_card_tag(item);
                push_user_card_capped(
                    out,
                    trimmed,
                    width,
                    card_inner_w,
                    tag,
                    limit,
                    Some((
                        hit_targets,
                        TranscriptClickTarget::ToggleTurnThinking(turn_idx, thinking_idx),
                    )),
                );
                out.push(Line::default());
                thinking_idx += 1;
            }
        } else if item.is_compaction() {
            // Auto-compaction checkpoint inside the Process block: only the
            // marker line renders (never the folded summary output), in the
            // same muted style as other process rows.
            out.push(Line::from(Span::styled(
                format!("  {}", item.call_formatted),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            )));
            out.push(Line::default());
        } else if item.is_subagent_finished() || item.is_job_finished() {
            let explicitly_expanded = expanded_thinking.contains(&(turn_idx, thinking_idx));
            let limit = if explicitly_expanded {
                None
            } else {
                block_limit
            };
            push_subagent_finished_card(
                out,
                item.is_error,
                &item.call_formatted,
                item.output.trim(),
                width,
                card_inner_w,
                limit,
                Some((
                    hit_targets,
                    TranscriptClickTarget::ToggleTurnThinking(turn_idx, thinking_idx),
                )),
            );
            out.push(Line::default());
            thinking_idx += 1;
        } else {
            let open = expanded_tools.contains(&(turn_idx, tool_group_idx));
            let click_target =
                subagent_click_target(&item.tool_name, item.arguments.as_ref(), &item.output)
                    .unwrap_or(TranscriptClickTarget::ToggleTurnTools(
                        turn_idx,
                        tool_group_idx,
                    ));
            if let Some(live_job) = parse_backgrounded_job_id(item)
                .and_then(|id| active_jobs.iter().find(|j| j.id == id))
            {
                push_running_tool_card(
                    out,
                    hit_targets,
                    Some(click_target),
                    open,
                    block_limit,
                    &item.tool_name,
                    item.arguments.as_ref(),
                    Some(&item.call_formatted),
                    Some("background"),
                    live_job.elapsed_secs as f32,
                    0,
                    &live_job.tail_lines,
                    spinner_tick.unwrap_or(0),
                    width,
                    card_inner_w,
                );
            } else if item.tool_name == "todo_list" && !item.is_error {
                let changed_ids = apply_todo_call_output(todo_state, item);
                let note = todo_action_note(item);
                push_inline_todo_card(
                    out,
                    hit_targets,
                    &click_target,
                    todo_state,
                    &changed_ids,
                    note.as_ref().map(|(s, c)| (s.as_str(), *c)),
                    todo_collapsed && !open,
                    open,
                    width,
                );
            } else {
                push_completed_tool_card(
                    out,
                    hit_targets,
                    item,
                    open,
                    click_target,
                    block_limit,
                    width,
                    card_inner_w,
                    None,
                );
            }
            tool_group_idx += 1;
        }
    }
}

/// Source bytes worth rendering when only `limit` lines will be shown: enough that the
/// bounded slice still renders at least `limit` lines, but bounded so a long stream does
/// not re-parse an ever-growing buffer on every token.
fn bounded_render_budget(limit: usize) -> usize {
    limit.saturating_mul(2048).max(16_384)
}

/// The last `budget` bytes of `s`, starting at a line boundary when one is in reach.
fn tail_text(s: &str, budget: usize) -> &str {
    if s.len() <= budget {
        return s;
    }
    let mut start = s.len() - budget;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    match s[start..].find('\n') {
        Some(i) => &s[start + i + 1..],
        None => &s[start..],
    }
}

/// The first `budget` bytes of `s`, ending at a line boundary when one is in reach.
fn head_text(s: &str, budget: usize) -> &str {
    if s.len() <= budget {
        return s;
    }
    let mut end = budget;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    match s[..end].rfind('\n') {
        Some(i) => &s[..=i],
        None => &s[..end],
    }
}

/// Everything a completed in-flight item's rendering depends on. Completed items are
/// immutable once their verdict lands, so this fingerprint is stable across the frames
/// of a long turn while the running tail keeps changing below them.
#[allow(clippy::too_many_arguments)]
fn active_item_fingerprint(
    item: &crate::commands::chat::render::TurnProcessItem,
    open_thinking: bool,
    open_tool: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    width: usize,
    card_inner_w: usize,
    theme_hash: u64,
) -> u64 {
    let mut h: u64 = FNV_SEED;
    fnv_str(&mut h, &item.tool_name);
    fnv_str(&mut h, &item.output);
    fnv_str(&mut h, &item.call_formatted);
    fnv_str(&mut h, &item.result_formatted);
    fnv_mix(&mut h, item.is_error as u64);
    fnv_mix(
        &mut h,
        item.duration_secs
            .map(|s| s.to_bits() as u64)
            .unwrap_or(u64::MAX),
    );
    fnv_mix(&mut h, item.output_dropped as u64);
    for diff in &item.diff_lines {
        fnv_str(&mut h, diff);
    }
    if let Some(args) = &item.arguments {
        fnv_json_value(&mut h, args);
    }
    fnv_mix(&mut h, open_thinking as u64);
    fnv_mix(&mut h, open_tool as u64);
    fnv_mix(&mut h, auto_hide_thinking as u64);
    fnv_mix(&mut h, block_limit.map(|l| l as u64).unwrap_or(u64::MAX));
    fnv_mix(&mut h, width as u64);
    fnv_mix(&mut h, card_inner_w as u64);
    fnv_mix(&mut h, theme_hash);
    h
}

/// Allocation-free structural hash of a JSON value, replacing a
/// `serde_json::to_string` + hash per item per frame. Same collision
/// profile for cache-key purposes; object key order is iteration order,
/// matching what items actually store.
fn fnv_json_value(h: &mut u64, v: &serde_json::Value) {
    use serde_json::Value;
    match v {
        Value::Null => fnv_mix(h, 0x4e55_4c4c),
        Value::Bool(b) => fnv_mix(h, *b as u64),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                fnv_mix(h, i as u64);
            } else if let Some(u) = n.as_u64() {
                fnv_mix(h, u);
            } else if let Some(f) = n.as_f64() {
                fnv_mix(h, f.to_bits());
            }
        }
        Value::String(s) => fnv_str(h, s),
        Value::Array(items) => {
            fnv_mix(h, items.len() as u64);
            for item in items {
                fnv_json_value(h, item);
            }
        }
        Value::Object(map) => {
            fnv_mix(h, map.len() as u64);
            for (k, val) in map {
                fnv_str(h, k);
                fnv_json_value(h, val);
            }
        }
    }
}

/// Seconds of turn time per status line: the idle row changes at most once
/// per bucket, so it never flickers on the 80ms animation tick.
const LUNA_STATUS_BUCKET_SECS: f32 = 5.0;

/// Idle-turn status offset: shifts which phrase a given turn starts on, so
/// successive turns never all open on the same first line. It is the global
/// `spinner_tick` at bucket 0 (wrapped into bucket units), which advances
/// across turns while the TUI runs, so each new turn lands mid-pool.
const LUNA_STATUS_OFFSET_SECS_PER_BUCKET: usize = 63;

// ---------------------------------------------------------------------------
// Idle-turn status lines (mixed openings, each with a matching emoticon)
//
// The idle row (no reasoning, no content, no active call) used to show a
// running turn timer. It now shows a short rotating status phrase instead:
// task-aware when a tool or delegate is obviously in flight, varied generic
// lines otherwise. Openings deliberately vary -- "Luna is ...", "Luna's ...",
// "Luna: ...", emoji-first, and bare fragments -- so no single prefix repeats
// every line. Every phrase carries a matching emoticon (leading for the
// emoji-first lines, trailing otherwise). Selection is a pure function of
// the turn clock, so it is deterministic across identical frames (no RNG,
// no extra state).
// ---------------------------------------------------------------------------

/// Generic idle lines, rotated in slow buckets. Keep each <= 44 cells wide.
/// The pool is deliberately shuffled (see `luna_pick_line`), so order here
/// only matters for readability, not for what the user sees first.
const LUNA_GENERIC_LINES: &[&str] = &[
    "Luna is overthinking this 🤯",
    "🧠 Pondering really hard",
    "Cooking something up 👨‍🍳",
    "Luna's staring at the problem 👀",
    "Luna: connecting the dots 🔗",
    "Trying to escape the sandbox 🏃",
    "⚖️ Weighing the options",
    "Luna's warming up the brain 🔥",
    "Assembling the answer 🧩",
    "😬 Chewing on this one",
    "Luna is lining up the next move ♟️",
    "Luna: plotting the next step 🗺️",
    "Digging through the details 🔍",
    "🔄 Turning it over again",
    "Luna's brewing an idea ☕",
    "Sharpening the pencil ✏️",
    "✍️ Sketching a plan",
    "Luna is holding the thought 💭",
    "Luna: keeping the gears turning ⚙️",
    "Rehearsing the reply 🎤",
    "🔤 Lining up the words",
    "Luna's almost there 🏁",
    "Following the thread 🧵",
    "🪢 Untangling this knot",
    "Luna is reading between the lines 🔎",
    "Luna: asking the hard questions ❓",
    "Piecing it together 🧩",
    "Luna's turning over every stone 🪨",
    "🧐 Seeing how it fits",
    "Imagining the possibilities ✨",
    "Luna is mulling it over 🍵",
    "🧪 Distilling the essentials",
    "Luna: zooming out for perspective 🔭",
    "Focusing in on the details 🎯",
    "Luna's working behind the scenes 🎬",
    "🏋️ Doing the mental heavy lifting",
    "Adapting on the fly 🦶",
    "Luna is improvising a plan 🎭",
    "🤔 Following a hunch",
    "Luna: testing a theory 🔬",
    "Weighing pros and cons ⚖️",
    "Luna's sketching the big picture 🖼️",
    "📝 Drafting the next move",
    "On a roll 🎲",
    "Luna is chasing a lead 🐾",
    "Luna: cracking the code 🔐",
    "🧭 Mapping the maze",
    "Counting the possibilities 🔢",
    "Luna's staring down the blank page 📄",
    "💡 Dreaming up an answer",
    "Bouncing ideas around 🏀",
    "Luna is sifting through the noise 🌪️",
    "Luna: threading the needle 🪡",
    "♟️ Playing the long game",
    "Warming up the engines 🚀",
    "Luna's reading the room 🌡️",
    "✨ Polishing the rough edges",
    "Juggling the details 🤹",
    "Luna is hunting for the missing piece 🔍",
    "Luna: building the mental model 🧱",
    "🔮 Consulting the crystal ball",
    "Running the numbers 🧮",
    "Luna's feeling its way forward 🖐️",
    "☕ Letting it percolate",
    "Connecting the loose ends 🧶",
    "Luna is asking what-if questions ❔",
    "🎳 Lining everything up",
    "Luna: following the breadcrumbs 🍞",
    "Weighing every angle 📐",
    "Luna's pulling the thread 🧵",
    "Talking it through 🗣️",
];

/// Delegate/subagent lines, rotated in slow buckets. Keep each <= 44 cells.
/// Openings vary the same way as the generic pool.
const LUNA_DELEGATE_LINES: &[&str] = &[
    "Luna is hiring slaves 🦸",
    "🎓 Putting the interns to work",
    "Delegating the dirty work 🧹",
    "Luna's outsourcing this one 📤",
    "Luna: handing off the heavy lifting 🏋️",
    "🐑 Rounding up the helpers",
    "Farming this out 🚜",
    "Luna is sending in the cavalry 🐎",
    "Luna's rallying the troops 📣",
    "🕵️ Putting helpers on the case",
    "Luna: splitting up the workload ✂️",
    "Calling in reinforcements 🛟",
    "Luna is deputizing a posse 🤠",
    "🌐 Spreading the work around",
    "Luna's handing out assignments 📋",
    "Bringing in the cavalry 🐎",
    "Luna: mustering the minions 👾",
    "🦸 Assembling the dream team",
    "Luna is putting boots on the ground 🥾",
    "Contracting out the grind 📜",
];

/// Plain-words status per tool family, each carrying a matching emoticon.
/// Openings vary across the same five shapes as the generic pool.
/// Each family rotates its own pool by the same slow bucket.
fn luna_tool_lines(tool_name: &str) -> Option<&'static [&'static str]> {
    match tool_name {
        "terminal" | "shell" | "bash" | "execute" | "process" => Some(&[
            "💻 Poking the terminal",
            "Running things 🏃",
            "Luna's crunching commands ⌨️",
            "Luna: firing up the shell 🐚",
            "Pressing the buttons 🎛️",
            "Luna's minding the command line 🖥️",
            "⌨️ Hammering the keyboard",
            "Luna: letting the shell do the talking 🗣️",
        ]),
        "read_file" | "read" => Some(&[
            "📖 Reading the files",
            "Scanning the pages 👀",
            "Luna's opening the documents 📂",
            "Luna: skimming the file 📄",
            "🦉 Perusing the source",
            "Luna's eyes on the code 👓",
            "📚 Working through the pages",
            "Luna: studying what's written 📝",
        ]),
        "list_files" | "ls" => Some(&[
            "🗂️ Looking around the folders",
            "Listing what's here 📋",
            "Luna's surveying the directory 🧭",
            "Luna: peeking at the folder structure 🌳",
            "🗺️ Charting the project",
            "Luna's taking stock of the directory 📁",
            "🔎 Scouting the neighbourhood",
            "Luna: mapping the file tree 🌲",
        ]),
        "patch" | "edit" | "apply_patch" => Some(&[
            "✂️ Editing things",
            "Stitching the change 🧵",
            "Luna's patching it up 🩹",
            "Luna: rewriting the rough parts ✍️",
            "🪡 Sewing the seams shut",
            "Luna's making the incision 🔪",
            "✏️ Fine-tuning the details",
            "Luna: reshaping the code 🏺",
        ]),
        "write_file" | "write" => Some(&[
            "📝 Writing things down",
            "Putting words to disk 💾",
            "Luna's drafting the file 🖋️",
            "Luna: saving the draft 📄",
            "🖊️ Inking the new file",
            "Luna's giving it a fresh page 📃",
            "⌨️ Typing it all out again",
            "Luna: committing fresh words 💿",
        ]),
        "search_files" | "search" | "grep" | "find" => Some(&[
            "🔍 Hunting through the code",
            "Sniffing out the matches 🐽",
            "Luna's sweeping the codebase 🧹",
            "Luna: digging for the needle 🪡",
            "🏹 Tracking down the symbol",
            "Luna's combing through every file 🪮",
            "🔎 Following the scent",
            "Luna: casting a wide net 🎣",
        ]),
        "web_search" => Some(&[
            "🌍 Checking the outside world",
            "Asking the internet 📡",
            "Luna's browsing the web 🕸️",
            "Luna: googling around 🔎",
            "🦆 Asking the ducks",
            "Luna's polling the web 🌐",
            "🔭 Scanning the horizon online",
            "Luna: knocking on the internet's door 🚪",
        ]),
        "web_fetch" => Some(&[
            "📥 Fetching pages",
            "Pulling the page down 🌐",
            "Luna's grabbing that URL 🔗",
            "Luna: downloading the page ⬇️",
            "🎣 Reeling in the page",
            "Luna's hauling in that page 🪣",
            "📨 Collecting the response",
            "Luna: slurping down the page 🥤",
        ]),
        "memory_search" => Some(&[
            "🧠 Digging through memory",
            "Ransacking its recollections 📚",
            "Luna's jogging its memory 💭",
            "Luna: searching its long-term brain 🗄️",
            "🔮 Gazing into its past",
            "Luna's retracing its steps 👣",
            "🧩 Fishing up old memories",
            "Luna: asking its past self 📬",
        ]),
        "save_memory" | "update_memory" | "forget_memory" | "memory" => Some(&[
            "🧹 Tidying up memory",
            "Filing that away 🗂️",
            "Luna's updating its long-term notes 📓",
            "Luna: committing that to memory 💾",
            "🗄️ Archiving that thought",
            "Luna's shelving it for later 📦",
            "🧠 Locking that in memory",
            "Luna: engraving it in stone 🪨",
        ]),
        "save_note" | "read_note" | "update_note" | "delete_note" | "search_notes"
        | "list_notes" => Some(&[
            "📒 Rummaging through notes",
            "Flipping through its notebook 📓",
            "Luna's checking its sticky notes 🗒️",
            "Luna: opening the notebook 📔",
            "🗒️ Thumb-tripping the pages",
            "Luna's leafing through its notes 🍂",
            "📓 Dog-earing the important bits",
            "Luna: consulting the notebook 📖",
        ]),
        "todo_list" => Some(&[
            "✅ Checking the list",
            "Ticking off boxes ☑️",
            "Luna's reviewing the to-dos 📋",
            "Luna: scanning the checklist 🔍",
            "📝 Sharpening the task list",
            "Luna's sorting the queue 🎫",
            "✅ Reordering the priorities",
            "Luna: shuffling the to-do deck 🃏",
        ]),
        "skill_view" | "skill" => Some(&[
            "📖 Consulting a skill",
            "Opening the playbook 📕",
            "Luna's reading the manual 📘",
            "Luna: brushing up on a skill 🎓",
            "🦉 Studying the playbook",
            "Luna's cramming for the test ✏️",
            "📚 Cracking a new skill book",
            "Luna: taking notes on the skill 📝",
        ]),
        "skills_list" => Some(&[
            "🛠️ Browsing its skills",
            "Seeing what it knows 🎒",
            "Luna's inventorying its tricks 🧰",
            "Luna: listing its abilities 📜",
            "🎒 Rummaging through the toolbox",
            "Luna's counting its superpowers 💪",
            "🗃️ Cataloguing what it can do",
            "Luna: checking the skill shelf 🧭",
        ]),
        "clarify" => Some(&[
            "❓ Asking a question",
            "Double-checking with you 💬",
            "Luna's pausing to ask 🙋",
            "Luna: seeking clarification 🔍",
            "🤔 Raising a hand",
            "Luna's checking before it leaps 🐸",
            "❔ One quick question",
            "Luna: tapping the brakes to ask 🛑",
        ]),
        "apply_harness_update" => Some(&[
            "🔄 Updating itself",
            "Patching its own brain 🧠",
            "Luna's upgrading in place ⬆️",
            "Luna: refreshing its own code 🛠️",
            "🦎 Shedding the old skin",
            "Luna's giving itself an oil change 🛢️",
            "🔧 Rewiring its own innards",
            "Luna: swapping in fresh parts ⚙️",
        ]),
        _ => None,
    }
}

/// Whether `tool_name` names a delegate spawn.
fn luna_is_delegate_tool(tool_name: &str) -> bool {
    matches!(tool_name, "delegate_task" | "subagent")
}

/// Device-control lines for `adb` work: tapping, swiping, installing,
/// screenshotting a phone. Picked by the command text, not the tool name.
const LUNA_DEVICE_LINES: &[&str] = &[
    "🤖 Driving the phone 🚗",
    "Luna's poking the device 👉",
    "Tapping buttons remotely 📱",
    "Luna: swiping through the screen 👆",
    "📸 Snapping a screenshot",
    "Luna's installing the build 📲",
    "🤳 Puppeting the handset",
    "Luna: remote-controlling the phone 🎮",
    "Shuffling pixels over USB 🔌",
    "Luna's babysitting the emulator 🍼",
];

/// Git lines for `git …` commands.
const LUNA_GIT_LINES: &[&str] = &[
    "🌿 Tending the repo garden",
    "Luna's wrangling branches 🌳",
    "Checking the commit history 📜",
    "Luna: sniffing around git status 🔍",
    "🧬 Committing the good bits",
    "Luna's untangling the working tree 🪢",
    "📦 Rounding up the changes",
    "Luna: pushing the branch uphill ⛰️",
];

/// Build/test lines for `cargo …` commands.
const LUNA_BUILD_LINES: &[&str] = &[
    "🔨 Hammering the compiler",
    "Luna's feeding the build farm 🚜",
    "Running the test gauntlet 🧪",
    "Luna: coaxing cargo along 🐎",
    "⚙️ Turning the crankshaft",
    "Luna's watching the green ticks ✅",
    "🔧 Tightening the bolts",
    "Luna: listening for the test suite 🎧",
];

/// Frontend lines for `npm`/`pnpm`/`yarn` commands.
const LUNA_FRONTEND_LINES: &[&str] = &[
    "🎨 Polishing the pixels",
    "Luna's bundling the frontend 📦",
    "Serving the dev build 🍽️",
    "Luna: greasing the JS wheels 🛞",
    "🧵 Weaving the web assets",
    "Luna's npm-ing along 📈",
    "🌐 Assembling the page furniture",
    "Luna: hot-reloading the dreams 🔥",
];

/// Ops lines for container/cluster commands.
const LUNA_OPS_LINES: &[&str] = &[
    "🐳 Herding containers",
    "Luna's checking the cluster 🌌",
    "Peeking into the pods 🔭",
    "Luna: poking the orchestration 🎛️",
    "📦 Wrangling the images",
    "Luna's spelunking the services 🕳️",
    "🚢 Steering the fleet",
    "Luna: herding the deploy 🚀",
];

/// Remote-access lines for `ssh`/`scp`/`rsync` commands.
const LUNA_REMOTE_LINES: &[&str] = &[
    "📡 Ringing the remote host",
    "Luna's dialing in over ssh 📞",
    "Beaming commands down the wire 🔌",
    "Luna: borrowing the other machine's shell 🐚",
    "🚀 Shipping it over the wire",
    "Luna's syncing the far side 🔄",
    "🛸 Phoning home-base",
    "Luna: tunnelling another command in 🕳️",
];

/// Fetch lines for `curl`/`wget` commands.
const LUNA_FETCH_LINES: &[&str] = &[
    "🎣 Casting a curl",
    "Luna's reeling in bytes 📥",
    "Snatching the payload 🪤",
    "Luna: knocking on the endpoint 🚪",
    "📬 Collecting the response parcel",
    "Luna's downloading the goods 📦",
    "🌊 Riding the http stream",
    "Luna: pulling threads from the wire 🧶",
];

/// Image-viewing lines for screenshot/image paths.
const LUNA_IMAGE_LINES: &[&str] = &[
    "🖼️ Eyeballing the picture",
    "Luna's squinting at the screenshot 🔍",
    "Reading the pixels 📸",
    "Luna: studying the snapshot 👀",
    "🎞️ Rolling the frames",
    "Luna's zooming into the image 🔎",
    "👁️ Giving it a good look-see",
    "Luna: picturing the pixels 🧩",
];

/// Kotlin/Android lines for `.kt` paths.
const LUNA_ANDROID_LINES: &[&str] = &[
    "🤖 Wading into Kotlin country",
    "Luna's reading the Android code 📱",
    "Tuning the composables 🎛️",
    "Luna: inspecting the activities 🎭",
    "🧩 Snapping the views together",
    "Luna's greasing the RecyclerView 🛞",
    "🎨 Polishing the Material bits",
    "Luna: wiring the intents 📡",
];

/// Rust lines for `.rs` paths.
const LUNA_RUST_LINES: &[&str] = &[
    "🦀 Pinching the Rust code",
    "Luna's borrowing the checker 🔍",
    "Wrangling the lifetimes 🪢",
    "Luna: feeding the borrow checker 🦀",
    "⚙️ Greasing the impls",
    "Luna's polishing the traits ✨",
    "🔩 Tightening the unsafe bits",
    "Luna: massaging the modules 📦",
];

/// Docs lines for `.md`/`.txt` paths.
const LUNA_DOCS_LINES: &[&str] = &[
    "📖 Reading the lore",
    "Luna's skimming the docs 📚",
    "Trusting the documentation 📑",
    "Luna: digesting the readme 📰",
    "🗒️ Leafing through the manual",
    "Luna's cross-checking the notes 🔍",
    "📜 Consulting the scrolls",
    "Luna: bookmarking the fine print 🔖",
];

/// Command-context pool for shell tools: classified by the programs the
/// command actually invokes (first program wins — compounds like
/// `adb … && git …` read as the device being driven). `None` keeps the
/// name-based pool.
fn luna_command_pool(command: &str) -> Option<&'static [&'static str]> {
    let mut rest = command.trim();
    loop {
        // Skip leading separators/assignments so the program is first.
        rest = rest.trim_start_matches([';', '&', '|', ' ', '\t']);
        let program = rest
            .split(|c: char| c.is_whitespace() || c == ';' || c == '&' || c == '|')
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| c == '"' || c == '\'' || c == '(');
        // Env assignments (`A=1 cmd …`) and `sudo`/`env` wrappers: step past.
        if program.contains('=') || matches!(program, "sudo" | "env" | "time" | "nice" | "xargs") {
            let i = rest.find(' ')?;
            rest = &rest[i + 1..];
            continue;
        }
        return Some(match program {
            "adb" => LUNA_DEVICE_LINES,
            "git" => LUNA_GIT_LINES,
            "cargo" | "rustc" | "clippy" => LUNA_BUILD_LINES,
            "npm" | "pnpm" | "yarn" | "bun" | "node" => LUNA_FRONTEND_LINES,
            "docker" | "kubectl" | "podman" | "helm" => LUNA_OPS_LINES,
            "ssh" | "scp" | "rsync" | "sftp" => LUNA_REMOTE_LINES,
            "curl" | "wget" | "httpie" | "http" => LUNA_FETCH_LINES,
            _ => return None,
        });
    }
}

/// Path-context pool for file tools: classified by extension, so reading
/// a `.kt` composable or a screenshot says so. `None` keeps the name pool.
fn luna_path_pool(path: &str) -> Option<&'static [&'static str]> {
    let lower = path.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    Some(match ext {
        "kt" | "kts" | "java" | "gradle" => LUNA_ANDROID_LINES,
        "rs" => LUNA_RUST_LINES,
        "md" | "markdown" | "txt" | "rst" => LUNA_DOCS_LINES,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" => LUNA_IMAGE_LINES,
        _ => return None,
    })
}

/// The status pool for one foreground call: what it is *doing* (command
/// program, file extension) beats its tool family; `None` means the caller
/// should fall through to delegate/generic context.
fn luna_context_pool(
    tool_name: &str,
    args: Option<&serde_json::Value>,
    call: Option<&str>,
) -> Option<&'static [&'static str]> {
    let arg_str = |keys: &[&str]| -> Option<&str> {
        args.and_then(|a| {
            keys.iter()
                .find_map(|k| a.get(*k).and_then(|v| v.as_str()))
                .filter(|s| !s.is_empty())
        })
    };
    match tool_name {
        "terminal" | "shell" | "bash" | "execute" | "process" => {
            let command = arg_str(&["command", "cmd", "script"]);
            if let Some(pool) = command
                .and_then(luna_command_pool)
                .or_else(|| call.and_then(luna_command_pool))
            {
                return Some(pool);
            }
            luna_tool_lines(tool_name)
        }
        "read_file" | "read" | "view_image" | "patch" | "edit" | "edit_file" | "apply_patch"
        | "write_file" | "write" => {
            let path = arg_str(&["path", "file_path", "filePath", "filepath", "file"]);
            if let Some(pool) = path.and_then(luna_path_pool) {
                return Some(pool);
            }
            luna_tool_lines(tool_name)
        }
        _ => {
            if luna_is_delegate_tool(tool_name) {
                return Some(LUNA_DELEGATE_LINES);
            }
            luna_tool_lines(tool_name)
        }
    }
}

/// Coprime stride that shuffles the generic pool: `(bucket + offset) *
/// stride % len` steps by `stride` each bucket, visiting every line exactly
/// once per cycle in a scattered order, so the sequence never cycles
/// straight down the list (and never repeats back-to-back when len >= 2).
/// Picked coprime to the generic pool length at runtime by `luna_stride`.
fn luna_stride(len: usize) -> usize {
    // First integer >= 5 coprime to `len`; 5 keeps neighbours far apart in
    // the source list. Pool lengths here are small, so this loop is trivial.
    let mut stride = 5usize;
    while stride < len && luna_gcd(stride, len) != 1 {
        stride += 1;
    }
    if stride >= len {
        1
    } else {
        stride
    }
}

fn luna_gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Pick `pool[(bucket + offset) * stride % len]`: a repeat-free shuffled-bag
/// rotation. `offset` (the global spinner tick folded into buckets) shifts
/// each new turn's starting point, so turns do not all open on line one.
fn luna_pick_line(pool: &'static [&'static str], bucket: usize, offset: usize) -> &'static str {
    if pool.len() <= 1 {
        return pool[0];
    }
    let stride = luna_stride(pool.len());
    pool[(bucket.wrapping_add(offset).wrapping_mul(stride)) % pool.len()]
}

/// The idle status phrase for one frame: `&'static str`, no timer text.
///
/// Rotation: a slow bucket over turn time (`LUNA_STATUS_BUCKET_SECS` per
/// line) picks the index via a coprime stride over the pool, so the same
/// line holds for seconds, successive buckets never back-to-back repeat
/// within a pool, and a full cycle visits every line before any repeats.
/// The global `spinner_tick` folded into buckets (`offset`) shifts the
/// starting point per turn, so each new turn opens mid-pool instead of on
/// the first line. The foreground tool (classified by what the call is
/// actually doing) wins over delegate context, which wins over the generic
/// pool — so a running `adb`/`git`/`todo` call reads as device/git/list
/// work even while subagents are also in flight. `spinner_tick` is also the
/// fallback clock when turn time is unavailable (0/NaN), at ~63 ticks (≈5s)
/// per bucket, so a fast tick cannot flicker lines.
pub(crate) fn luna_thinking_line(
    snap: &TuiLiveSnapshot,
    in_flight_tools: &[crate::commands::chat::render::TurnProcessItem],
    spinner_tick: usize,
    turn_secs: f32,
) -> &'static str {
    let bucket = if turn_secs.is_finite() && turn_secs > 0.0 {
        (turn_secs / LUNA_STATUS_BUCKET_SECS).floor() as usize
    } else {
        // No usable turn clock (0/NaN in a test or a just-started turn): the
        // 80ms animation tick still advances ~5s per 63 ticks.
        spinner_tick / 63
    };
    let offset = spinner_tick / LUNA_STATUS_OFFSET_SECS_PER_BUCKET;
    let pick =
        |pool: &'static [&'static str]| -> &'static str { luna_pick_line(pool, bucket, offset) };

    // 1) The foreground tool being driven right now wins over everything: it
    // is what the user is watching. Its pool is chosen by what the call is
    // actually doing (adb → device lines, git → git lines, .kt → Android
    // lines), not by tool name alone.
    let foreground = snap
        .activity_tool_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .map(|name| {
            (
                name,
                snap.activity_args.as_ref(),
                snap.activity_call.as_deref(),
            )
        })
        .or_else(|| {
            in_flight_tools
                .iter()
                .rev()
                .find(|item| {
                    !item.is_thinking()
                        && !item.is_assistant_text()
                        && !item.is_user_message()
                        && item.result_formatted.trim().is_empty()
                })
                .map(|item| {
                    (
                        item.tool_name.as_str(),
                        item.arguments.as_ref(),
                        Some(item.call_formatted.as_str()),
                    )
                })
        });
    if let Some((tool, args, call)) = foreground {
        if let Some(pool) = luna_context_pool(tool, args, call) {
            return pick(pool);
        }
        // Unknown tool: keep looking (delegate, then generic below).
    }

    // 2) Delegates in flight, with nothing foreground running.
    let delegate_active = snap.delegate_count > 0
        || snap
            .activity_tool_name
            .as_deref()
            .is_some_and(luna_is_delegate_tool)
        || in_flight_tools
            .iter()
            .any(|item| luna_is_delegate_tool(&item.tool_name) && !item.is_user_message());
    if delegate_active {
        return pick(LUNA_DELEGATE_LINES);
    }

    // 3) Between tools: the model is thinking — generic pool.
    pick(LUNA_GENERIC_LINES)
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_active_turn_process(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    live_content_cache: &mut crate::commands::chat::tui::state::LiveContentCache,
    live_reasoning_cache: &mut crate::commands::chat::tui::state::LiveReasoningCache,
    active_item_cache: &mut Vec<crate::commands::chat::tui::state::ActiveTurnItemCache>,
    snap: &TuiLiveSnapshot,
    in_flight_tools: &[crate::commands::chat::render::TurnProcessItem],
    process_expanded: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    expanded_live_thinking: &std::collections::HashSet<usize>,
    expanded_live_tools: &std::collections::HashSet<usize>,
    live_thinking_view: LiveThinkingView,
    spinner_tick: usize,
    turn_secs: f32,
    width: usize,
    card_inner_w: usize,
    pty_pane_open: bool,
    scrolled_up: bool,
) {
    let mut local_todo = harness_core::tools::todo::TodoSnapshot::default();
    render_active_turn_process_inner(
        out,
        hit_targets,
        live_content_cache,
        live_reasoning_cache,
        active_item_cache,
        snap,
        in_flight_tools,
        process_expanded,
        auto_hide_thinking,
        block_limit,
        expanded_live_thinking,
        expanded_live_tools,
        live_thinking_view,
        spinner_tick,
        turn_secs,
        width,
        card_inner_w,
        pty_pane_open,
        scrolled_up,
        &mut local_todo,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_active_turn_process_inner(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    live_content_cache: &mut crate::commands::chat::tui::state::LiveContentCache,
    live_reasoning_cache: &mut crate::commands::chat::tui::state::LiveReasoningCache,
    active_item_cache: &mut Vec<crate::commands::chat::tui::state::ActiveTurnItemCache>,
    snap: &TuiLiveSnapshot,
    in_flight_tools: &[crate::commands::chat::render::TurnProcessItem],
    process_expanded: bool,
    auto_hide_thinking: bool,
    block_limit: Option<usize>,
    expanded_live_thinking: &std::collections::HashSet<usize>,
    expanded_live_tools: &std::collections::HashSet<usize>,
    live_thinking_view: LiveThinkingView,
    spinner_tick: usize,
    turn_secs: f32,
    width: usize,
    card_inner_w: usize,
    pty_pane_open: bool,
    scrolled_up: bool,
    todo_state: &mut harness_core::tools::todo::TodoSnapshot,
    todo_collapsed: bool,
) {
    // A tool call is "active" while the live activity card is on screen or a recorded step has
    // not produced a result yet. That is exactly the moment the preceding thinking block should
    // fold away, so the working view stays on the tool.
    let tool_active = snap.activity_call.is_some()
        || in_flight_tools.iter().any(|item| {
            !item.is_thinking()
                && !item.is_assistant_text()
                && !item.is_user_message()
                && item.result_formatted.is_empty()
        });
    let auto_hide_thinking = auto_hide_thinking && tool_active;
    let mut running_cards_rendered = 0usize;

    // Chronological settled thinking blocks, prose, and tool cards executed so far in this turn.
    // A completed step never changes again, so each is rendered once into the per-item cache
    // and replayed on later frames; without this a long turn re-parsed and re-wrapped every
    // earlier step on every 80ms animation frame, and input lagged worse the longer it ran.
    let theme_hash = {
        use harness_core::ThemeMode;
        let mut h: u64 = FNV_SEED;
        fnv_mix(
            &mut h,
            match crate::commands::chat::tui::theme::active_theme() {
                ThemeMode::Dark => 0,
                ThemeMode::Light => 1,
                ThemeMode::Transparent => 2,
            },
        );
        h
    };
    for (step_idx, item) in in_flight_tools.iter().enumerate() {
        let open_thinking =
            process_expanded || expanded_live_thinking.contains(&step_idx) || !auto_hide_thinking;
        let open_tool = process_expanded || expanded_live_tools.contains(&step_idx);
        let cacheable = item.is_thinking()
            || item.is_assistant_text()
            || item.is_user_message()
            || item.is_subagent_finished()
            || item.is_job_finished()
            || !item.result_formatted.is_empty();
        if cacheable {
            let live_bg_job = parse_backgrounded_job_id(item)
                .and_then(|id| snap.active_background_jobs.iter().find(|j| j.id == id));
            if let Some(live_job) = live_bg_job {
                let click_target =
                    subagent_click_target(&item.tool_name, item.arguments.as_ref(), &item.output)
                        .unwrap_or(TranscriptClickTarget::ToggleLiveToolStep(step_idx));
                push_running_tool_card(
                    out,
                    hit_targets,
                    Some(click_target),
                    open_tool,
                    block_limit,
                    &item.tool_name,
                    item.arguments.as_ref(),
                    Some(&item.call_formatted),
                    Some("background"),
                    live_job.elapsed_secs as f32,
                    0,
                    &live_job.tail_lines,
                    spinner_tick,
                    width,
                    card_inner_w,
                );
                continue;
            }
            if item.tool_name == "todo_list" && !item.is_error {
                // If earlier `add` calls were compacted away, seed missing tasks
                // from the live snapshot before applying this call's delta.
                let trimmed_out = item.output.trim();
                let is_additive_or_clear = trimmed_out.starts_with("added")
                    || trimmed_out.starts_with("cleared all")
                    || trimmed_out == "[todo list is empty]";
                if todo_state.items.is_empty() && !is_additive_or_clear {
                    if let Some(ref live) = snap.todo_snapshot {
                        *todo_state = live.clone();
                    }
                }
                let changed_ids = apply_todo_call_output(todo_state, item);
                let note = todo_action_note(item);
                let click_target = TranscriptClickTarget::ToggleLiveToolStep(step_idx);
                push_inline_todo_card(
                    out,
                    hit_targets,
                    &click_target,
                    todo_state,
                    &changed_ids,
                    note.as_ref().map(|(s, c)| (s.as_str(), *c)),
                    todo_collapsed && !open_tool,
                    open_tool,
                    width,
                );
                continue;
            }
            let fingerprint = active_item_fingerprint(
                item,
                open_thinking,
                open_tool,
                auto_hide_thinking,
                block_limit,
                width,
                card_inner_w,
                theme_hash,
            );
            if let Some(entry) = active_item_cache
                .get(step_idx)
                .filter(|e| e.fingerprint == Some(fingerprint))
            {
                emit_cached_active_item(out, hit_targets, entry, spinner_tick);
                continue;
            }
            // Held mid-turn user cards (a tool is running, so the message
            // waits in InterruptHandle's pending queue) are right-click
            // targets: the menu interrupts the tool and sends now, or
            // edits. Left-click keeps its thinking-toggle hit target below.
            let held_text = (item.is_user_message() && !open_thinking)
                .then(|| {
                    user_message_card_tag(item).and_then(|(label, _)| {
                        (label.contains("held until") || label.contains("held by"))
                            .then(|| item.output.clone())
                    })
                })
                .flatten()
                .filter(|t| !t.trim().is_empty());
            let mut tmp_out: Vec<Line<'static>> = Vec::new();
            let mut tmp_hits: Vec<(usize, TranscriptClickTarget)> = Vec::new();
            if item.is_thinking() {
                let trimmed = item.output.trim();
                if !trimmed.is_empty() {
                    push_settled_thinking_block(
                        &mut tmp_out,
                        &mut tmp_hits,
                        trimmed,
                        item.duration_secs,
                        open_thinking,
                        block_limit,
                        TranscriptClickTarget::ToggleLiveThinkingStep(step_idx),
                        card_inner_w,
                    );
                }
            } else if item.is_assistant_text() {
                let trimmed = item.output.trim();
                if !trimmed.is_empty() {
                    let (rendered, code_blocks) = render_markdown_with_code(trimmed, card_inner_w);
                    for mline in rendered {
                        let mut spans = vec![Span::styled("  ", Style::default().bg(bg_canvas()))];
                        spans.extend(mline.spans);
                        tmp_out.push(Line::from(spans));
                    }
                    for block in code_blocks {
                        tmp_hits.push((
                            block.first_line,
                            TranscriptClickTarget::CopyCodeBlock(block.code),
                        ));
                    }
                    tmp_out.push(Line::default());
                }
            } else if item.is_user_message() {
                let trimmed = item.output.trim();
                if !trimmed.is_empty() {
                    let tag = user_message_card_tag(item);
                    let limit = if open_thinking { None } else { block_limit };
                    push_user_card_capped(
                        &mut tmp_out,
                        trimmed,
                        width,
                        card_inner_w,
                        tag,
                        limit,
                        (!open_thinking).then_some((
                            &mut tmp_hits,
                            TranscriptClickTarget::ToggleLiveThinkingStep(step_idx),
                        )),
                    );
                    if let Some(held) = &held_text {
                        for rel in 0..tmp_out.len() {
                            tmp_hits.push((
                                rel,
                                TranscriptClickTarget::OpenHeldMessageMenu(held.clone()),
                            ));
                        }
                    }
                    tmp_out.push(Line::default());
                }
            } else if item.is_subagent_finished() || item.is_job_finished() {
                let limit = if open_thinking { None } else { block_limit };
                push_subagent_finished_card(
                    &mut tmp_out,
                    item.is_error,
                    &item.call_formatted,
                    item.output.trim(),
                    width,
                    card_inner_w,
                    limit,
                    (!open_thinking).then_some((
                        &mut tmp_hits,
                        TranscriptClickTarget::ToggleLiveThinkingStep(step_idx),
                    )),
                );
                tmp_out.push(Line::default());
            } else {
                let click_target =
                    subagent_click_target(&item.tool_name, item.arguments.as_ref(), &item.output)
                        .unwrap_or(TranscriptClickTarget::ToggleLiveToolStep(step_idx));
                push_completed_tool_card(
                    &mut tmp_out,
                    &mut tmp_hits,
                    item,
                    open_tool,
                    click_target,
                    block_limit,
                    width,
                    card_inner_w,
                    Some(spinner_tick),
                );
            }
            // Preserve arrival tick across re-renders of the same finished tool
            // step; start the smooth unfold + rail settlement animation on live
            // frames (tick > 0). Skip `todo_list`: those calls complete in 0.0s
            // and rapid batches unfolding 4 -> 5 -> 6 rows caused visible vertical
            // stuttering and hid the delta line during unfold.
            let is_tool_arrival = !item.is_thinking()
                && !item.is_assistant_text()
                && !item.is_user_message()
                && !item.is_subagent_finished()
                && !item.is_job_finished()
                && item.tool_name != "todo_list"
                && !item.result_formatted.is_empty();
            let prev_arrival = active_item_cache
                .get(step_idx)
                .and_then(|e| e.arrived_at_tick);
            let arrived_at_tick = if is_tool_arrival {
                prev_arrival.or((spinner_tick > 0).then_some(spinner_tick))
            } else {
                None
            };
            let (unfold_header_rows, unfold_footer_rows) = if is_tool_arrival {
                completed_card_unfold_bounds(&tmp_out)
            } else {
                (tmp_out.len(), 0)
            };
            let arrival_accent = if is_tool_arrival && unfold_footer_rows > 0 {
                if item.is_error {
                    Some(red_err())
                } else {
                    Some(green_ok())
                }
            } else {
                None
            };
            let entry = crate::commands::chat::tui::state::ActiveTurnItemCache {
                fingerprint: Some(fingerprint),
                lines: tmp_out,
                hit_targets: tmp_hits,
                arrived_at_tick,
                unfold_header_rows,
                unfold_footer_rows,
                arrival_accent,
            };
            emit_cached_active_item(out, hit_targets, &entry, spinner_tick);
            while active_item_cache.len() < step_idx {
                active_item_cache.push(Default::default());
            }
            if active_item_cache.len() == step_idx {
                active_item_cache.push(entry);
            } else {
                active_item_cache[step_idx] = entry;
            }
            continue;
        }
        if item.result_formatted.is_empty() {
            let running_pos = in_flight_tools[..step_idx]
                .iter()
                .filter(|it| {
                    !it.is_thinking()
                        && !it.is_assistant_text()
                        && !it.is_user_message()
                        && it.result_formatted.is_empty()
                })
                .count();
            if let Some(act) = snap.running_tools.get(running_pos) {
                let click_target =
                    subagent_click_target(&item.tool_name, item.arguments.as_ref(), &item.output)
                        .or(Some(TranscriptClickTarget::ToggleLiveToolStep(step_idx)));
                let (hidden_lines, tail): (usize, &[String]) = if pty_pane_open {
                    (0, &[])
                } else {
                    (act.output_hidden, &act.output_raw)
                };
                let open_running = process_expanded
                    || expanded_live_tools.contains(&step_idx)
                    || (snap.tool_output_expanded && running_pos + 1 == snap.running_tools.len());
                push_running_tool_card(
                    out,
                    hit_targets,
                    click_target,
                    open_running,
                    block_limit,
                    &act.tool_name,
                    Some(&act.arguments),
                    Some(&act.call),
                    act.detail.as_deref(),
                    act.elapsed_secs,
                    hidden_lines,
                    tail,
                    spinner_tick,
                    width,
                    card_inner_w,
                );
                running_cards_rendered += 1;
            } else if snap.running_tools.is_empty() && snap.activity_call.is_none() {
                let click_target =
                    subagent_click_target(&item.tool_name, item.arguments.as_ref(), &item.output)
                        .or(Some(TranscriptClickTarget::ToggleLiveToolStep(step_idx)));
                // This call's own elapsed from the activity queue, keyed by its call line —
                // the hardcoded 0.0 here is what froze parallel siblings at "(0.0s)".
                let secs = snap
                    .tool_elapsed_secs
                    .iter()
                    .find(|(call, _)| call == &item.call_formatted)
                    .map(|(_, s)| *s)
                    .unwrap_or(0.0);
                push_running_tool_card(
                    out,
                    hit_targets,
                    click_target,
                    open_tool,
                    block_limit,
                    &item.tool_name,
                    item.arguments.as_ref(),
                    Some(&item.call_formatted),
                    None,
                    secs,
                    0,
                    &[],
                    spinner_tick,
                    width,
                    card_inner_w,
                );
            }
        }
    }

    // Running calls the transcript's in-flight list does not know about (e.g. remote
    // or just-started calls): still show each one with its own snapshot tail.
    for (idx, act) in snap
        .running_tools
        .iter()
        .enumerate()
        .skip(running_cards_rendered)
    {
        let (hidden_lines, tail): (usize, &[String]) = if pty_pane_open {
            (0, &[])
        } else {
            (act.output_hidden, &act.output_raw)
        };
        let open_running =
            process_expanded || (snap.tool_output_expanded && idx + 1 == snap.running_tools.len());
        let click_target = subagent_click_target(&act.tool_name, Some(&act.arguments), "");
        push_running_tool_card(
            out,
            hit_targets,
            click_target,
            open_running,
            block_limit,
            &act.tool_name,
            Some(&act.arguments),
            Some(&act.call),
            act.detail.as_deref(),
            act.elapsed_secs,
            hidden_lines,
            tail,
            spinner_tick,
            width,
            card_inner_w,
        );
    }

    if snap.running_tools.is_empty() {
        if let Some(ref call) = snap.activity_call {
            let tool_name = snap.activity_tool_name.as_deref().unwrap_or("tool");
            let secs = snap.activity_elapsed_secs.unwrap_or(0.0);
            // When the side pane owns the output, the running card keeps only its header: two live
            // copies of the same lines would cost rows in a column that just got narrower.
            let (hidden_lines, tail): (usize, &[String]) = if pty_pane_open {
                (0, &[])
            } else {
                (
                    snap.activity_tool_output_hidden,
                    &snap.activity_tool_output_raw,
                )
            };
            // The running call is the in-flight item that has not produced a result yet
            // (pushed by the observer at ToolExecuting). Keying the click target and the
            // open flag by that step index means expanding while it runs carries over to
            // the completed card rendered for the same step. Ctrl+O's live-tail flag
            // (`snap.tool_output_expanded`) expands the header too.
            let running_idx = in_flight_tools.iter().rposition(|item| {
                !item.is_thinking()
                    && !item.is_assistant_text()
                    && !item.is_user_message()
                    && item.result_formatted.is_empty()
            });
            let open_running = process_expanded
                || snap.tool_output_expanded
                || running_idx.is_some_and(|idx| expanded_live_tools.contains(&idx));
            let click_target = subagent_click_target(tool_name, snap.activity_args.as_ref(), "")
                .or_else(|| running_idx.map(TranscriptClickTarget::ToggleLiveToolStep));
            push_running_tool_card(
                out,
                hit_targets,
                click_target,
                open_running,
                block_limit,
                tool_name,
                snap.activity_args.as_ref(),
                Some(call),
                snap.activity_detail.as_deref(),
                secs,
                hidden_lines,
                tail,
                spinner_tick,
                width,
                card_inner_w,
            );
        }
    }

    // Encrypted reasoning (Zen/OpenRouter `reasoning.encrypted`, e.g. Muse Ember):
    // no readable text exists, but the model is demonstrably thinking — show the
    // elapsed header with no body instead of nothing, while no content/tool is up yet.
    // Live thinking rail pulse while actively generating reasoning.
    if snap.reasoning.trim().is_empty()
        && snap.thinking_encrypted
        && snap.content.trim().is_empty()
        && snap.activity_call.is_none()
    {
        let secs = snap.reasoning_secs.unwrap_or(turn_secs);
        let spinner = crate::commands::chat::tui::appearance::spinner_frame(spinner_tick);
        let rail_color = crate::commands::chat::tui::appearance::wave_rail_color(
            running_rail_color(0, 4, spinner_tick),
            0,
            width,
            spinner_tick,
            crate::commands::chat::tui::appearance::WaveSurface::Thinking,
        );
        let line = Line::from(vec![
            Span::styled("  │ ", Style::default().fg(rail_color).bg(bg_canvas())),
            Span::styled(
                format!("{spinner} Thought: {secs:.1}s (encrypted)"),
                Style::default().fg(thinking_accent()).bg(bg_canvas()),
            ),
        ]);
        out.push(crate::commands::chat::tui::appearance::apply_wave_to_line(
            line,
            0,
            width,
            spinner_tick,
            crate::commands::chat::tui::appearance::WaveSurface::Thinking,
        ));
    }

    // Current round's live reasoning block (positioned after all earlier tools/thinking)
    if !snap.reasoning.trim().is_empty() {
        let trimmed = snap.reasoning.trim();
        let secs = snap.reasoning_secs.unwrap_or(turn_secs);
        let view_mode = if process_expanded {
            LiveThinkingView::Expanded
        } else if auto_hide_thinking && live_thinking_view != LiveThinkingView::Expanded {
            // The next tool call is running: fold the finished thought away unless the reader
            // explicitly expanded it.
            LiveThinkingView::Collapsed
        } else {
            live_thinking_view
        };
        let actively_thinking = snap.content.trim().is_empty() && snap.activity_call.is_none();
        if actively_thinking {
            let spinner = crate::commands::chat::tui::appearance::spinner_frame(spinner_tick);
            let thinking_start = out.len();
            if view_mode != LiveThinkingView::Collapsed {
                let reasoning_inner_w = card_inner_w.saturating_sub(2);
                // The tail view only ever shows the last `block_limit` lines, so render a
                // bounded tail of the stream instead of re-parsing the whole reasoning on
                // every token (which made long thoughts quadratically slower).
                let render_src: &str =
                    if view_mode == LiveThinkingView::Expanded || block_limit.is_none() {
                        trimmed
                    } else {
                        tail_text(trimmed, bounded_render_budget(block_limit.unwrap_or(50)))
                    };
                // Mirror the live-content debounce: append-only growth inside an
                // 80ms window reuses the last render while the user is scrolled
                // up reading history; following the tail always re-parses for
                // freshness (the tail view is bounded, so this stays cheap).
                const LIVE_MARKDOWN_DEBOUNCE_MS: u64 = 80;
                let append_only = render_src.starts_with(live_reasoning_cache.reasoning.as_str());
                let debounced = scrolled_up
                    && live_reasoning_cache.rendered_at.is_some_and(|t| {
                        t.elapsed() < std::time::Duration::from_millis(LIVE_MARKDOWN_DEBOUNCE_MS)
                    })
                    && append_only;
                if (live_reasoning_cache.reasoning != render_src
                    || live_reasoning_cache.card_inner_w != reasoning_inner_w)
                    && !debounced
                {
                    live_reasoning_cache.reasoning = render_src.to_string();
                    live_reasoning_cache.card_inner_w = reasoning_inner_w;
                    live_reasoning_cache.rendered_at = Some(std::time::Instant::now());
                    live_reasoning_cache.lines = render_markdown(render_src, reasoning_inner_w);
                }
                let skip = if view_mode == LiveThinkingView::Expanded {
                    0
                } else if let Some(limit) = block_limit {
                    live_reasoning_cache.lines.len().saturating_sub(limit)
                } else {
                    0
                };
                let visible_body_rows = live_reasoning_cache.lines.len().saturating_sub(skip);
                let total_thinking_rows = 2 + visible_body_rows;
                let header_idx = out.len();
                out.push(Line::from(vec![
                    Span::styled(
                        "  │ ",
                        Style::default()
                            .fg(running_rail_color(0, total_thinking_rows, spinner_tick))
                            .bg(bg_canvas()),
                    ),
                    Span::styled(
                        format!("{spinner} Thought: {secs:.1}s"),
                        Style::default().fg(thinking_accent()).bg(bg_canvas()),
                    ),
                ]));
                hit_targets.push((header_idx, TranscriptClickTarget::ToggleLiveThinking));
                out.push(Line::from(Span::styled(
                    "  │",
                    Style::default()
                        .fg(running_rail_color(1, total_thinking_rows, spinner_tick))
                        .bg(bg_canvas()),
                )));
                for (bi, rline) in live_reasoning_cache.lines.iter().skip(skip).enumerate() {
                    let rail_color = running_rail_color(2 + bi, total_thinking_rows, spinner_tick);
                    let mut spans = vec![Span::styled(
                        "  │ ",
                        Style::default().fg(rail_color).bg(bg_canvas()),
                    )];
                    for s in &rline.spans {
                        spans.push(Span::styled(
                            s.content.clone(),
                            s.style.fg(text_muted()).bg(bg_canvas()),
                        ));
                    }
                    let row_idx = out.len();
                    out.push(Line::from(spans));
                    hit_targets.push((row_idx, TranscriptClickTarget::ToggleLiveThinking));
                }
            } else {
                let header_idx = out.len();
                out.push(Line::from(vec![
                    Span::styled(
                        "  │ ",
                        Style::default()
                            .fg(running_rail_color(0, 4, spinner_tick))
                            .bg(bg_canvas()),
                    ),
                    Span::styled(
                        format!("{spinner} Thought: {secs:.1}s"),
                        Style::default().fg(thinking_accent()).bg(bg_canvas()),
                    ),
                ]));
                hit_targets.push((header_idx, TranscriptClickTarget::ToggleLiveThinking));
            }
            for (row_off, line) in out[thinking_start..].iter_mut().enumerate() {
                let original = std::mem::take(line);
                *line = crate::commands::chat::tui::appearance::apply_wave_to_line(
                    original,
                    row_off,
                    width,
                    spinner_tick,
                    crate::commands::chat::tui::appearance::WaveSurface::Thinking,
                );
            }
            out.push(Line::default());
        } else {
            let open = view_mode != LiveThinkingView::Collapsed;
            let thinking_limit = if view_mode == LiveThinkingView::Expanded {
                None
            } else {
                block_limit
            };
            push_settled_thinking_block(
                out,
                hit_targets,
                trimmed,
                snap.reasoning_secs,
                open,
                thinking_limit,
                TranscriptClickTarget::ToggleLiveThinking,
                card_inner_w,
            );
        }
    }

    // Live streaming reply text. Re-parsing the WHOLE accumulated reply on
    // every frame is O(reply²) over a long stream, so append-only growth
    // inside a 50ms window reuses the last render — but only while the
    // user is scrolled up reading history. When following the tail
    // (`scroll_from_bottom == 0`), freshness wins: the user is watching
    // the newest lines arrive. Settle replay from the store remains the
    // correctness backstop either way. Width changes always re-parse.
    if !snap.content.trim().is_empty() {
        // Debounce append-only growth only while scrolled up reading history;
        // following the tail always re-parses so the newest lines land on the
        // frame they arrive. Width changes always re-parse, and settle replay
        // from the store still renders the final reply immediately.
        const LIVE_MARKDOWN_DEBOUNCE_MS: u64 = 80;
        let append_only = snap
            .content
            .starts_with(live_content_cache.content.as_str());
        let debounced = scrolled_up
            && live_content_cache.rendered_at.is_some_and(|t| {
                t.elapsed() < std::time::Duration::from_millis(LIVE_MARKDOWN_DEBOUNCE_MS)
            })
            && append_only;
        if (live_content_cache.content != snap.content
            || live_content_cache.card_inner_w != card_inner_w)
            && !debounced
        {
            live_content_cache.content = snap.content.clone();
            live_content_cache.card_inner_w = card_inner_w;
            live_content_cache.rendered_at = Some(std::time::Instant::now());

            live_content_cache.lines.clear();
            live_content_cache.code_regions.clear();
            let (rendered, code_blocks) = render_markdown_with_code(&snap.content, card_inner_w);
            for mline in rendered {
                let mut spans = vec![Span::styled("  ", Style::default().bg(bg_canvas()))];
                spans.extend(mline.spans);
                live_content_cache.lines.push(Line::from(spans));
            }
            live_content_cache.code_regions = code_blocks;
        }
        let live_base = out.len();
        out.extend(live_content_cache.lines.iter().cloned());
        // Smooth breathing streaming cursor on the last arriving line so
        // incoming response text visibly flows in the same accent palette.
        if let Some(last_line) = out.last_mut() {
            let cursor_owned =
                crate::commands::chat::tui::appearance::cursor_frame(spinner_tick / 2);
            let (cursor, cursor_color) =
                if spinner_tick == 0 || crate::commands::chat::tui::reduced_motion() {
                    ("▍", reply_accent())
                } else {
                    let col = scanner_color(ping_pong(spinner_tick / 2, 3));
                    (cursor_owned.as_str(), col)
                };
            last_line.spans.push(Span::styled(
                cursor.to_string(),
                Style::default().fg(cursor_color).bg(bg_canvas()),
            ));
        }
        for block in &live_content_cache.code_regions {
            hit_targets.push((
                live_base + block.first_line,
                TranscriptClickTarget::CopyCodeBlock(block.code.clone()),
            ));
        }
    } else {
        live_content_cache.content.clear();
        live_content_cache.lines.clear();
        live_content_cache.code_regions.clear();
        live_content_cache.rendered_at = None;
        // No idle-status line here: the "Luna: …" phrase lives in the fixed
        // chrome strip above the composer (`build_chrome_lines`), so tool
        // cards and output appended above it cannot push it around.
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_settled_thinking_block(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    trimmed: &str,
    duration_secs: Option<f32>,
    open: bool,
    block_limit: Option<usize>,
    click_target: TranscriptClickTarget,
    card_inner_w: usize,
) {
    let label = match duration_secs {
        Some(secs) => format!("Thought: {secs:.1}s"),
        None => "Thought".to_string(),
    };
    if open {
        let header_idx = out.len();
        out.push(Line::from(vec![
            Span::styled(
                "  │ ",
                Style::default().fg(thinking_accent()).bg(bg_canvas()),
            ),
            Span::styled(
                label,
                Style::default().fg(thinking_accent()).bg(bg_canvas()),
            ),
        ]));
        hit_targets.push((header_idx, click_target.clone()));
        let spacer_idx = out.len();
        out.push(Line::from(Span::styled(
            "  │",
            Style::default().fg(thinking_accent()).bg(bg_canvas()),
        )));
        hit_targets.push((spacer_idx, click_target.clone()));
        // Only the first `block_limit` lines are shown, so a huge thought only needs its
        // head rendered; the hidden count then becomes a plain "(more lines)".
        let (render_src, truncated) = match block_limit {
            Some(limit) => {
                let src = head_text(trimmed, bounded_render_budget(limit));
                (src, src.len() < trimmed.len())
            }
            None => (trimmed, false),
        };
        let rendered = render_markdown(render_src, card_inner_w.saturating_sub(2));
        let total = rendered.len();
        let show = match block_limit {
            Some(limit) => total.min(limit),
            None => total,
        };
        for rline in rendered.into_iter().take(show) {
            let mut spans = vec![Span::styled(
                "  │ ",
                Style::default().fg(border_subtle()).bg(bg_canvas()),
            )];
            for s in rline.spans {
                spans.push(Span::styled(
                    s.content,
                    s.style.fg(text_muted()).bg(bg_canvas()),
                ));
            }
            let row_idx = out.len();
            out.push(Line::from(spans));
            hit_targets.push((row_idx, click_target.clone()));
        }
        let hidden = total.saturating_sub(show);
        if hidden > 0 || truncated {
            let row_idx = out.len();
            let note = if truncated {
                "… (more lines)".to_string()
            } else {
                format!("… ({hidden} more lines)")
            };
            out.push(Line::from(vec![
                Span::styled("  │ ", Style::default().fg(border_subtle()).bg(bg_canvas())),
                Span::styled(note, Style::default().fg(text_dim()).bg(bg_canvas())),
            ]));
            hit_targets.push((row_idx, click_target.clone()));
        }
        out.push(Line::default());
    } else {
        let line_count = trimmed.lines().count().max(1);
        let unit = if line_count == 1 { "line" } else { "lines" };
        let row_idx = out.len();
        out.push(Line::from(vec![
            Span::styled("  │ ", Style::default().fg(border_subtle()).bg(bg_canvas())),
            Span::styled(
                format!("▸ {label} ({line_count} {unit})"),
                Style::default().fg(thinking_accent()).bg(bg_canvas()),
            ),
        ]));
        hit_targets.push((row_idx, click_target));
        out.push(Line::default());
    }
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
        "patch" | "edit" | "apply_patch" => {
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

pub(crate) fn push_card_row(
    out: &mut Vec<Line<'static>>,
    hit_targets: Option<&mut Vec<(usize, TranscriptClickTarget)>>,
    click_target: Option<&TranscriptClickTarget>,
    border_color: Color,
    width: usize,
    content_spans: Vec<Span<'static>>,
) {
    let max_inner = width.saturating_sub(3);
    let mut clamped_spans = Vec::with_capacity(content_spans.len());
    let mut content_w = 0usize;

    for span in content_spans {
        let clean = clean_terminal_text(&span.content);
        let mut span_text = String::new();
        for ch in clean.chars() {
            let cw = ch.width().unwrap_or(0);
            if content_w + cw > max_inner {
                break;
            }
            span_text.push(ch);
            content_w += cw;
        }
        if !span_text.is_empty() {
            clamped_spans.push(Span::styled(span_text, span.style));
        }
        if content_w >= max_inner {
            break;
        }
    }

    let pad = width.saturating_sub(3 + content_w);
    let mut spans = vec![
        Span::styled("│", Style::default().fg(border_color).bg(bg_surface())),
        Span::styled("  ", Style::default().bg(bg_surface())),
    ];
    spans.extend(clamped_spans);
    if pad > 0 {
        spans.push(Span::styled(
            " ".repeat(pad),
            Style::default().bg(bg_surface()),
        ));
    }
    let row_idx = out.len();
    out.push(Line::from(spans));
    if let (Some(targets), Some(target)) = (hit_targets, click_target) {
        targets.push((row_idx, target.clone()));
    }
}

pub(crate) fn push_card_blank_row(
    out: &mut Vec<Line<'static>>,
    hit_targets: Option<&mut Vec<(usize, TranscriptClickTarget)>>,
    click_target: Option<&TranscriptClickTarget>,
    border_color: Color,
    width: usize,
) {
    let blank_fill = " ".repeat(width.saturating_sub(1));
    let row_idx = out.len();
    out.push(Line::from(vec![
        Span::styled("│", Style::default().fg(border_color).bg(bg_surface())),
        Span::styled(blank_fill, Style::default().bg(bg_surface())),
    ]));
    if let (Some(targets), Some(target)) = (hit_targets, click_target) {
        targets.push((row_idx, target.clone()));
    }
}

/// Push one diff row inside a completed tool card: `+` / `-` lines render as
/// clean inset tinted strips (`diff_add_bg` / `diff_del_bg`) with a bold
/// sign gutter and crisp `text_primary` code text; `@@` hunks use `cyan_link`;
/// file headers and context lines stay muted on `bg_surface`.
fn push_diff_card_row(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    click_target: &TranscriptClickTarget,
    border_color: Color,
    width: usize,
    card_inner_w: usize,
    raw_diff: &str,
) {
    let clean = clean_terminal_text(raw_diff);
    let trimmed_start = clean.trim_start();
    // Optional `<digits> ` line-number gutter before `+` / `-` (e.g. `  100 + code`).
    let (num_bytes, marker_rest) = {
        let digits_len = trimmed_start
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len > 0 && trimmed_start.as_bytes().get(digits_len) == Some(&b' ') {
            let after_num = &trimmed_start[digits_len + 1..];
            let ws_len = clean.len() - trimmed_start.len();
            (ws_len + digits_len + 1, after_num)
        } else {
            (0, trimmed_start)
        }
    };
    let is_add = marker_rest.starts_with('+') && !marker_rest.starts_with("+++");
    let is_del = marker_rest.starts_with('-') && !marker_rest.starts_with("---");

    if (!is_add && !is_del) || width < 6 {
        let color = if trimmed_start.starts_with("@@") {
            cyan_link()
        } else if is_add {
            green_ok()
        } else if is_del {
            red_err()
        } else {
            text_muted()
        };
        push_card_row(
            out,
            Some(hit_targets),
            Some(click_target),
            border_color,
            width,
            vec![Span::styled(
                truncate_str(&clean, card_inner_w),
                Style::default().fg(color).bg(bg_surface()),
            )],
        );
        return;
    }

    let (row_bg, sign_fg) = if is_add {
        (diff_add_bg(), green_ok())
    } else {
        (diff_del_bg(), red_err())
    };
    // Inset strip: `│` (1) + `  ` (2) + tinted strip (`width - 4`) + ` ` (1) = `width`.
    let strip_w = width.saturating_sub(4);
    let (num_part, sign_part, body_part) = if num_bytes > 0 {
        let sign_end = num_bytes + 1;
        (
            &clean[..num_bytes],
            &clean[num_bytes..sign_end],
            &clean[sign_end..],
        )
    } else {
        let ws_bytes = clean.len() - trimmed_start.len();
        let sign_end = ws_bytes + 1;
        ("", &clean[..sign_end], &clean[sign_end..])
    };

    let mut used_w = 0usize;
    let mut take_clamped = |src: &str| -> String {
        let mut buf = String::new();
        for ch in src.chars() {
            let cw = ch.width().unwrap_or(0);
            if used_w + cw > strip_w {
                break;
            }
            buf.push(ch);
            used_w += cw;
        }
        buf
    };
    let clamped_num = take_clamped(num_part);
    let clamped_sign = take_clamped(sign_part);
    let clamped_body = take_clamped(body_part);
    let strip_pad = strip_w.saturating_sub(used_w);

    let mut spans = vec![
        Span::styled("│", Style::default().fg(border_color).bg(bg_surface())),
        Span::styled("  ", Style::default().bg(bg_surface())),
    ];
    if !clamped_num.is_empty() {
        spans.push(Span::styled(
            clamped_num,
            Style::default().fg(text_dim()).bg(row_bg),
        ));
    }
    if !clamped_sign.is_empty() {
        spans.push(Span::styled(
            clamped_sign,
            Style::default()
                .fg(sign_fg)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if !clamped_body.is_empty() {
        spans.push(Span::styled(
            clamped_body,
            Style::default().fg(text_primary()).bg(row_bg),
        ));
    }
    if strip_pad > 0 {
        spans.push(Span::styled(
            " ".repeat(strip_pad),
            Style::default().bg(row_bg),
        ));
    }
    spans.push(Span::styled(" ", Style::default().bg(bg_surface())));

    let row_idx = out.len();
    out.push(Line::from(spans));
    hit_targets.push((row_idx, click_target.clone()));
}

/// Short elapsed label for a finished call: sub-50ms runs would round to a misleading
/// `0.0s` at one decimal, so they read in milliseconds instead.
fn tool_duration_label(secs: f32) -> String {
    if secs < 0.05 {
        format!("{}ms", (secs * 1000.0).round() as u64)
    } else {
        format!("{secs:.1}s")
    }
}

#[allow(clippy::too_many_arguments)]
fn push_background_resume_notice_if_sentinel(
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

/// Maximum number of task rows shown in a folded inline to-do card.
pub(crate) const MAX_TODO_PANEL_ROWS: usize = 6;
/// Minimum card width before showing the fold/expand hint on the header row.
const TODO_HINT_MIN_WIDTH: usize = 52;

/// Pad a styled line on `bg` so the card surface spans the full `width`.
fn pad_todo_line(mut spans: Vec<Span<'static>>, width: usize, bg: Color) -> Line<'static> {
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    if width > used {
        spans.push(Span::styled(
            " ".repeat(width - used),
            Style::default().bg(bg),
        ));
    }
    Line::from(spans)
}

fn parse_todo_status_word(word: &str) -> Option<harness_core::tools::todo::TodoStatus> {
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
fn parse_todo_full_line(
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
fn parse_todo_added_line(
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
fn strip_todo_count_suffix(line: &str) -> &str {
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
fn removed_ids_from_call(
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
    let is_legacy_multi = lines.len() > 1 && full_rows.len() >= 2;
    let is_pure_full_list =
        !is_update_delta && !full_rows.is_empty() && full_rows.len() == full_source.len();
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

    // 5. Single-row `update` delta: `[id] status text (x/y tasks completed)`.
    if let Some((id, status, text)) = parse_todo_full_line(strip_todo_count_suffix(first)) {
        if let Some(existing) = state.items.iter_mut().find(|it| it.id == id) {
            existing.status = status;
            if !text.is_empty() {
                existing.text = text;
            }
        } else {
            state.items.push(TodoItem { id, text, status });
        }
        let mut changed = HashSet::new();
        changed.insert(id);
        return changed;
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

fn todo_header_prefix(arguments: Option<&serde_json::Value>) -> &'static str {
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
    let spinner = crate::commands::chat::tui::appearance::spinner_frame(spinner_tick);
    let is_subagent = matches!(tool_name, "delegate_task" | "subagent");
    let is_file_edit = matches!(
        tool_name,
        "patch" | "edit" | "apply_patch" | "edit_file" | "write_file" | "write"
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
            "patch" | "apply_patch" => "Patch in progress",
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

/// The settled compaction divider: OpenCode's message-divider — a thin rule either side of a
/// centered `⋮· Compaction` label — drawn below an optional empty canvas row in the conversation.
/// The rule and label are muted on the canvas (never the warning yellow, never a bordered box);
/// the fold's summary follows as plain transcript text. The turn footer below it
/// (`Compacted · model · duration`) stays the provenance line, as for every turn.
pub(crate) fn push_compaction_card(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    summary: &str,
    width: usize,
    card_inner_w: usize,
) {
    out.push(Line::default());
    push_compaction_divider(out, width);
    out.push(Line::default());
    let summary = summary.trim();
    if !summary.is_empty() {
        let wrap_w = card_inner_w.max(8);
        let (rendered, code_blocks) = render_markdown_with_code(summary, wrap_w);
        let md_base = out.len();
        for mline in rendered {
            let mut spans = vec![Span::styled("  ", Style::default().bg(bg_canvas()))];
            spans.extend(mline.spans);
            out.push(Line::from(spans));
        }
        for block in code_blocks {
            hit_targets.push((
                md_base + block.first_line,
                TranscriptClickTarget::CopyCodeBlock(block.code),
            ));
        }
    }
}

/// One divider row: a muted `─` rule either side of the centered `⋮· Compaction` label.
/// The whole row is drawn with [`bg_canvas`], so it never reads as a raised or warning box.
/// Falls back to a lone label on a very narrow terminal where no rule fits.
fn push_compaction_divider(out: &mut Vec<Line<'static>>, width: usize) {
    let label = "⋮· Compaction";
    let label_w = label.width();
    let gap = 2usize;
    let avail = width.saturating_sub(label_w + gap * 2);
    let fg = text_muted();
    if avail == 0 {
        out.push(Line::from(Span::styled(
            label.to_string(),
            Style::default().fg(fg).bg(bg_canvas()),
        )));
        return;
    }
    let left = avail / 2;
    let right = avail - left;
    out.push(Line::from(vec![
        Span::styled("─".repeat(left), Style::default().fg(fg).bg(bg_canvas())),
        Span::styled(" ".repeat(gap), Style::default().fg(fg).bg(bg_canvas())),
        Span::styled(label.to_string(), Style::default().fg(fg).bg(bg_canvas())),
        Span::styled(" ".repeat(gap), Style::default().fg(fg).bg(bg_canvas())),
        Span::styled("─".repeat(right), Style::default().fg(fg).bg(bg_canvas())),
    ]));
}

/// The in-flight compaction divider: the same rule, drawn in the conversation while the fold
/// runs (never as chrome above the composer), with one plain muted status row below it —
/// spinner, what is being folded and why, and the elapsed time. No bordered box replaces it.
pub(crate) fn push_compaction_running_card(
    out: &mut Vec<Line<'static>>,
    forced: bool,
    secs: f32,
    spinner_tick: usize,
    width: usize,
) {
    let hold = crate::commands::chat::tui::appearance::compaction_spin_hold();
    let spinner = crate::commands::chat::tui::appearance::spinner_frame(spinner_tick / hold);
    let why = if forced { "requested" } else { "automatic" };
    out.push(Line::default());
    push_compaction_divider(out, width);
    out.push(Line::default());
    let row = Line::from(vec![
        Span::styled("  ", Style::default().bg(bg_canvas())),
        Span::styled(
            format!("{spinner} "),
            Style::default().fg(accent_coral()).bg(bg_canvas()),
        ),
        Span::styled(
            format!("Compaction in progress — {why} · {secs:.1}s"),
            Style::default().fg(text_muted()).bg(bg_canvas()),
        ),
    ]);
    out.push(crate::commands::chat::tui::appearance::apply_wave_to_line(
        row,
        0,
        width,
        spinner_tick,
        crate::commands::chat::tui::appearance::WaveSurface::Compaction,
    ));
}

pub(crate) fn push_user_card(
    out: &mut Vec<Line<'static>>,
    query: &str,
    width: usize,
    inner_w: usize,
) {
    push_user_card_tagged(out, query, width, inner_w, None);
}

/// Finished-subagent notice, plain text (no box/background): `↳ <Agent>
/// finished|failed` title directly over the first 4–5 output lines
/// inline in the transcript. `title` comes from the item's
/// `call_formatted` so replay keeps the same heading.
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_subagent_finished_card(
    out: &mut Vec<Line<'static>>,
    failed: bool,
    title: &str,
    body: &str,
    width: usize,
    card_inner_w: usize,
    limit: Option<usize>,
    hit_targets: Option<(
        &mut Vec<(usize, TranscriptClickTarget)>,
        TranscriptClickTarget,
    )>,
) {
    let _ = width;
    let start_rows = out.len();
    let title_color = if failed {
        red_err()
    } else if title.trim_start().starts_with("↳ Background job") {
        job_accent()
    } else {
        subagent_accent()
    };
    let title_owned: String = if title.trim().is_empty() {
        (if failed {
            "↳ General failed"
        } else {
            "↳ General finished"
        })
        .to_string()
    } else {
        title.trim().to_string()
    };
    out.push(Line::from(vec![
        Span::styled("  ", Style::default().bg(bg_canvas())),
        Span::styled(
            title_owned,
            Style::default()
                .fg(title_color)
                .bg(bg_canvas())
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    let show_limit = match limit {
        Some(l) => l.clamp(4, 5),
        None => usize::MAX,
    };
    let body_lines: Vec<&str> = body.lines().filter(|l| !l.trim().is_empty()).collect();
    let total = body_lines.len();
    let show = total.min(show_limit);
    for line in &body_lines[..show] {
        out.push(Line::from(vec![
            Span::styled("  ", Style::default().bg(bg_canvas())),
            Span::styled(
                truncate_str(&clean_terminal_text(line), card_inner_w),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            ),
        ]));
    }
    let hidden = total.saturating_sub(show);
    if hidden > 0 {
        let noun = if hidden == 1 { "line" } else { "lines" };
        out.push(Line::from(vec![
            Span::styled("  ", Style::default().bg(bg_canvas())),
            Span::styled(
                format!("… ({hidden} more {noun})"),
                Style::default().fg(text_dim()).bg(bg_canvas()),
            ),
        ]));
    }
    if let Some((hits, target)) = hit_targets {
        push_hit_rows(hits, start_rows, out.len() - start_rows, &target);
    }
}

/// A steer's own hit table for one rendered card, mirroring the thinking
/// blocks: every rendered row toggles the same step, so the collapsed card
/// expands on click and the expanded card collapses back. `base` is the row
/// index of the card's first line in `out` before rendering.
fn push_hit_rows(
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    base: usize,
    rows: usize,
    target: &TranscriptClickTarget,
) {
    for i in 0..rows {
        hit_targets.push((base + i, target.clone()));
    }
}

/// [`push_user_card`] with a delivery-status tag row under the message.
///
/// Mid-turn messages (redirects via Enter, `/steer` guidance) used to render as
/// plain cards indistinguishable from the opening prompt, so a steer that had
/// only been *accepted* looked exactly like one already delivered. The tag
/// (`↳ redirecting now`, `⏸ held until …`, `Steer · …`) names the state; the
/// card body stays the message text untouched, because observers dedupe on it.
pub(crate) fn push_user_card_tagged(
    out: &mut Vec<Line<'static>>,
    query: &str,
    width: usize,
    inner_w: usize,
    tag: Option<(&str, Color)>,
) {
    push_user_card_capped(out, query, width, inner_w, tag, None, None);
}

/// [`push_user_card_tagged`] with the display block limit applied to the
/// body: collapsed steer cards show only the first `limit` wrapped lines
/// (plus a `… (N more lines)` footer) instead of the full message, exactly
/// like thinking and tool blocks. `None` (expanded, or unset) shows all.
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_user_card_capped(
    out: &mut Vec<Line<'static>>,
    query: &str,
    width: usize,
    inner_w: usize,
    tag: Option<(&str, Color)>,
    limit: Option<usize>,
    hit_targets: Option<(
        &mut Vec<(usize, TranscriptClickTarget)>,
        TranscriptClickTarget,
    )>,
) {
    let start_rows = out.len();
    // Rail takes the delivery tag's colour (steer/interrupt states), falling
    // back to the plain user-message coral.
    let rail_color = tag.map(|(_, c)| c).unwrap_or_else(accent_coral);
    let blank_fill = " ".repeat(width.saturating_sub(1));
    out.push(Line::from(vec![
        Span::styled("▎", Style::default().fg(rail_color).bg(bg_surface())),
        Span::styled(blank_fill.clone(), Style::default().bg(bg_surface())),
    ]));

    let max_inner = width.saturating_sub(3);
    let wrapped = wrap_plain_text(query.trim(), inner_w.min(max_inner));
    let total = wrapped.len();
    let show = limit.map(|l| total.min(l)).unwrap_or(total);
    let hidden = total.saturating_sub(show);
    for line in wrapped.into_iter().take(show) {
        let pad = width.saturating_sub(3 + line.width());
        let mut spans = vec![
            Span::styled("▎", Style::default().fg(rail_color).bg(bg_surface())),
            Span::styled("  ", Style::default().bg(bg_surface())),
        ];
        spans.extend(styled_composer_line_spans(&line));
        spans.push(Span::styled(
            " ".repeat(pad),
            Style::default().bg(bg_surface()),
        ));
        out.push(Line::from(spans));
    }

    if hidden > 0 {
        let noun = if hidden == 1 { "line" } else { "lines" };
        let note = format!("… ({hidden} more {noun})");
        let pad = width.saturating_sub(3 + note.width());
        out.push(Line::from(vec![
            Span::styled("▎", Style::default().fg(rail_color).bg(bg_surface())),
            Span::styled("  ", Style::default().bg(bg_surface())),
            Span::styled(note, Style::default().fg(text_dim()).bg(bg_surface())),
            Span::styled(" ".repeat(pad), Style::default().bg(bg_surface())),
        ]));
    }

    if let Some((tag_text, tag_color)) = tag {
        let tag_text = tag_text.trim();
        if !tag_text.is_empty() {
            // The tag gets whatever width the caution keeps for the body text;
            // at really narrow widths the message wins and the tag drops.
            let avail = inner_w.min(max_inner);
            if avail >= 12 {
                let clipped = truncate_str(tag_text, avail);
                let pad = width.saturating_sub(3 + clipped.width());
                out.push(Line::from(vec![
                    Span::styled("▎", Style::default().fg(rail_color).bg(bg_surface())),
                    Span::styled("  ", Style::default().bg(bg_surface())),
                    Span::styled(
                        clipped,
                        Style::default()
                            .fg(tag_color)
                            .bg(bg_surface())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg_surface())),
                ]));
            }
        }
    }

    out.push(Line::from(vec![
        Span::styled("▎", Style::default().fg(rail_color).bg(bg_surface())),
        Span::styled(blank_fill, Style::default().bg(bg_surface())),
    ]));

    if let Some((hits, target)) = hit_targets {
        push_hit_rows(hits, start_rows, out.len() - start_rows, &target);
    }
}

/// Delivery-status tag for a mid-turn user card, read off the card itself.
///
/// `result_formatted` carries it (see `TurnProcessItem::user_message`):
/// the submit path stamps `↳ redirecting now` / `⏸ held …` after the interrupt
/// outcome is known, `/steer` cards carry `Steer: …` in their text, and
/// observer-delivered cards keep the constructor's `✓ delivered`. Anything
/// unrecognised (including `None` for an older saved item) renders untagged,
/// so replayed and settled cards are unchanged.
fn user_message_card_tag(
    item: &crate::commands::chat::render::TurnProcessItem,
) -> Option<(&'static str, Color)> {
    let status = item.result_formatted.trim();
    if status.is_empty() {
        return None;
    }
    if status.contains("redirect") {
        Some(("↳ redirecting now", steer_accent()))
    } else if status.contains("held until the subagent finishes") {
        Some(("⏸ held until the subagent finishes", yellow_warn()))
    } else if status.contains("held") {
        Some(("⏸ held until the running tool finishes", yellow_warn()))
    } else if item.output.trim_start().starts_with("Steer:") {
        Some(("⏩ steer · delivered into this turn", steer_accent()))
    } else {
        None
    }
}

pub(crate) fn render_slash_popup(
    frame: &mut Frame,
    screen: Rect,
    composer_rect: Rect,
    st: &TuiState,
) {
    // Grow with the space above the composer instead of a fixed eight rows.
    let space_above = composer_rect.y.saturating_sub(screen.y + 1) as usize;
    let max_items = st
        .slash_popup
        .matches
        .len()
        .min(space_above.saturating_sub(2))
        .min(16);
    if max_items == 0 {
        return;
    }
    let popup_h = (max_items + 2) as u16;
    // Follow the composer width so a wider terminal shows the descriptions in full.
    let popup_w = composer_rect.width.min(screen.width);
    let popup_rect = Rect {
        x: composer_rect.x,
        y: composer_rect.y - popup_h,
        width: popup_w,
        height: popup_h,
    };

    frame.render_widget(Clear, popup_rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_subtle()).bg(bg_elevated()))
        .style(Style::default().bg(bg_elevated()))
        .title(Span::styled(
            " Commands ",
            Style::default().fg(text_muted()).bg(bg_elevated()),
        ));
    let inner = block.inner(popup_rect);
    frame.render_widget(block, popup_rect);

    let scroll = st
        .slash_popup
        .selected
        .saturating_sub(max_items.saturating_sub(1));
    // One shared column for the descriptions, so they line up instead of trailing each name.
    let name_col = st
        .slash_popup
        .matches
        .iter()
        .map(|entry| entry.name.width())
        .max()
        .unwrap_or(0)
        + 1;
    let rows: Vec<Line<'static>> = st
        .slash_popup
        .matches
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_items)
        .map(|(idx, entry)| {
            let sel = idx == st.slash_popup.selected;
            let bg = if sel { bg_selected() } else { bg_elevated() };
            let name_fg = if sel { accent_coral() } else { text_primary() };
            let desc_w = (inner.width as usize).saturating_sub(name_col + 2);
            let desc = truncate_str(&entry.details, desc_w);
            let pad = (inner.width as usize).saturating_sub(name_col + 2 + desc.width());
            let name_pad = name_col.saturating_sub(entry.name.width());
            Line::from(vec![
                Span::styled(
                    format!(" {}{} ", entry.name, " ".repeat(name_pad)),
                    Style::default()
                        .fg(name_fg)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(desc, Style::default().fg(text_muted()).bg(bg)),
                Span::styled(" ".repeat(pad), Style::default().bg(bg)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(rows), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>()
    }

    fn idle_snap() -> TuiLiveSnapshot {
        TuiLiveSnapshot::default()
    }

    fn tool_item(tool_name: &str, running: bool) -> crate::commands::chat::render::TurnProcessItem {
        crate::commands::chat::render::TurnProcessItem {
            tool_name: tool_name.to_string(),
            call_formatted: format!("{tool_name}()"),
            result_formatted: if running {
                String::new()
            } else {
                "done".to_string()
            },
            diff_lines: Vec::new(),
            output: String::new(),
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }
    }

    #[test]
    fn idle_line_never_shows_a_timer_or_thinking_word() {
        let snap = idle_snap();
        for bucket in 0..LUNA_GENERIC_LINES.len() {
            let secs = bucket as f32 * LUNA_STATUS_BUCKET_SECS + 1.0;
            let line = luna_thinking_line(&snap, &[], 0, secs);
            assert!(!line.contains("Thinking"), "{line}");
            assert!(
                !line.chars().any(|c| c.is_ascii_digit()),
                "no timer digits in idle line: {line}"
            );
            assert!(
                line.chars().any(|c| (c as u32) >= 0x2000),
                "idle line carries an emoticon: {line}"
            );
        }
    }

    #[test]
    fn idle_branch_renders_the_helper_line_without_a_timer() {
        let snap = idle_snap();
        let mut out: Vec<Line<'static>> = Vec::new();
        let mut hits = Vec::new();
        let mut content_cache = crate::commands::chat::tui::state::LiveContentCache::default();
        let mut reasoning_cache = crate::commands::chat::tui::state::LiveReasoningCache::default();
        let mut active_cache = Vec::new();
        render_active_turn_process(
            &mut out,
            &mut hits,
            &mut content_cache,
            &mut reasoning_cache,
            &mut active_cache,
            &snap,
            &[],
            false,
            false,
            None,
            &std::collections::HashSet::new(),
            &std::collections::HashSet::new(),
            LiveThinkingView::Tail,
            0,
            12.3,
            84,
            80,
            false,
            false,
        );
        let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(
            out.is_empty(),
            "idle branch renders nothing into the transcript (status phrase \
             lives in the chrome strip; see \
             idle_turn_status_is_the_last_chrome_row): {joined}"
        );
        assert!(
            !joined.contains("Luna is"),
            "status phrase moved to the chrome strip: {joined}"
        );
        assert!(!joined.contains("Thinking…"), "no timer word: {joined}");
        assert!(!joined.contains("12.3s"), "no turn timer: {joined}");
        assert!(
            !joined.contains("Thought:"),
            "other branches untouched: {joined}"
        );
    }

    #[test]
    fn successive_slow_buckets_never_repeat_back_to_back() {
        let snap = idle_snap();
        let mut prev: Option<&'static str> = None;
        // Sweep three full pool cycles: the stride bag must visit every
        // line before any repeats, and never repeat back-to-back, including
        // across the cycle boundary.
        let mut seen: std::collections::HashSet<&'static str> = std::collections::HashSet::new();
        for bucket in 0..(LUNA_GENERIC_LINES.len() * 3) {
            let secs = bucket as f32 * LUNA_STATUS_BUCKET_SECS + 1.0;
            let line = luna_thinking_line(&snap, &[], 0, secs);
            assert_ne!(
                Some(line),
                prev,
                "immediate repeat at bucket {bucket}: {line}"
            );
            if bucket < LUNA_GENERIC_LINES.len() {
                assert!(seen.insert(line), "first cycle repeats {line} at {bucket}");
            }
            prev = Some(line);
        }
        assert_eq!(
            seen.len(),
            LUNA_GENERIC_LINES.len(),
            "first cycle visits every generic line exactly once"
        );
        // Same bucket, later fast ticks: line must stay put (no flicker).
        // With no turn clock the tick fallback (63 ticks ≈ 5s) drives the
        // bucket, so ticks 0..63 must all agree.
        let first = luna_thinking_line(&snap, &[], 0, 0.0);
        for tick in 1..63 {
            assert_eq!(
                luna_thinking_line(&snap, &[], tick, 0.0),
                first,
                "tick {tick}"
            );
        }
    }

    #[test]
    fn later_turns_start_on_a_different_line_than_the_first() {
        // The global spinner tick folds into a per-turn offset, so a turn
        // begun after the tick has advanced does not open on the pool's
        // first phrase like the very first turn did.
        let snap = idle_snap();
        let first_turn_start = luna_thinking_line(&snap, &[], 0, 1.0);
        // tick 63*7 is still bucket 0 of the fallback clock in a real turn,
        // but the offset (spinner_tick / 63) must have moved the pick.
        let later_turn_start = luna_thinking_line(&snap, &[], 63 * 7, 1.0);
        assert_ne!(
            first_turn_start, later_turn_start,
            "offset failed to shift the starting line"
        );
    }

    #[test]
    fn delegate_context_yields_a_hiring_line() {
        let mut snap = idle_snap();
        snap.delegate_count = 1;
        let line = luna_thinking_line(&snap, &[], 0, 1.0);
        assert!(LUNA_DELEGATE_LINES.contains(&line), "{line}");
        assert!(
            line.chars().any(|c| (c as u32) >= 0x2000),
            "delegate line carries an emoticon: {line}"
        );

        let mut snap2 = idle_snap();
        snap2.activity_tool_name = Some("delegate_task".to_string());
        assert!(LUNA_DELEGATE_LINES.contains(&luna_thinking_line(&snap2, &[], 0, 1.0)));

        let running = vec![tool_item("delegate_task", true)];
        assert!(LUNA_DELEGATE_LINES.contains(&luna_thinking_line(&idle_snap(), &running, 0, 1.0)));
    }

    #[test]
    fn named_tool_context_yields_the_mapped_task_line() {
        let read_pool = luna_tool_lines("read_file").expect("mapped");
        let mut snap = idle_snap();
        snap.activity_tool_name = Some("read_file".to_string());
        assert!(
            read_pool.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "read context must yield a read_file pool line"
        );

        let terminal_pool = luna_tool_lines("terminal").expect("mapped");
        let mut snap = idle_snap();
        snap.activity_tool_name = Some("terminal".to_string());
        let line = luna_thinking_line(&snap, &[], 0, 1.0);
        assert!(terminal_pool.contains(&line), "{line}");

        let patch_pool = luna_tool_lines("patch").expect("mapped");
        let running = vec![tool_item("patch", true)];
        assert!(patch_pool.contains(&luna_thinking_line(&idle_snap(), &running, 0, 1.0)));
    }

    #[test]
    fn status_pool_follows_what_the_call_is_doing() {
        // adb commands read as device work, whatever the tool name is.
        let mut snap = idle_snap();
        snap.activity_tool_name = Some("terminal".to_string());
        snap.activity_args = Some(serde_json::json!({"command": "adb shell screencap -p"}));
        assert!(
            LUNA_DEVICE_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "adb must yield device lines"
        );

        // git commands read as git work.
        snap.activity_args = Some(serde_json::json!({"command": "git -C shiina diff --stat"}));
        assert!(
            LUNA_GIT_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "git must yield git lines"
        );

        // Wrappers and env prefixes do not hide the real program.
        snap.activity_args = Some(serde_json::json!({"command": "sudo adb reboot"}));
        assert!(
            LUNA_DEVICE_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "sudo adb must yield device lines"
        );

        // Compound commands lead with the first program.
        snap.activity_args = Some(serde_json::json!({"command": "cargo test; echo done"}));
        assert!(
            LUNA_BUILD_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "cargo must yield build lines"
        );

        // Path context: Kotlin files and screenshots name themselves.
        let mut snap = idle_snap();
        snap.activity_tool_name = Some("read_file".to_string());
        snap.activity_args = Some(serde_json::json!({"path": "shiina/src/MainActivity.kt"}));
        assert!(
            LUNA_ANDROID_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            ".kt must yield Android lines"
        );
        snap.activity_tool_name = Some("view_image".to_string());
        snap.activity_args = Some(serde_json::json!({"path": "shots/home.png"}));
        assert!(
            LUNA_IMAGE_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            ".png must yield image lines"
        );

        // In-flight items classify by their own arguments too.
        let mut item = tool_item("terminal", true);
        item.arguments = Some(serde_json::json!({"command": "docker logs app"}));
        assert!(
            LUNA_OPS_LINES.contains(&luna_thinking_line(&idle_snap(), &[item], 0, 1.0)),
            "in-flight docker must yield ops lines"
        );

        // Foreground tool beats an in-flight delegate for the status flavour.
        let mut snap = idle_snap();
        snap.delegate_count = 1;
        snap.activity_tool_name = Some("terminal".to_string());
        snap.activity_args = Some(serde_json::json!({"command": "adb devices"}));
        let line = luna_thinking_line(&snap, &[], 0, 1.0);
        assert!(
            LUNA_DEVICE_LINES.contains(&line),
            "foreground adb must win over delegate: {line}"
        );
    }

    #[test]
    fn every_pool_line_is_short_and_carries_an_emoticon() {
        const MAX_W: usize = 44;
        let mut all: Vec<&'static str> = LUNA_GENERIC_LINES
            .iter()
            .chain(LUNA_DELEGATE_LINES.iter())
            .copied()
            .collect();
        for tool in [
            "terminal",
            "read_file",
            "patch",
            "search_files",
            "list_files",
            "write_file",
            "web_search",
            "web_fetch",
            "memory_search",
        ] {
            let pool = luna_tool_lines(tool).expect("mapped");
            all.extend(pool.iter().copied());
        }
        // Context pools (command/path classified) obey the same ceiling.
        for (tool, args) in [
            (
                "terminal",
                serde_json::json!({"command": "adb shell input tap 100 200"}),
            ),
            (
                "terminal",
                serde_json::json!({"command": "git diff --stat"}),
            ),
            (
                "terminal",
                serde_json::json!({"command": "cargo test --workspace"}),
            ),
            ("terminal", serde_json::json!({"command": "docker ps"})),
            (
                "terminal",
                serde_json::json!({"command": "ssh host uptime"}),
            ),
            (
                "terminal",
                serde_json::json!({"command": "curl -s https://x"}),
            ),
            (
                "read_file",
                serde_json::json!({"path": "src/MainActivity.kt"}),
            ),
            ("read_file", serde_json::json!({"path": "src/lib.rs"})),
            (
                "view_image",
                serde_json::json!({"path": "shots/screen.png"}),
            ),
            ("read_file", serde_json::json!({"path": "README.md"})),
        ] {
            let pool = luna_context_pool(tool, Some(&args), None).expect("context mapped");
            all.extend(pool.iter().copied());
        }
        for line in &all {
            assert!(!line.trim().is_empty(), "pool line not blank");
            assert!(line.width() <= MAX_W, "{line} is {} wide", line.width());
            assert!(
                line.chars().any(|c| (c as u32) >= 0x2000),
                "line carries an emoticon: {line}"
            );
        }
        // Openings deliberately vary, so no single prefix carries the pool:
        // the generic pool must contain at least one line of each shape.
        let has = |prefix: &str| LUNA_GENERIC_LINES.iter().any(|l| l.starts_with(prefix));
        assert!(has("Luna is "), "generic pool keeps some 'Luna is' lines");
        assert!(has("Luna's "), "generic pool keeps some \"Luna's\" lines");
        assert!(has("Luna: "), "generic pool keeps some 'Luna:' lines");
        assert!(
            LUNA_GENERIC_LINES
                .iter()
                .any(|l| l.chars().next().is_some_and(|c| (c as u32) >= 0x2000)),
            "generic pool keeps some emoji-first lines"
        );
        assert!(
            LUNA_GENERIC_LINES
                .iter()
                .any(|l| l.chars().next().is_some_and(|c| c.is_ascii_uppercase())),
            "generic pool keeps some bare-fragment lines"
        );
        assert!(LUNA_GENERIC_LINES.len() >= 16, "generic pool is varied");
        assert!(LUNA_DELEGATE_LINES.len() >= 6, "delegate pool is varied");
    }

    #[test]
    fn ping_pong_and_unfold_curve_are_smooth_and_bounded() {
        let wave: Vec<usize> = (0..10).map(|s| ping_pong(s, 3)).collect();
        assert_eq!(wave, vec![0, 1, 2, 3, 2, 1, 0, 1, 2, 3]);
        assert_eq!(ping_pong(5, 0), 0);

        let curve: Vec<usize> = (0..6).map(|age| unfold_visible_body(age, 12)).collect();
        assert_eq!(curve, vec![0, 2, 4, 7, 11, 12]);
        assert_eq!(unfold_visible_body(0, 0), 0);
    }

    #[test]
    fn running_patch_card_uses_full_box_wave_without_indeterminate_track() {
        let mut out = Vec::new();
        let mut hits = Vec::new();
        let args = serde_json::json!({ "path": "src/render/cards.rs" });
        push_running_tool_card(
            &mut out,
            &mut hits,
            Some(TranscriptClickTarget::ToggleLiveToolStep(0)),
            false,
            None,
            "patch",
            Some(&args),
            None,
            None,
            0.4,
            0,
            &[],
            16,
            80,
            76,
        );
        let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(
            joined.contains("Patch in progress - src/render/cards.rs (0.4s)"),
            "expected patch-in-progress header with filename, got:\n{joined}"
        );
        assert!(
            !joined.contains("preparing diff…"),
            "old indeterminate text track must be replaced by full-box wave:\n{joined}"
        );
        // Boxed card invariant: top & bottom padding rows start with `│`.
        assert!(is_card_blank_row(&out[0]), "top padding row must be boxed");
        assert!(
            is_card_blank_row(&out[out.len() - 2]),
            "bottom padding row must stay boxed"
        );
        // When animating on a color terminal, wave blends multiple RGB spans across the box.
        if !crate::commands::chat::tui::theme::mono_requested()
            && !crate::commands::chat::tui::reduced_motion()
        {
            assert!(
                out[0].spans.len() > 2,
                "expected smooth multi-span RGB wave on running card padding row, got {:?}",
                out[0].spans
            );
        }
        assert!(
            hits.iter()
                .any(|(_, t)| *t == TranscriptClickTarget::ToggleLiveToolStep(0)),
            "running patch card must remain clickable"
        );
    }

    #[test]
    fn completed_diff_card_unfolds_smoothly_preserving_frame_and_hits() {
        let diff_item = crate::commands::chat::render::TurnProcessItem {
            tool_name: "patch".to_string(),
            call_formatted: "patch(src/app.rs)".to_string(),
            result_formatted: "✔ applied".to_string(),
            diff_lines: vec![
                "@@ -1,4 +1,5 @@".to_string(),
                " fn main() {".to_string(),
                "-    old_line();".to_string(),
                "+    new_line_1();".to_string(),
                "+    new_line_2();".to_string(),
                " }".to_string(),
            ],
            output: String::new(),
            output_dropped: 0,
            arguments: Some(serde_json::json!({ "path": "src/app.rs" })),
            duration_secs: Some(0.3),
            is_error: false,
            diff_counts: None,
        };
        let in_flight = vec![diff_item];
        let snap = idle_snap();
        let mut content_cache = crate::commands::chat::tui::state::LiveContentCache::default();
        let mut reasoning_cache = crate::commands::chat::tui::state::LiveReasoningCache::default();
        let mut active_cache = Vec::new();
        let empty = std::collections::HashSet::new();

        let mut render_at = |tick: usize| {
            let mut out = Vec::new();
            let mut hits = Vec::new();
            render_active_turn_process(
                &mut out,
                &mut hits,
                &mut content_cache,
                &mut reasoning_cache,
                &mut active_cache,
                &snap,
                &in_flight,
                false,
                false,
                None,
                &empty,
                &empty,
                LiveThinkingView::Tail,
                tick,
                1.0,
                80,
                76,
                false,
                false,
            );
            (out, hits)
        };

        // Frame 0 (arrival at tick 10): header + badge + closed bottom frame + green rail glow.
        let (f0, h0) = render_at(10);
        let text0 = f0.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(text0.contains("Edit src/app.rs (0.3s)"), "{text0}");
        assert!(text0.contains("+2 -1"), "header diff badge: {text0}");
        assert!(is_card_blank_row(&f0[0]), "frame 0 top padding intact");
        assert!(
            is_card_blank_row(&f0[f0.len() - 2]),
            "frame 0 bottom padding intact"
        );
        assert_eq!(
            f0[1].spans[0].style.fg,
            Some(green_ok()),
            "arrival frame lights left rail green"
        );
        assert!(
            h0.iter().all(|(row, _)| *row < f0.len()),
            "all hit targets stay in bounds during unfold"
        );

        // Mid-unfold (tick 11, age 1): strictly taller than frame 0, still bounded, frame closed.
        let (f1, h1) = render_at(11);
        assert!(f1.len() > f0.len(), "card unfolds monotonically");
        assert!(
            is_card_blank_row(&f1[f1.len() - 2]),
            "mid-unfold bottom padding stays intact"
        );
        assert!(h1.iter().all(|(row, _)| *row < f1.len()));

        // Settled (tick 16, age 6): full diff visible with tinted add/del strips and subtle rail.
        let (f_settled, h_settled) = render_at(16);
        assert!(f_settled.len() >= f1.len());
        let text_settled = f_settled
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text_settled.contains("+    new_line_2();"),
            "{text_settled}"
        );
        assert!(text_settled.contains("-    old_line();"), "{text_settled}");
        let add_row = f_settled
            .iter()
            .find(|l| line_text(l).contains("+    new_line_1();"))
            .expect("add diff row");
        assert!(
            add_row
                .spans
                .iter()
                .any(|s| s.style.bg == Some(diff_add_bg())),
            "addition row uses diff_add_bg tint"
        );
        let del_row = f_settled
            .iter()
            .find(|l| line_text(l).contains("-    old_line();"))
            .expect("del diff row");
        assert!(
            del_row
                .spans
                .iter()
                .any(|s| s.style.bg == Some(diff_del_bg())),
            "deletion row uses diff_del_bg tint"
        );
        assert_eq!(
            f_settled[1].spans[0].style.fg,
            Some(border_subtle()),
            "settled card rail returns to border_subtle"
        );
        assert!(h_settled.iter().all(|(row, _)| *row < f_settled.len()));
    }
}
