//! The background-work drawer (Subagents / Shell / Terminals) plus the subagent inspector.

use super::super::state::DrawerTab;
use super::*;

const DRAWER_HEIGHT: u16 = 9;

/// The drawer rect: full width, pinned to the bottom of the screen with a one-row margin.
pub(crate) fn drawer_rect(screen: Rect) -> Rect {
    let h = DRAWER_HEIGHT.min(screen.height.saturating_sub(2).max(3));
    Rect {
        x: screen.x + 1,
        y: screen.y + screen.height.saturating_sub(h + 1).max(screen.y),
        width: screen.width.saturating_sub(2),
        height: h,
    }
}

/// Whether a job status counts as still active for the drawer's "show inactive" filter.
pub(crate) fn job_is_active_pub(status: &str) -> bool {
    job_is_active(status)
}
fn job_is_active(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "running" | "pending" | "queued" | "in_progress"
    )
}

/// Human status word for a drawer row, right-aligned like the screenshot's "Running".
fn drawer_status_word(status: &str) -> String {
    if status.eq_ignore_ascii_case("running") {
        "Running".to_string()
    } else if status.eq_ignore_ascii_case("completed") {
        "Completed".to_string()
    } else if let Some(rest) = status.strip_prefix("failed") {
        let rest = rest.trim_start_matches([':', ' ']);
        if rest.is_empty() {
            "Failed".to_string()
        } else {
            format!("Failed: {rest}")
        }
    } else if status.is_empty() {
        "—".to_string()
    } else {
        status.to_string()
    }
}

/// The filtered view of one tab's rows: (label, status word, original index) for each
/// visible row. `selected` movement code indexes into this filtered list.
fn drawer_visible_subs(
    items: &[SubagentUiEntry],
    active_only: bool,
) -> Vec<(String, String, usize)> {
    items
        .iter()
        .enumerate()
        .filter(|(_, i)| !active_only || i.status == "running")
        .map(|(idx, i)| {
            (
                format!("{}: {}", capitalize_first(&i.agent), i.title),
                drawer_status_word(&i.status),
                idx,
            )
        })
        .collect()
}

fn drawer_visible_jobs(
    jobs: &[harness_core::tasks::JobSummary],
    tab: DrawerTab,
    active_only: bool,
) -> Vec<(String, String, usize)> {
    jobs.iter()
        .enumerate()
        .filter(|(_, j)| {
            let in_tab = match tab {
                DrawerTab::Shell => !j.is_daemon,
                DrawerTab::Terminals => j.is_daemon,
                DrawerTab::Subagents => false,
            };
            in_tab && (!active_only || job_is_active(&j.status))
        })
        .map(|(idx, j)| {
            let label = j.command.lines().next().unwrap_or("").trim().to_string();
            (label, drawer_status_word(&j.status), idx)
        })
        .collect()
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The tab bar: active tab bright/bold, the others muted, `esc` muted far right.
fn tab_bar_line(width: usize, active: DrawerTab) -> Line<'static> {
    let bg = bg_elevated();
    let mut spans: Vec<Span<'static>> = vec![Span::styled(" ", Style::default().bg(bg))];
    for (idx, tab) in [DrawerTab::Subagents, DrawerTab::Shell, DrawerTab::Terminals]
        .iter()
        .enumerate()
    {
        if idx > 0 {
            spans.push(Span::styled("  ", Style::default().bg(bg)));
        }
        let style = if *tab == active {
            Style::default()
                .fg(text_primary())
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(text_muted()).bg(bg)
        };
        spans.push(Span::styled(tab.label().to_string(), style));
    }
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    let pad = width.saturating_sub(used + 4);
    spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    spans.push(Span::styled(
        "esc",
        Style::default().fg(text_muted()).bg(bg),
    ));
    spans.push(Span::styled(" ", Style::default().bg(bg)));
    Line::from(spans)
}

