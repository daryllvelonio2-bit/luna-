//! cards::process — Turn process assembly: settled/active transcript building, chrome lines, user and compaction cards, slash popup.

use super::super::*;
use super::{shared::*, thinking::*, todo::*, tool::*};
use crate::commands::chat::ui::MAX_SAVER_CARD_ROWS;
use unicode_width::UnicodeWidthStr;

/// Emit a cached active-turn item, applying smooth card unfolding and a brief
/// top-to-bottom left-rail settlement glow when the item just arrived.
pub(super) fn emit_cached_active_item(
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

/// The background-saver card: a header naming what landed, then one row per
/// saved memory/note (name, status, and the detail the saver reported) —
/// the actual memories and notes, not a bare count. It holds above the
/// composer until the user sends another message (the launches in
/// `turn.rs`/`remote.rs` clear it), and it is bounded to
/// [`MAX_SAVER_CARD_ROWS`] rows including the header; the newest items win
/// and any overflow is named on the header.
pub(crate) fn build_saver_card_lines(
    snap: &TuiLiveSnapshot,
    width: usize,
) -> Vec<Line<'static>> {
    if snap.memory_notices.is_empty() {
        return Vec::new();
    }
    let memories = snap
        .memory_notices
        .iter()
        .filter(|(storage, ..)| storage == "memory")
        .count();
    let notes = snap.memory_notices.len() - memories;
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
    let overflow = snap
        .memory_notices
        .len()
        .saturating_sub(MAX_SAVER_CARD_ROWS - 1);
    let mut header = format!("background saver — saved {}", parts.join(" · "));
    if overflow > 0 {
        header.push_str(&format!(" (+{overflow} older)"));
    }
    let mut lines: Vec<Line<'static>> = vec![Line::from(vec![
        Span::styled(
            "🧠 saved by background saver ",
            Style::default()
                .fg(cyan_link())
                .add_modifier(Modifier::BOLD)
                .bg(bg_canvas()),
        ),
        Span::styled(
            truncate_str(&header, width.saturating_sub(26)),
            Style::default().fg(text_muted()).bg(bg_canvas()),
        ),
    ])];
    for (storage, name, detail, status) in &snap.memory_notices[overflow..] {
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
        let max_name_len = 36.min(width.saturating_sub(20));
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
    lines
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
    // shows in its own saver card (`build_saver_card_lines`), not in this
    // capped transient strip — so a queue/error row can never push the saved
    // memories/notes out of view. The subtle footer badge remains while a
    // pass is actively running.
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
    // Shown only while stopping (canceling) or in the idle gaps of a turn: no
    // reasoning, no streaming content, and no running tool call (those render
    // in the transcript).
    let stopping = is_turn_stopping(st, snap);
    if st.is_turn_active() && stopping {
        let spinner = crate::commands::chat::tui::appearance::spinner_frame(st.spinner_tick);
        lines.push(Line::from(vec![
            Span::styled("  │ ", Style::default().fg(yellow_warn()).bg(bg_canvas())),
            Span::styled(
                format!("{spinner} Stopping…"),
                Style::default().fg(yellow_warn()).bg(bg_canvas()),
            ),
        ]));
    } else if st.is_turn_active()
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

/// Whether the displayed turn has a local cancel in flight waiting on daemon settle.
pub(crate) fn is_turn_stopping(st: &TuiState, snap: &TuiLiveSnapshot) -> bool {
    snap.turn_stopping
        || st
            .settle_replay
            .as_ref()
            .is_some_and(|pending| pending.settle_after_cancel)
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
    // Automatic compaction checkpoints are internal context bookkeeping, not
    // conversation turns. Keep them out of the transcript entirely so they do
    // not appear as standalone "Context compacted" rows between real turns.
    if turn.tool_items.len() == 1 && turn.tool_items.first().is_some_and(|it| it.is_compaction()) {
        return;
    }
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
    } else {
        meta.map(|m| m.mode.as_str()).unwrap_or(fallback_mode)
    };
    // The footer keeps the mode's coral instead of the warning yellow: the divider above is
    // muted, and a yellow "Compacted" would reintroduce the alarm the redesign removed.
    let mode_color = if is_compaction {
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

pub(super) fn any_turn_has_active_bg_job(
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
        let turn_stopping = is_turn_stopping(st, snap);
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
            turn_stopping,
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
    if !has_reasoning && !has_tools {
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
            // Internal compaction checkpoints are never rendered in the TUI.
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

/// Everything a completed in-flight item's rendering depends on. Completed items are
/// immutable once their verdict lands, so this fingerprint is stable across the frames
/// of a long turn while the running tail keeps changing below them.
#[allow(clippy::too_many_arguments)]
pub(super) fn active_item_fingerprint(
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
pub(super) fn fnv_json_value(h: &mut u64, v: &serde_json::Value) {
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
        snap.turn_stopping,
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
    turn_stopping: bool,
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
                // A `todo_list` step is never a running card: its output is
                // already on disk when the step appears, so show the list
                // itself (edited rows checked/highlighted), not the generic
                // spinner + single-line header a still-running tool gets.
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
            } else if snap.running_tools.is_empty()
                && snap.activity_call.is_none()
                && !turn_stopping
            {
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
pub(super) fn push_compaction_divider(out: &mut Vec<Line<'static>>, width: usize) {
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
pub(super) fn user_message_card_tag(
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
