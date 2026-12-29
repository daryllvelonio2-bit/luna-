//! cards::shared — Shared card primitives: rail motion, unfold curve, row emitters, and text budgets used by every card kind.

use super::*;
#[allow(unused_imports)]
use super::{diff::*, process::*, shared::*, status::*, thinking::*, todo::*, tool::*};

pub(super) const COMMAND_HEADER_COLLAPSED_LINES: usize = 3;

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
pub(super) fn running_rail_color(row: usize, total_rows: usize, spinner_tick: usize) -> Color {
    if spinner_tick == 0 || crate::commands::chat::tui::reduced_motion() {
        return scanner_color(row.min(3));
    }
    let max_pos = total_rows.saturating_sub(1).max(3);
    let head = ping_pong(spinner_tick / 2, max_pos);
    let dist = head.abs_diff(row).min(3);
    scanner_color(dist)
}

/// Smooth ease-out unfold curve for newly completed tool cards (80ms/tick):
/// frame 0 anchors the completed header + arrival rail glow, then smoothly
/// unfolds body/diff rows into the settled card without ever clipping the
/// card's bottom frame.
pub(super) fn unfold_visible_body(age: usize, body_rows: usize) -> usize {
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
pub(super) fn is_card_blank_row(line: &Line<'_>) -> bool {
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
pub(super) fn completed_card_unfold_bounds(lines: &[Line<'_>]) -> (usize, usize) {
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
pub(super) fn recolor_card_rail(line: &Line<'static>, rail_color: Color) -> Line<'static> {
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

/// Source bytes worth rendering when only `limit` lines will be shown: enough that the
/// bounded slice still renders at least `limit` lines, but bounded so a long stream does
/// not re-parse an ever-growing buffer on every token.
pub(super) fn bounded_render_budget(limit: usize) -> usize {
    limit.saturating_mul(2048).max(16_384)
}

/// The last `budget` bytes of `s`, starting at a line boundary when one is in reach.
pub(super) fn tail_text(s: &str, budget: usize) -> &str {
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
pub(super) fn head_text(s: &str, budget: usize) -> &str {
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

/// A steer's own hit table for one rendered card, mirroring the thinking
/// blocks: every rendered row toggles the same step, so the collapsed card
/// expands on click and the expanded card collapses back. `base` is the row
/// index of the card's first line in `out` before rendering.
pub(super) fn push_hit_rows(
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    base: usize,
    rows: usize,
    target: &TranscriptClickTarget,
) {
    for i in 0..rows {
        hit_targets.push((base + i, target.clone()));
    }
}

/// Short elapsed label for a finished call: sub-50ms runs would round to a misleading
/// `0.0s` at one decimal, so they read in milliseconds instead.
pub(super) fn tool_duration_label(secs: f32) -> String {
    if secs < 0.05 {
        format!("{}ms", (secs * 1000.0).round() as u64)
    } else {
        format!("{secs:.1}s")
    }
}