/// The bottom hint row: muted labels, primary-tone keys, like the reference footer.
fn drawer_footer_line() -> Line<'static> {
    let bg = bg_elevated();
    let spans = vec![
        Span::styled(" interrupt ", Style::default().fg(text_muted()).bg(bg)),
        Span::styled("ctrl+d", Style::default().fg(text_primary()).bg(bg)),
        Span::styled("  show inactive ", Style::default().fg(text_muted()).bg(bg)),
        Span::styled("ctrl+a", Style::default().fg(text_primary()).bg(bg)),
        Span::styled("  tabs ", Style::default().fg(text_muted()).bg(bg)),
        Span::styled("←/→", Style::default().fg(text_primary()).bg(bg)),
        Span::styled("  steer ", Style::default().fg(text_muted()).bg(bg)),
        Span::styled("s", Style::default().fg(text_primary()).bg(bg)),
        Span::styled("  queue ", Style::default().fg(text_muted()).bg(bg)),
        Span::styled("q", Style::default().fg(text_primary()).bg(bg)),
        Span::styled("  pause ", Style::default().fg(text_muted()).bg(bg)),
        Span::styled("p", Style::default().fg(text_primary()).bg(bg)),
    ];
    Line::from(spans)
}

/// The drawer itself: tab bar, rows (or an empty-state line), blank fill, footer hint.
pub(crate) fn render_drawer(
    frame: &mut Frame,
    rect: Rect,
    items: &[SubagentUiEntry],
    jobs: &[harness_core::tasks::JobSummary],
    tab: DrawerTab,
    selected: usize,
    active_only: bool,
) {
    let inner = draw_modal_frame(frame, rect, "", "");
    if inner.height < 3 || inner.width < 10 {
        return;
    }
    let visible = match tab {
        DrawerTab::Subagents => drawer_visible_subs(items, active_only),
        DrawerTab::Shell | DrawerTab::Terminals => drawer_visible_jobs(jobs, tab, active_only),
    };
    let sel = selected.min(visible.len().saturating_sub(1));
    let list_h = (inner.height as usize).saturating_sub(3).max(1);

    let mut rows: Vec<Line<'static>> = Vec::new();
    rows.push(tab_bar_line(inner.width as usize, tab));
    rows.push(Line::default());

    if visible.is_empty() {
        let msg = match (tab, active_only) {
            (DrawerTab::Subagents, true) => "No active subagents. ctrl+a shows inactive.",
            (DrawerTab::Subagents, false) => "No subagent tasks recorded.",
            (DrawerTab::Shell, true) => "No active shell jobs. ctrl+a shows inactive.",
            (DrawerTab::Shell, false) => "No shell jobs recorded.",
            (DrawerTab::Terminals, true) => "No active terminals. ctrl+a shows inactive.",
            (DrawerTab::Terminals, false) => "No terminals recorded.",
        };
        rows.push(Line::from(Span::styled(
            format!(" {msg}"),
            Style::default().fg(text_muted()).bg(bg_elevated()),
        )));
    } else {
        let scroll = sel.saturating_sub(list_h.saturating_sub(1).max(1));
        for (vi, (label, status, _)) in visible.iter().enumerate().skip(scroll).take(list_h) {
            rows.push(drawer_row(label, status, vi == sel, inner.width as usize));
        }
    }

    while rows.len() + 1 < inner.height as usize {
        rows.push(Line::default());
    }
    rows.push(drawer_footer_line());

    frame.render_widget(Paragraph::new(rows), inner);
}

/// One drawer row: a plain left label and a right-aligned status, on the selection
/// wash when selected. Mirrors the reference exactly — no spinner, no elapsed time.
fn drawer_row(label: &str, status: &str, selected: bool, width: usize) -> Line<'static> {
    let bg = if selected {
        bg_selected()
    } else {
        bg_elevated()
    };
    let status_color = if status.eq_ignore_ascii_case("running") {
        text_primary()
    } else {
        text_muted()
    };
    let avail = width.saturating_sub(status.width() + 4);
    let label_t = truncate_str(label, avail);
    let pad = width.saturating_sub(label_t.width() + status.width() + 2);
    Line::from(vec![
        Span::styled(
            format!(" {label_t}"),
            Style::default().fg(text_primary()).bg(bg),
        ),
        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
        Span::styled(
            status.to_string(),
            Style::default()
                .fg(status_color)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", Style::default().bg(bg)),
    ])
}

