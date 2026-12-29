//! cards::diff — Diff card rows with add/delete tinting.

use super::*;
use super::{diff::*, process::*, shared::*, status::*, thinking::*, todo::*, tool::*};

/// Push one diff row inside a completed tool card: `+` / `-` lines render as
/// clean inset tinted strips (`diff_add_bg` / `diff_del_bg`) with a bold
/// sign gutter and crisp `text_primary` code text; `@@` hunks use `cyan_link`;
/// file headers and context lines stay muted on `bg_surface`.
pub(super) fn push_diff_card_row(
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
