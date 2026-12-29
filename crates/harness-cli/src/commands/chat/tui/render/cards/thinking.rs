//! cards::thinking — Thinking blocks: settled reasoning cards and the live `luna_thinking_line` status.

use super::*;
use super::{diff::*, process::*, shared::*, status::*, thinking::*, todo::*, tool::*};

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