#[allow(dead_code)]
pub(crate) fn render_subagents_modal(
    frame: &mut Frame,
    rect: Rect,
    items: &[SubagentUiEntry],
    selected: usize,
    active_only: bool,
    spinner_tick: usize,
) {
    let hint = "enter inspect · tab filter · x stop · esc back";
    let inner = draw_modal_frame(frame, rect, "Subagents", hint);
    if inner.height < 3 || inner.width < 10 {
        return;
    }

    let running_count = items.iter().filter(|i| i.status == "running").count();
    let completed_count = items.iter().filter(|i| i.status == "completed").count();

    let mut rows: Vec<Line<'static>> = Vec::new();

    // Top filter & status row
    let inner_w = inner.width as usize;
    let raw_filter = if active_only {
        " [Active] (Tab / Ctrl+A to show all) "
    } else {
        " [All] (Tab / Ctrl+A to show active) "
    };
    let count_label = format!("{running_count} running · {completed_count} completed");
    let count_disp = if inner_w < 38 {
        format!("{running_count}r/{completed_count}d")
    } else {
        count_label
    };
    let filter_label = truncate_str(raw_filter, inner_w.saturating_sub(count_disp.width() + 3));
    let pad = inner_w.saturating_sub(filter_label.width() + count_disp.width() + 2);
    rows.push(Line::from(vec![
        Span::styled(" ", Style::default().bg(bg_elevated())),
        Span::styled(
            filter_label,
            Style::default()
                .fg(if active_only {
                    cyan_link()
                } else {
                    text_primary()
                })
                .bg(bg_surface())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ".repeat(pad), Style::default().bg(bg_elevated())),
        Span::styled(
            count_disp,
            Style::default().fg(text_muted()).bg(bg_elevated()),
        ),
        Span::styled(" ", Style::default().bg(bg_elevated())),
    ]));
    rows.push(Line::default());

    let filtered: Vec<&SubagentUiEntry> = items
        .iter()
        .filter(|i| !active_only || i.status == "running")
        .collect();

    let list_h = (inner.height as usize).saturating_sub(2);
    if filtered.is_empty() {
        let msg = if active_only {
            "   No active subagents running. Press Tab to view all subagents."
        } else {
            "   No subagent tasks recorded."
        };
        rows.push(Line::from(Span::styled(
            msg,
            Style::default().fg(text_muted()).bg(bg_elevated()),
        )));
    } else {
        let sel = selected.min(filtered.len().saturating_sub(1));
        let scroll = sel.saturating_sub(list_h.saturating_sub(1));
        for (idx, item) in filtered.iter().enumerate().skip(scroll).take(list_h) {
            let is_sel = idx == sel;
            let bg = if is_sel { bg_selected() } else { bg_elevated() };
            let prefix = if is_sel { " ▸ " } else { "   " };

            let (status_icon, status_color) = if item.status == "running" {
                let spinner = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
                (spinner, cyan_link())
            } else if item.status == "completed" {
                ("●", green_ok())
            } else if item.status.starts_with("failed") {
                ("◍", red_err())
            } else {
                ("○", text_muted())
            };

            let elapsed_str = format!("{}s", item.elapsed_secs);
            let agent_badge = format!("[{}] ", item.agent);
            let avail_w = (inner.width as usize)
                .saturating_sub(prefix.len() + 2 + agent_badge.len() + elapsed_str.len() + 3);
            let title_trunc = truncate_str(&item.title, avail_w);

            let row_pad = (inner.width as usize).saturating_sub(
                prefix.len() + 2 + agent_badge.len() + title_trunc.width() + elapsed_str.len() + 2,
            );

            rows.push(Line::from(vec![
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(if is_sel { accent_coral() } else { text_muted() })
                        .bg(bg),
                ),
                Span::styled(
                    format!("{status_icon} "),
                    Style::default().fg(status_color).bg(bg),
                ),
                Span::styled(
                    agent_badge,
                    Style::default()
                        .fg(if is_sel { accent_coral() } else { cyan_link() })
                        .add_modifier(Modifier::BOLD)
                        .bg(bg),
                ),
                Span::styled(title_trunc, Style::default().fg(text_primary()).bg(bg)),
                Span::styled(" ".repeat(row_pad), Style::default().bg(bg)),
                Span::styled(elapsed_str, Style::default().fg(text_muted()).bg(bg)),
                Span::styled(" ", Style::default().bg(bg)),
            ]));
        }
    }

    frame.render_widget(Paragraph::new(rows), inner);
}

pub(crate) fn render_subagent_inspector(
    frame: &mut Frame,
    rect: Rect,
    items: &[SubagentUiEntry],
    current_idx: usize,
    scroll: usize,
    spinner_tick: usize,
) {
    let Some(item) = items.get(current_idx) else {
        return;
    };

    let title = format!("Subagent: {}", item.agent);
    let hint = if items.len() > 1 {
        "tab next · esc back · ↑/↓ scroll · x stop"
    } else {
        "esc back · ↑/↓ scroll · x stop"
    };
    let inner = draw_modal_frame(frame, rect, &title, hint);
    if inner.height < 4 || inner.width < 10 {
        return;
    }

    let (status_icon, _) = if item.status == "running" {
        let spinner = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];
        (spinner, cyan_link())
    } else if item.status == "completed" {
        ("●", green_ok())
    } else if item.status.starts_with("failed") {
        ("◍", red_err())
    } else {
        ("○", text_muted())
    };

    let cycle_badge = if items.len() > 1 {
        format!("Tab: {} of {} ›", current_idx + 1, items.len())
    } else {
        String::new()
    };

    let mut header_rows = Vec::new();
    let title_line = format!("{status_icon} {} — {}", item.agent, item.title);
    let avail_title = (inner.width as usize).saturating_sub(cycle_badge.len() + 3);
    let title_trunc = truncate_str(&title_line, avail_title);
    let hpad = (inner.width as usize).saturating_sub(title_trunc.width() + cycle_badge.len() + 2);

    header_rows.push(Line::from(vec![
        Span::styled(" ", Style::default().bg(bg_elevated())),
        Span::styled(
            title_trunc,
            Style::default()
                .fg(text_primary())
                .add_modifier(Modifier::BOLD)
                .bg(bg_elevated()),
        ),
        Span::styled(" ".repeat(hpad), Style::default().bg(bg_elevated())),
        Span::styled(
            cycle_badge,
            Style::default()
                .fg(accent_coral())
                .add_modifier(Modifier::BOLD)
                .bg(bg_elevated()),
        ),
        Span::styled(" ", Style::default().bg(bg_elevated())),
    ]));

    let meta_line = format!(
        " ID: {} · Status: {} · Duration: {}s · Activity: {}",
        item.id, item.status, item.elapsed_secs, item.activity
    );
    header_rows.push(Line::from(Span::styled(
        truncate_str(&meta_line, inner.width as usize),
        Style::default().fg(text_muted()).bg(bg_elevated()),
    )));
    header_rows.push(Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(border_subtle()).bg(bg_elevated()),
    )));

    let header_h = header_rows.len() as u16;
    frame.render_widget(
        Paragraph::new(header_rows),
        Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: header_h,
        },
    );

    let body_rect = Rect {
        x: inner.x,
        y: inner.y + header_h,
        width: inner.width,
        height: inner.height.saturating_sub(header_h),
    };
    if body_rect.height == 0 {
        return;
    }

    let content_lines = build_subagent_inspector_lines(item, body_rect.width as usize);
    let visible_h = body_rect.height as usize;
    let max_scroll = content_lines.len().saturating_sub(visible_h);
    let clamped_scroll = scroll.min(max_scroll);

    let rows: Vec<Line<'static>> = content_lines
        .into_iter()
        .skip(clamped_scroll)
        .take(visible_h)
        .collect();

    frame.render_widget(Paragraph::new(rows), body_rect);
}

pub(crate) fn push_subagent_log_lines(
    lines: &mut Vec<Line<'static>>,
    log_tail: &[String],
    card_inner_w: usize,
) {
    for raw in log_tail {
        let clean = clean_terminal_text(raw);
        let trimmed = clean.trim_start();
        let color = if trimmed.starts_with("▶ Tool Call:") {
            cyan_link()
        } else if trimmed.starts_with("✔ Tool Result") && trimmed.contains("FAILED") {
            red_err()
        } else if trimmed.starts_with("✔ Tool Result") {
            green_ok()
        } else if trimmed.starts_with("===") || trimmed.starts_with("───") {
            text_muted()
        } else {
            text_primary()
        };
        let mut style = Style::default().fg(color);
        if trimmed.starts_with("▶ Tool Call:") || trimmed.starts_with("✔ Tool Result") {
            style = style.add_modifier(Modifier::BOLD);
        }
        if clean.trim().is_empty() {
            lines.push(Line::default());
        } else {
            for wrapped in wrap_plain_text(&clean, card_inner_w) {
                lines.push(Line::from(Span::styled(format!("  {wrapped}"), style)));
            }
        }
    }
}

pub(crate) fn build_subagent_inspector_lines(
    item: &SubagentUiEntry,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let card_inner_w = width.saturating_sub(4).max(10);

    if item.turns.is_empty() {
        if !item.title.trim().is_empty() {
            lines.push(Line::from(vec![
                Span::styled("▎ ", Style::default().fg(accent_coral()).bg(bg_surface())),
                Span::styled(
                    "Task Goal: ",
                    Style::default()
                        .fg(accent_coral())
                        .add_modifier(Modifier::BOLD)
                        .bg(bg_surface()),
                ),
            ]));
            for qline in wrap_plain_text(&item.title, card_inner_w) {
                let pad = card_inner_w.saturating_sub(qline.width());
                lines.push(Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(accent_coral()).bg(bg_surface())),
                    Span::styled(qline, Style::default().fg(text_primary()).bg(bg_surface())),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg_surface())),
                ]));
            }
            lines.push(Line::default());
        }

        if !item.log_tail.is_empty() {
            push_subagent_log_lines(&mut lines, &item.log_tail, card_inner_w);
            lines.push(Line::default());
        } else if item.status == "running" {
            lines.push(Line::from(Span::styled(
                "  Tools and responses will appear here live.",
                Style::default().fg(text_muted()),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                format!("  No transcript recorded. (Status: {})", item.status),
                Style::default().fg(text_muted()),
            )));
        }

        return lines;
    }

    for (turn_idx, turn) in item.turns.iter().enumerate() {
        if !turn.user_query.trim().is_empty() {
            let label = if turn_idx == 0 {
                "Task Goal"
            } else {
                "Follow-up"
            };
            lines.push(Line::from(vec![
                Span::styled("▎ ", Style::default().fg(accent_coral()).bg(bg_surface())),
                Span::styled(
                    format!("{label}: "),
                    Style::default()
                        .fg(accent_coral())
                        .add_modifier(Modifier::BOLD)
                        .bg(bg_surface()),
                ),
            ]));
            for qline in wrap_plain_text(&turn.user_query, card_inner_w) {
                let pad = card_inner_w.saturating_sub(qline.width());
                lines.push(Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(accent_coral()).bg(bg_surface())),
                    Span::styled(qline, Style::default().fg(text_primary()).bg(bg_surface())),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg_surface())),
                ]));
            }
            lines.push(Line::default());
        }

        let mut header_spans = vec![
            Span::styled("● ", Style::default().fg(cyan_link())),
            Span::styled(
                format!("Subagent [{}]", item.agent),
                Style::default()
                    .fg(cyan_link())
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        // Replay forbids inventing a duration: a zero here means "not measured", not 0.0s.
        if !turn.duration.is_zero() {
            header_spans.push(Span::styled(
                format!(" · {:.1}s", turn.duration.as_secs_f64()),
                Style::default().fg(text_muted()),
            ));
        }
        lines.push(Line::from(header_spans));

        if let Some(ref reasoning) = turn.reasoning {
            lines.push(Line::from(Span::styled(
                "  ◈ Thinking",
                Style::default()
                    .fg(text_muted())
                    .add_modifier(Modifier::ITALIC),
            )));
            for rline in wrap_plain_text(reasoning, card_inner_w) {
                lines.push(Line::from(Span::styled(
                    format!("    {rline}"),
                    Style::default().fg(text_muted()),
                )));
            }
            lines.push(Line::default());
        }

        if !turn.tool_items.is_empty() {
            for t_item in &turn.tool_items {
                let glyph = if t_item.is_error { "✖ " } else { "✓ " };
                let glyph_color = if t_item.is_error {
                    red_err()
                } else {
                    green_ok()
                };
                let desc = if !t_item.call_formatted.is_empty() {
                    &t_item.call_formatted
                } else {
                    &t_item.tool_name
                };
                lines.push(Line::from(vec![
                    Span::styled("  ", Style::default()),
                    Span::styled(
                        glyph,
                        Style::default()
                            .fg(glyph_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        truncate_str(desc, card_inner_w.saturating_sub(4)),
                        Style::default().fg(text_primary()),
                    ),
                ]));
                for diff in t_item.diff_lines.iter().take(6) {
                    let clean = clean_terminal_text(diff);
                    let c = if clean.trim_start().starts_with('+') {
                        green_ok()
                    } else if clean.trim_start().starts_with('-') {
                        red_err()
                    } else {
                        text_muted()
                    };
                    lines.push(Line::from(Span::styled(
                        format!("      {}", truncate_str(&clean, card_inner_w)),
                        Style::default().fg(c),
                    )));
                }
            }
            lines.push(Line::default());
        } else if !turn.tools.is_empty() {
            for tool in &turn.tools {
                let glyph = if tool.is_error { "✖ " } else { "✓ " };
                let glyph_color = if tool.is_error { red_err() } else { green_ok() };
                lines.push(Line::from(vec![
                    Span::styled("  ", Style::default()),
                    Span::styled(
                        glyph,
                        Style::default()
                            .fg(glyph_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        truncate_str(&tool.name, 24),
                        Style::default()
                            .fg(text_primary())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            " {}",
                            truncate_str(&tool.output, card_inner_w.saturating_sub(28))
                        ),
                        Style::default().fg(text_muted()),
                    ),
                ]));
            }
            lines.push(Line::default());
        }

        if !turn.reply.is_empty() {
            let rendered = render_markdown(&turn.reply, card_inner_w);
            for rline in rendered {
                lines.push(rline);
            }
            lines.push(Line::default());
        }
    }

    lines
}

const SUBAGENT_HEADER_MAX_CHARS: usize = 76;

pub(crate) fn summarize_subagent_title(raw: &str, max_chars: usize) -> String {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let normalized = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = clean_terminal_text(&normalized);
    truncate_str(cleaned.trim(), max_chars)
}

fn push_unique_id(out: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
        out.push(trimmed.to_string());
    }
}

fn is_subagent_id_token(token: &str) -> bool {
    token.starts_with("sub_") || token.starts_with("ses_") || token.starts_with("worker_")
}

pub(crate) fn extract_subagent_ids(
    arguments: Option<&serde_json::Value>,
    output: &str,
) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(args) = arguments {
        for key in ["task_id", "sessionID", "session_id", "id"] {
            if let Some(id) = args.get(key).and_then(|v| v.as_str()) {
                push_unique_id(&mut ids, id);
            }
        }
    }
    for marker in ["sessionID: ", "session_id: "] {
        let mut rest = output;
        while let Some(pos) = rest.find(marker) {
            let after = &rest[pos + marker.len()..];
            let token: String = after
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, ')' | ',' | '.' | ']'))
                .collect();
            push_unique_id(&mut ids, &token);
            rest = &after[token.len()..];
        }
    }
    for line in output.lines() {
        let trimmed = line.trim();
        for prefix in ["- **[", "Subagent [", "#### ["] {
            if let Some(after) = trimmed.strip_prefix(prefix) {
                if let Some(end) = after.find(']') {
                    let candidate = after[..end].trim();
                    if is_subagent_id_token(candidate) {
                        push_unique_id(&mut ids, candidate);
                    }
                }
            }
        }
    }
    ids
}

pub(crate) fn subagent_click_target(
    tool_name: &str,
    arguments: Option<&serde_json::Value>,
    output: &str,
) -> Option<TranscriptClickTarget> {
    if tool_name == "delegate_task" || tool_name == "subagent" {
        let mut ids = extract_subagent_ids(arguments, output);
        if ids.len() == 1 {
            Some(TranscriptClickTarget::OpenSubagent(ids.swap_remove(0)))
        } else {
            Some(TranscriptClickTarget::OpenSubagents)
        }
    } else {
        None
    }
}

pub(crate) fn format_subagent_card_header(
    tool_name: &str,
    arguments: Option<&serde_json::Value>,
) -> Option<(&'static str, String)> {
    let arg_str = |key: &str| -> Option<&str> {
        arguments
            .and_then(|a| a.get(key))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    match tool_name {
        "subagent" => {
            let agent = arg_str("agent")
                .or_else(|| arg_str("subagent_type"))
                .or_else(|| arg_str("worker"));
            let desc = arg_str("description")
                .or_else(|| arg_str("title"))
                .or_else(|| arg_str("goal"))
                .map(|raw| summarize_subagent_title(raw, SUBAGENT_HEADER_MAX_CHARS))
                .filter(|s| !s.is_empty());
            let label = match (agent, desc) {
                (Some(a), Some(d)) => format!("Subagent [{a}]: {d}"),
                (None, Some(d)) => format!("Subagent: {d}"),
                (Some(a), None) => format!("Subagent [{a}]"),
                (None, None) => "Subagent".to_string(),
            };
            Some(("◈ ", label))
        }
        "delegate_task" => {
            let tasks = arguments
                .and_then(|a| a.get("tasks"))
                .and_then(|v| v.as_array());
            let action = arg_str("action");
            if matches!(action, Some("list" | "poll" | "wait")) && tasks.is_none() {
                return None;
            }
            let first_task = tasks.and_then(|t| t.first());
            let agent = arg_str("worker")
                .or_else(|| arg_str("agent"))
                .or_else(|| arg_str("subagent_type"))
                .or_else(|| {
                    first_task.and_then(|t| {
                        t.get("agent")
                            .or_else(|| t.get("worker"))
                            .or_else(|| t.get("role"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                })
                .unwrap_or("general");
            let raw_desc = first_task
                .and_then(|t| {
                    t.get("title")
                        .or_else(|| t.get("description"))
                        .or_else(|| t.get("goal"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| arg_str("description"))
                .or_else(|| arg_str("title"))
                .or_else(|| arg_str("goal"));
            if let Some(raw) = raw_desc {
                let desc = summarize_subagent_title(raw, SUBAGENT_HEADER_MAX_CHARS);
                let count = tasks.map_or(1, Vec::len);
                let extra = if count > 1 {
                    format!(" (+{} more)", count - 1)
                } else {
                    String::new()
                };
                Some(("◈ ", format!("Subagent [{agent}]: {desc}{extra}")))
            } else if action == Some("spawn") {
                Some(("◈ ", format!("Subagent [{agent}]")))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(crate) fn is_background_subagent_spawn_card(
    item: &crate::commands::chat::render::TurnProcessItem,
) -> bool {
    if item.is_error {
        return false;
    }
    if item.tool_name == "subagent" {
        return true;
    }
    if item.tool_name != "delegate_task" {
        return false;
    }
    let trimmed_out = item.output.trim_start();
    if trimmed_out.starts_with("### Subagent Task(s) Dispatched in Background") {
        return true;
    }
    if trimmed_out.starts_with("### Subagent Task Results")
        || trimmed_out.starts_with("### Delegated Subagent Tasks")
        || trimmed_out.starts_with("### Completed Subagent Results")
    {
        return false;
    }
    let background = item
        .arguments
        .as_ref()
        .and_then(|a| a.get("background"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !background {
        return false;
    }
    let action = item
        .arguments
        .as_ref()
        .and_then(|a| a.get("action"))
        .and_then(|v| v.as_str());
    let has_tasks_or_id = item.arguments.as_ref().is_some_and(|a| {
        a.get("tasks").and_then(|v| v.as_array()).is_some()
            || a.get("task_id").and_then(|v| v.as_str()).is_some()
    });
    action == Some("spawn") || (action.is_none() && has_tasks_or_id)
}

fn parse_not_started_count(output: &str) -> usize {
    for marker in ["**Warning:** ", "Warning: "] {
        if let Some(pos) = output.find(marker) {
            let rest = &output[pos + marker.len()..];
            if let Some(n_str) = rest.split_whitespace().next() {
                if let Ok(n) = n_str.parse::<usize>() {
                    if rest.contains("task(s) were not started") {
                        return n;
                    }
                }
            }
        }
    }
    0
}

fn batch_task_title_for_index(
    item: &crate::commands::chat::render::TurnProcessItem,
    idx: usize,
) -> Option<String> {
    let raw = item
        .arguments
        .as_ref()
        .and_then(|a| a.get("tasks"))
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.get(idx))
        .and_then(|t| {
            t.get("title")
                .or_else(|| t.get("description"))
                .or_else(|| t.get("goal"))
                .and_then(|v| v.as_str())
        })?;
    let summary = summarize_subagent_title(raw, 44);
    if summary.is_empty() {
        None
    } else {
        Some(summary)
    }
}

pub(crate) fn push_subagent_background_card_body(
    out: &mut Vec<Line<'static>>,
    hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    click_target: &TranscriptClickTarget,
    item: &crate::commands::chat::render::TurnProcessItem,
    border_color: Color,
    width: usize,
    card_inner_w: usize,
) {
    let ids = extract_subagent_ids(item.arguments.as_ref(), &item.output);
    let not_started = parse_not_started_count(&item.output);

    if ids.is_empty() && not_started > 0 {
        let msg = "  Not started (concurrency limit reached) · click to view subagents";
        super::cards::push_card_row(
            out,
            Some(hit_targets),
            Some(click_target),
            border_color,
            width,
            vec![Span::styled(
                truncate_str(msg, card_inner_w),
                Style::default().fg(yellow_warn()).bg(bg_surface()),
            )],
        );
        return;
    }

    if ids.len() <= 1 {
        let status_line = match ids.first() {
            Some(sid) => format!("  Spawned in background ({sid}) · click to view progress"),
            None => "  Spawned in background · click to view progress".to_string(),
        };
        super::cards::push_card_row(
            out,
            Some(hit_targets),
            Some(click_target),
            border_color,
            width,
            vec![Span::styled(
                truncate_str(&status_line, card_inner_w),
                Style::default().fg(text_muted()).bg(bg_surface()),
            )],
        );
    } else {
        let header = format!(
            "  Spawned {} in background · click to view progress",
            ids.len()
        );
        super::cards::push_card_row(
            out,
            Some(hit_targets),
            Some(click_target),
            border_color,
            width,
            vec![Span::styled(
                truncate_str(&header, card_inner_w),
                Style::default().fg(text_muted()).bg(bg_surface()),
            )],
        );
        for (idx, sid) in ids.iter().enumerate() {
            let row = match batch_task_title_for_index(item, idx) {
                Some(title) => format!("  · {sid} · {title}"),
                None => format!("  · {sid}"),
            };
            super::cards::push_card_row(
                out,
                Some(hit_targets),
                Some(click_target),
                border_color,
                width,
                vec![Span::styled(
                    truncate_str(&row, card_inner_w),
                    Style::default().fg(text_dim()).bg(bg_surface()),
                )],
            );
        }
    }

    if not_started > 0 {
        let warn = format!("  {not_started} task(s) not started (max concurrent limit)");
        super::cards::push_card_row(
            out,
            Some(hit_targets),
            Some(click_target),
            border_color,
            width,
            vec![Span::styled(
                truncate_str(&warn, card_inner_w),
                Style::default().fg(yellow_warn()).bg(bg_surface()),
            )],
        );
    }
}
