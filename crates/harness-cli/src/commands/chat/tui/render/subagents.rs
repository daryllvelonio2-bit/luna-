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

/// The window start `render_drawer` shows for `sel`: the first visible index whose
/// rows fill the `list_h` data rows, anchored so the selection stays in view.
pub(crate) fn drawer_window_start(sel: usize, list_h: usize) -> usize {
    sel.saturating_sub(list_h.saturating_sub(1).max(1))
}

/// The number of data rows `render_drawer` fits in a drawer of `height`.
/// The canonical modal frame carries the tab title and key hint on its
/// borders, so the whole inner rect is list rows.
pub(crate) fn drawer_list_height(height: u16) -> usize {
    (height as usize).max(1)
}

/// Map a drawer click to a visible-list index, or `None` when past the last row.
///
/// `rel_row` is relative to the drawer rect's top edge: rect row 0 is the border,
/// row 1 is the first data row (the frame carries tabs/hints on its borders).
/// so data starts at rect row 3 (`rect.y + 3`). The visible row offset is added to
/// the same window start `render_drawer` uses, so scrolled windows still map the
/// row under the pointer instead of an absolute row.
pub(crate) fn drawer_visible_index(rel_row: usize, window_start: usize) -> Option<usize> {
    // Rect row 0 is the top border; row 1 is the first data row.
    rel_row.checked_sub(1).map(|row| window_start + row)
}

/// The visible-list index a drawer click selects, or `None` for rows outside
/// the rendered window (top border, rows below the window) or past the last
/// visible row.
pub(crate) fn drawer_click_index(
    rel_row: usize,
    selected: usize,
    drawer_height: u16,
    visible_len: usize,
) -> Option<usize> {
    if visible_len == 0 {
        return None;
    }
    let list_h = drawer_list_height(drawer_height.saturating_sub(2));
    let sel = selected.min(visible_len.saturating_sub(1));
    let window_start = drawer_window_start(sel, list_h);
    let idx = drawer_visible_index(rel_row, window_start)?;
    // Rows below the visible window (blank fill and the footer) select nothing.
    if idx >= window_start + list_h {
        return None;
    }
    (idx < visible_len).then_some(idx)
}

/// Human status word for a drawer row, right-aligned like the screenshot's "Running".
fn drawer_status_word(status: &str) -> String {
    // Producers match on a trimmed, lowercased status but clone it verbatim
    // (`finish_stale_running`), so compare the trimmed word — otherwise a
    // padded `  cancelled` renders verbatim instead of title-cased.
    let word = status.trim();
    // Shell/terminal jobs finish with parenthetical/detail forms the
    // subagent enum never produces (`completed (exit 0)`,
    // `failed (exit 1)`, `failed to spawn: …`): title-case just the head
    // word and keep the detail verbatim, so a finished job reads
    // `Completed (exit 0)` / `Failed (exit 1)` / `Failed: to spawn: …`
    // instead of the producers' lowercase. A bare head word without
    // detail drops the detail (`completed` → `Completed`). The head
    // splits on the first space, `(`, or `:` so `failed: boom` still
    // matches its head. The same detail treatment covers `paused`,
    // `cancelled`, `stopped`, and `killed`, whose verbatim-cloned
    // activity can also carry detail (`cancelled by user`,
    // `killed (SIGKILL)`).
    let (head, rest) = match word.find(|c: char| c.is_whitespace() || c == '(' || c == ':') {
        Some(pos) => (&word[..pos], word[pos..].trim()),
        None => (word, ""),
    };
    if head.eq_ignore_ascii_case("running") && rest.is_empty() {
        "Running".to_string()
    } else if head.eq_ignore_ascii_case("completed") {
        let detail = rest.trim_start_matches([':', ' ']);
        if detail.is_empty() {
            "Completed".to_string()
        } else if detail.starts_with('(') {
            format!("Completed {detail}")
        } else {
            format!("Completed: {detail}")
        }
    } else if head.eq_ignore_ascii_case("paused") {
        let detail = rest.trim_start_matches([':', ' ']);
        if detail.is_empty() {
            "Paused".to_string()
        } else if detail.starts_with('(') {
            format!("Paused {detail}")
        } else {
            format!("Paused: {detail}")
        }
    } else if head.eq_ignore_ascii_case("cancelled") {
        let detail = rest.trim_start_matches([':', ' ']);
        if detail.is_empty() {
            "Cancelled".to_string()
        } else if detail.starts_with('(') {
            format!("Cancelled {detail}")
        } else {
            format!("Cancelled: {detail}")
        }
    } else if head.eq_ignore_ascii_case("stopped") {
        let detail = rest.trim_start_matches([':', ' ']);
        if detail.is_empty() {
            "Stopped".to_string()
        } else if detail.starts_with('(') {
            format!("Stopped {detail}")
        } else {
            format!("Stopped: {detail}")
        }
    } else if head.eq_ignore_ascii_case("failed") {
        let detail = rest.trim_start_matches([':', ' ']);
        if detail.is_empty() {
            "Failed".to_string()
        } else if detail.starts_with('(') {
            format!("Failed {detail}")
        } else {
            format!("Failed: {detail}")
        }
    } else if head.eq_ignore_ascii_case("killed") {
        let detail = rest.trim_start_matches([':', ' ']);
        if detail.is_empty() {
            "Killed".to_string()
        } else if detail.starts_with('(') {
            format!("Killed {detail}")
        } else {
            format!("Killed: {detail}")
        }
    } else if head.eq_ignore_ascii_case("error") {
        // `BackgroundTaskQueue` records a wait failure as `error: …` — the
        // last shell-job finish form. Title-case the head like every other
        // status word instead of rendering the lowercase producer verbatim.
        let detail = rest.trim_start_matches([':', ' ']);
        if detail.is_empty() {
            "Error".to_string()
        } else if detail.starts_with('(') {
            format!("Error {detail}")
        } else {
            format!("Error: {detail}")
        }
    } else if word.is_empty() {
        "—".to_string()
    } else {
        status.to_string()
    }
}

/// The filtered view of one tab's rows: (label, status word, original index) for each
/// visible row. `selected` movement code indexes into this filtered list.
pub(crate) fn drawer_visible_subs(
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

pub(crate) fn drawer_visible_jobs(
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
/// Title for the drawer frame: the active tab plus the other two, in the
/// canonical modal-title style (the frame renders it bold primary).
fn drawer_title(tab: DrawerTab) -> String {
    match tab {
        DrawerTab::Subagents => "Subagents · Shell · Terminals".to_string(),
        DrawerTab::Shell => "Shell · Subagents · Terminals".to_string(),
        DrawerTab::Terminals => "Terminals · Subagents · Shell".to_string(),
    }
}

/// Hint for the drawer frame bottom border (same slot every modal uses).
fn drawer_hint(tab: DrawerTab) -> &'static str {
    let _ = tab;
    "←/→ tabs · enter open · ctrl+d stop · ctrl+a inactive · esc"
}

/// The drawer itself: canonical modal frame (title = tabs, bottom hint =
/// keys) + canonical selectable list rows. No bespoke tab bar or footer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_drawer(
    frame: &mut Frame,
    rect: Rect,
    items: &[SubagentUiEntry],
    jobs: &[harness_core::tasks::JobSummary],
    tab: DrawerTab,
    selected: usize,
    active_only: bool,
    spinner_tick: usize,
) {
    let inner = draw_modal_frame(frame, rect, &drawer_title(tab), drawer_hint(tab));
    if inner.height < 3 || inner.width < 10 {
        return;
    }
    let visible = match tab {
        DrawerTab::Subagents => drawer_visible_subs(items, active_only),
        DrawerTab::Shell | DrawerTab::Terminals => drawer_visible_jobs(jobs, tab, active_only),
    };
    let sel = selected.min(visible.len().saturating_sub(1));
    let list_h = drawer_list_height(inner.height);

    let mut rows: Vec<Line<'static>> = Vec::new();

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
            truncate_str(&format!(" {msg}"), inner.width as usize),
            Style::default().fg(text_muted()).bg(bg_elevated()),
        )));
    } else {
        let scroll = drawer_window_start(sel, list_h);
        for (vi, (label, status, _)) in visible.iter().enumerate().skip(scroll).take(list_h) {
            let is_sel = vi == sel;
            let running = status.eq_ignore_ascii_case("running");
            let left = if running {
                format!(
                    "{} {label}",
                    SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()]
                )
            } else {
                label.clone()
            };
            // Drawer statuses carry detail (`Failed: to spawn: …`) the
            // 20-cell modal budget would ellipsize; allow up to half the row.
            let right_cap = (inner.width as usize / 2).max(20);
            rows.push(super::modals::modal_list_row_capped(
                &left,
                status,
                is_sel,
                inner.width as usize,
                right_cap,
            ));
        }
        if let Some(badge) = picker_range_badge(
            drawer_window_start(sel, list_h),
            list_h,
            visible.len(),
            inner.width as usize,
        ) {
            rows.push(badge);
        }
    }

    frame.render_widget(Paragraph::new(rows), inner);
}

/// Canonical status glyph + color for a subagent, shared with the settled
/// transcript cards (`✓`/`✖`/`⏸` family + green/yellow/red helpers).
fn subagent_status_glyph(status: &str, spinner_tick: usize) -> (&'static str, Color) {
    if status == "running" {
        let frames: &[&str] = &SPINNER_FRAMES;
        let glyph: &'static str = match frames.get(spinner_tick % frames.len()) {
            Some(g) => g,
            None => "⠋",
        };
        (glyph, accent_coral())
    } else if status == "completed" {
        ("✓", green_ok())
    } else if status == "paused" {
        ("⏸", yellow_warn())
    } else if status == "cancelled" {
        ("○", text_muted())
    } else if status.starts_with("failed") {
        ("✖", red_err())
    } else {
        ("○", text_muted())
    }
}

pub(crate) fn render_subagent_inspector(
    frame: &mut Frame,
    rect: Rect,
    items: &[SubagentUiEntry],
    current_idx: usize,
    scroll: &mut usize,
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

    // Status glyph/color through the same helpers the settled cards use.
    let (status_icon, status_color) = subagent_status_glyph(&item.status, spinner_tick);

    let mut header_rows = Vec::new();
    let title_line = format!("{status_icon} {} — {}", item.agent, item.title);
    let cycle_badge = if items.len() > 1 {
        format!("Tab: {} of {} ›", current_idx + 1, items.len())
    } else {
        String::new()
    };
    let avail_title = (inner.width as usize).saturating_sub(cycle_badge.len() + 3);
    let title_trunc = truncate_str(&title_line, avail_title);
    let hpad = (inner.width as usize).saturating_sub(title_trunc.width() + cycle_badge.len() + 2);

    header_rows.push(Line::from(vec![
        Span::styled(" ", Style::default().bg(bg_elevated())),
        Span::styled(
            status_icon.to_string(),
            Style::default().fg(status_color).bg(bg_elevated()),
        ),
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
    let clamped_scroll = (*scroll).min(max_scroll);
    *scroll = clamped_scroll;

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
            text_primary()
        } else if trimmed.starts_with("✔ Tool Result") && trimmed.contains("FAILED") {
            red_err()
        } else if trimmed.starts_with("✔ Tool Result") {
            green_ok()
        } else if trimmed.starts_with("===") || trimmed.starts_with("───") {
            text_muted()
        } else {
            text_primary()
        };
        let mut style = Style::default().fg(color).bg(bg_elevated());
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
                Span::styled("▎ ", Style::default().fg(accent_coral()).bg(bg_elevated())),
                Span::styled(
                    "Task Goal: ",
                    Style::default()
                        .fg(accent_coral())
                        .add_modifier(Modifier::BOLD)
                        .bg(bg_elevated()),
                ),
            ]));
            for qline in wrap_plain_text(&item.title, card_inner_w) {
                let pad = card_inner_w.saturating_sub(qline.width());
                lines.push(Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(accent_coral()).bg(bg_elevated())),
                    Span::styled(qline, Style::default().fg(text_primary()).bg(bg_elevated())),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg_elevated())),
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
                Style::default().fg(text_muted()).bg(bg_elevated()),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                format!("  No transcript recorded. (Status: {})", item.status),
                Style::default().fg(text_muted()).bg(bg_elevated()),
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
                Span::styled("▎ ", Style::default().fg(accent_coral()).bg(bg_elevated())),
                Span::styled(
                    format!("{label}: "),
                    Style::default()
                        .fg(accent_coral())
                        .add_modifier(Modifier::BOLD)
                        .bg(bg_elevated()),
                ),
            ]));
            for qline in wrap_plain_text(&turn.user_query, card_inner_w) {
                let pad = card_inner_w.saturating_sub(qline.width());
                lines.push(Line::from(vec![
                    Span::styled("▎ ", Style::default().fg(accent_coral()).bg(bg_elevated())),
                    Span::styled(qline, Style::default().fg(text_primary()).bg(bg_elevated())),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg_elevated())),
                ]));
            }
            lines.push(Line::default());
        }

        let (turn_glyph, turn_color) = subagent_status_glyph(&item.status, 0);
        let mut header_spans = vec![
            Span::styled(
                format!("{turn_glyph} "),
                Style::default().fg(turn_color).bg(bg_elevated()),
            ),
            Span::styled(
                format!("Subagent [{}]", item.agent),
                Style::default()
                    .fg(text_primary())
                    .bg(bg_elevated())
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        // Replay forbids inventing a duration: a zero here means "not measured", not 0.0s.
        if !turn.duration.is_zero() {
            header_spans.push(Span::styled(
                format!(" · {:.1}s", turn.duration.as_secs_f64()),
                Style::default().fg(text_muted()).bg(bg_elevated()),
            ));
        }
        lines.push(Line::from(header_spans));

        if let Some(ref reasoning) = turn.reasoning {
            lines.push(Line::from(Span::styled(
                "  ◈ Thinking",
                Style::default()
                    .fg(text_muted())
                    .bg(bg_elevated())
                    .add_modifier(Modifier::ITALIC),
            )));
            for rline in wrap_plain_text(reasoning, card_inner_w) {
                lines.push(Line::from(Span::styled(
                    format!("    {rline}"),
                    Style::default().fg(text_muted()).bg(bg_elevated()),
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
                            .bg(bg_elevated())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        truncate_str(desc, card_inner_w.saturating_sub(4)),
                        Style::default().fg(text_primary()).bg(bg_elevated()),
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
                        Style::default().fg(c).bg(bg_elevated()),
                    )));
                }
            }
            lines.push(Line::default());
        } else if !turn.tools.is_empty() {
            for tool in &turn.tools {
                let glyph = if tool.is_error { "✖ " } else { "✓ " };
                let glyph_color = if tool.is_error { red_err() } else { green_ok() };
                lines.push(Line::from(vec![
                    Span::styled("  ", Style::default().bg(bg_elevated())),
                    Span::styled(
                        glyph,
                        Style::default()
                            .fg(glyph_color)
                            .bg(bg_elevated())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        truncate_str(&tool.name, 24),
                        Style::default()
                            .fg(text_primary())
                            .bg(bg_elevated())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            " {}",
                            truncate_str(&tool.output, card_inner_w.saturating_sub(28))
                        ),
                        Style::default().fg(text_muted()).bg(bg_elevated()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn drawer_buffer_text(terminal: &Terminal<TestBackend>, width: u16, height: u16) -> String {
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_drawer_snapshot(items: &[SubagentUiEntry], active_only: bool) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| {
                render_drawer(
                    frame,
                    Rect::new(0, 0, 80, 9),
                    items,
                    &[],
                    DrawerTab::Subagents,
                    0,
                    active_only,
                    0,
                );
            })
            .unwrap();
        drawer_buffer_text(&terminal, 80, 12)
    }

    #[test]
    fn drawer_snapshot_after_finish_stays_visible_with_terminal_status() {
        let mut entry = SubagentUiEntry {
            id: "sub_finished_1".to_string(),
            agent: "explore".to_string(),
            title: "Audit drawer".to_string(),
            status: "running".to_string(),
            activity: "running".to_string(),
            elapsed_secs: 3,
            turns: Vec::new(),
            log_tail: Vec::new(),
        };

        // While running, the drawer shows the spinner and Running status.
        let running = render_drawer_snapshot(&[entry.clone()], true);
        assert!(running.contains("Running"), "{running}");
        assert!(running.contains("⠋"), "{running}");

        // After finish, the snapshot must not drop the row or keep spinning:
        // it stays findable once inactive rows are shown (`active_only = false`)
        // and reads Completed with no spinner glyph. Under the still-stale
        // `active_only = true` snapshot the finished row is correctly filtered
        // out — refreshing must clear that flag (see the call-out below).
        entry.status = "completed".to_string();
        entry.activity = "completed".to_string();

        let visible = drawer_visible_subs(&[entry.clone()], false);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].0, "Explore: Audit drawer");
        assert_eq!(visible[0].1, "Completed");
        assert_eq!(visible[0].2, 0);
        assert_eq!(drawer_visible_subs(&[entry.clone()], true).len(), 0);

        let finished = render_drawer_snapshot(&[entry.clone()], false);
        assert!(finished.contains("Completed"), "{finished}");
        assert!(finished.contains("Audit drawer"), "{finished}");
        assert!(!finished.contains("Running"), "{finished}");
        assert!(!finished.contains("⠋"), "{finished}");

        // The stale `active_only=true` snapshot renders the empty-state line,
        // not a spinning row: the bug this pins is the refresh path keeping
        // that flag set after the last running agent finishes.
        let stale = render_drawer_snapshot(&[entry], true);
        assert!(stale.contains("No active subagents"), "{stale}");
        assert!(!stale.contains("Audit drawer"), "{stale}");
        assert!(!stale.contains("⠋"), "{stale}");
    }

    #[test]
    fn drawer_snapshot_after_failure_stays_visible_without_spinner() {
        let entry = SubagentUiEntry {
            id: "sub_failed_1".to_string(),
            agent: "explore".to_string(),
            title: "Audit drawer".to_string(),
            status: "failed: boom".to_string(),
            activity: "failed: boom".to_string(),
            elapsed_secs: 3,
            turns: Vec::new(),
            log_tail: Vec::new(),
        };

        let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].1, "Failed: boom");
        assert_eq!(
            drawer_visible_subs(std::slice::from_ref(&entry), true).len(),
            0
        );

        let finished = render_drawer_snapshot(&[entry], false);
        assert!(finished.contains("Failed: boom"), "{finished}");
        assert!(finished.contains("Audit drawer"), "{finished}");
        assert!(!finished.contains("Running"), "{finished}");
        assert!(!finished.contains("⠋"), "{finished}");
    }

    #[test]
    fn drawer_snapshot_after_cancel_stays_visible_without_spinner() {
        let entry = SubagentUiEntry {
            id: "sub_cancelled_1".to_string(),
            agent: "explore".to_string(),
            title: "Audit drawer".to_string(),
            status: "cancelled".to_string(),
            activity: "cancelled by user".to_string(),
            elapsed_secs: 3,
            turns: Vec::new(),
            log_tail: Vec::new(),
        };

        let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].1, "Cancelled");
        assert_eq!(
            drawer_visible_subs(std::slice::from_ref(&entry), true).len(),
            0
        );

        let finished = render_drawer_snapshot(&[entry], false);
        assert!(finished.contains("Cancelled"), "{finished}");
        assert!(finished.contains("Audit drawer"), "{finished}");
        assert!(!finished.contains("Running"), "{finished}");
        assert!(!finished.contains("⠋"), "{finished}");
    }

    #[test]
    fn drawer_snapshot_after_stop_stays_visible_title_cased_without_spinner() {
        // `stopped` is produced by `finish_stale_running` when a row's terminal
        // activity word is "stopped", and by the jobs store. It must read
        // "Stopped" like the other human status words (not verbatim
        // lowercase), stay visible when inactive rows are shown, and never
        // spin: only `running` gets the spinner prefix in the drawer list row.
        let entry = SubagentUiEntry {
            id: "sub_stopped_1".to_string(),
            agent: "explore".to_string(),
            title: "Audit drawer".to_string(),
            status: "stopped".to_string(),
            activity: "stopped".to_string(),
            elapsed_secs: 3,
            turns: Vec::new(),
            log_tail: Vec::new(),
        };

        let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].1, "Stopped");
        assert_eq!(
            drawer_visible_subs(std::slice::from_ref(&entry), true).len(),
            0
        );

        let finished = render_drawer_snapshot(&[entry], false);
        assert!(finished.contains("Stopped"), "{finished}");
        assert!(finished.contains("Audit drawer"), "{finished}");
        assert!(!finished.contains("Running"), "{finished}");
        assert!(!finished.contains("⠋"), "{finished}");
    }

    #[test]
    fn drawer_snapshot_after_pause_stays_visible_title_cased_without_spinner() {
        // `paused` is produced by `subagent_record_to_summary` and by the
        // refresh rewrite, and is a resumable mid-flight state (not finished).
        // It must read "Paused" like the other human status words, stay
        // visible when inactive rows are shown, and never spin: only
        // `running` gets the spinner prefix in the drawer list row.
        let entry = SubagentUiEntry {
            id: "sub_paused_1".to_string(),
            agent: "explore".to_string(),
            title: "Audit drawer".to_string(),
            status: "paused".to_string(),
            activity: "paused".to_string(),
            elapsed_secs: 3,
            turns: Vec::new(),
            log_tail: Vec::new(),
        };

        let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].1, "Paused");
        assert_eq!(
            drawer_visible_subs(std::slice::from_ref(&entry), true).len(),
            0
        );

        let finished = render_drawer_snapshot(&[entry], false);
        assert!(finished.contains("Paused"), "{finished}");
        assert!(finished.contains("Audit drawer"), "{finished}");
        assert!(!finished.contains("Running"), "{finished}");
        assert!(!finished.contains("⠋"), "{finished}");
    }

    #[test]
    fn drawer_snapshot_after_bare_failure_stays_visible_without_spinner() {
        // A locally finished delegate records bare `failed` (no `: error`
        // suffix, unlike the remote record path above) via
        // `finish_delegate_task_with_result`, and the refresh copies it
        // verbatim. The drawer must read it "Failed" (the empty-rest
        // `strip_prefix("failed")` branch), stay visible when inactive rows
        // are shown, and never spin: only `running` gets the spinner prefix.
        let entry = SubagentUiEntry {
            id: "sub_bare_failed_1".to_string(),
            agent: "explore".to_string(),
            title: "Audit drawer".to_string(),
            status: "failed".to_string(),
            activity: "failed".to_string(),
            elapsed_secs: 3,
            turns: Vec::new(),
            log_tail: Vec::new(),
        };

        let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].1, "Failed");
        assert_eq!(
            drawer_visible_subs(std::slice::from_ref(&entry), true).len(),
            0
        );

        let finished = render_drawer_snapshot(&[entry], false);
        assert!(finished.contains("Failed"), "{finished}");
        assert!(!finished.contains("Failed:"), "{finished}");
        assert!(finished.contains("Audit drawer"), "{finished}");
        assert!(!finished.contains("Running"), "{finished}");
        for frame in SPINNER_FRAMES {
            assert!(!finished.contains(frame), "{finished}");
        }
    }

    #[test]
    fn drawer_snapshot_finished_row_stops_spinning_beside_running_row() {
        // Single-entry snapshots cannot prove a finished row stopped spinning
        // while another subagent is still running: the spinner glyph then
        // legitimately appears elsewhere in the buffer. Pin it per row — the
        // finished row reads Completed with no spinner frame on its line,
        // the still-running row keeps its spinner (tick fixed at 0, so this
        // is deterministic), and row order is preserved after the finish.
        let items = [
            SubagentUiEntry {
                id: "sub_running_mixed".to_string(),
                agent: "explore".to_string(),
                title: "Scan repository".to_string(),
                status: "running".to_string(),
                activity: "running".to_string(),
                elapsed_secs: 5,
                turns: Vec::new(),
                log_tail: Vec::new(),
            },
            SubagentUiEntry {
                id: "sub_finished_mixed".to_string(),
                agent: "general".to_string(),
                title: "Write summary".to_string(),
                status: "completed".to_string(),
                activity: "completed".to_string(),
                elapsed_secs: 7,
                turns: Vec::new(),
                log_tail: Vec::new(),
            },
        ];

        let visible = drawer_visible_subs(&items, false);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].1, "Running");
        assert_eq!(visible[0].2, 0);
        assert_eq!(visible[1].1, "Completed");
        assert_eq!(visible[1].2, 1);
        let active = drawer_visible_subs(&items, true);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].2, 0);

        let snapshot = render_drawer_snapshot(&items, false);
        let running_line = snapshot
            .lines()
            .find(|line| line.contains("Scan repository"))
            .expect("running row missing from drawer snapshot");
        let finished_line = snapshot
            .lines()
            .find(|line| line.contains("Write summary"))
            .expect("finished row missing from drawer snapshot");

        assert!(running_line.contains("Running"), "{snapshot}");
        assert!(running_line.contains(SPINNER_FRAMES[0]), "{snapshot}");
        assert!(finished_line.contains("Completed"), "{snapshot}");
        assert!(!finished_line.contains("Running"), "{snapshot}");
        for frame in SPINNER_FRAMES {
            assert!(!finished_line.contains(frame), "{snapshot}");
        }
        let running_pos = snapshot.find("Scan repository").unwrap();
        let finished_pos = snapshot.find("Write summary").unwrap();
        assert!(running_pos < finished_pos, "{snapshot}");
    }

    #[test]
    fn drawer_snapshot_after_case_variant_failure_stays_visible_without_spinner() {
        // `finish_stale_running` matches on a lowercased, trimmed activity
        // but clones it verbatim into `status`, so a finished row can carry
        // `FAILED: boom` or a padded `  failed: boom`. The drawer must still
        // title-case it `Failed: …` like every other status word.
        for status in ["FAILED: boom", "  failed: boom", "Failed: boom"] {
            let entry = SubagentUiEntry {
                id: "sub_case_failed".to_string(),
                agent: "explore".to_string(),
                title: "Audit drawer".to_string(),
                status: status.to_string(),
                activity: status.to_string(),
                elapsed_secs: 3,
                turns: Vec::new(),
                log_tail: Vec::new(),
            };
            let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
            assert_eq!(visible.len(), 1, "{status}");
            assert_eq!(visible[0].1, "Failed: boom", "{status}");
            let finished = render_drawer_snapshot(&[entry], false);
            assert!(finished.contains("Failed: boom"), "{finished}");
            assert!(finished.contains("Audit drawer"), "{finished}");
            assert!(!finished.contains("Running"), "{finished}");
            for frame in SPINNER_FRAMES {
                assert!(!finished.contains(frame), "{finished}");
            }
        }
    }

    #[test]
    fn drawer_snapshot_after_padded_terminal_status_stays_visible_without_spinner() {
        // `finish_stale_running` matches on a trimmed, lowercased activity
        // but clones it verbatim into `status`, so a finished row can carry
        // a padded `  cancelled` / `  stopped` (or a padded empty rest on a
        // case-variant `failed`). The drawer must title-case those like
        // every other status word, not render them verbatim.
        for (status, word) in [
            ("  cancelled", "Cancelled"),
            ("\tstopped ", "Stopped"),
            ("  FAILED  ", "Failed"),
        ] {
            let entry = SubagentUiEntry {
                id: "sub_padded_terminal".to_string(),
                agent: "explore".to_string(),
                title: "Audit drawer".to_string(),
                status: status.to_string(),
                activity: status.to_string(),
                elapsed_secs: 3,
                turns: Vec::new(),
                log_tail: Vec::new(),
            };
            let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
            assert_eq!(visible.len(), 1, "{status:?}");
            assert_eq!(visible[0].1, word, "{status:?}");
            let finished = render_drawer_snapshot(&[entry], false);
            assert!(finished.contains(word), "{status:?} {finished}");
            assert!(finished.contains("Audit drawer"), "{finished}");
            assert!(!finished.contains("Running"), "{finished}");
            for frame in SPINNER_FRAMES {
                assert!(!finished.contains(frame), "{finished}");
            }
        }
    }

    #[test]
    fn drawer_snapshot_after_tab_separated_terminal_status_stays_visible_without_spinner() {
        // `finish_stale_running` matches on a trimmed, lowercased activity
        // but clones it verbatim, so a finished row can carry a tab separator
        // (`failed<TAB>boom`, `cancelled<TAB>by user`). Whitespace is one
        // class: the head must still title-case and the detail stay verbatim.
        for (status, word) in [
            ("failed\tboom", "Failed: boom"),
            ("cancelled\tby user", "Cancelled: by user"),
            ("completed\t(exit 0)", "Completed (exit 0)"),
        ] {
            let entry = SubagentUiEntry {
                id: "sub_tab_terminal".to_string(),
                agent: "explore".to_string(),
                title: "Audit drawer".to_string(),
                status: status.to_string(),
                activity: status.to_string(),
                elapsed_secs: 3,
                turns: Vec::new(),
                log_tail: Vec::new(),
            };
            let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
            assert_eq!(visible.len(), 1, "{status:?}");
            assert_eq!(visible[0].1, word, "{status:?}");
            let finished = render_drawer_snapshot(&[entry], false);
            assert!(finished.contains(word), "{status:?} {finished}");
            assert!(finished.contains("Audit drawer"), "{finished}");
            assert!(!finished.contains("Running"), "{finished}");
            for frame in SPINNER_FRAMES {
                assert!(!finished.contains(frame), "{finished}");
            }
        }
    }

    fn job_summary(status: &str, is_daemon: bool) -> harness_core::tasks::JobSummary {
        harness_core::tasks::JobSummary {
            id: format!("job_{status}"),
            command: "cargo test".to_string(),
            workdir: String::new(),
            status: status.to_string(),
            elapsed_secs: 3,
            log_path: String::new(),
            is_daemon,
        }
    }

    fn render_job_drawer_snapshot(
        jobs: &[harness_core::tasks::JobSummary],
        tab: DrawerTab,
        active_only: bool,
    ) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|frame| {
                render_drawer(
                    frame,
                    Rect::new(0, 0, 80, 9),
                    &[],
                    jobs,
                    tab,
                    0,
                    active_only,
                    0,
                );
            })
            .unwrap();
        drawer_buffer_text(&terminal, 80, 12)
    }

    #[test]
    fn drawer_snapshot_after_terminal_status_with_detail_stays_visible_without_spinner() {
        // `finish_stale_running` matches on a trimmed, lowercased activity
        // but clones it verbatim into `status`, so a finished/cancelled/
        // stopped/paused/killed row can carry detail past the head word
        // (`cancelled by user`, `killed (SIGKILL)`, `paused: waiting`,
        // `stopped (stale)`). The drawer must title-case just the head
        // word — like `completed`/`failed` already do — keeping the
        // detail verbatim after it (`Cancelled: by user`, `Paused:
        // waiting`, `Stopped (stale)`, `Killed (SIGKILL)`), stay visible
        // when inactive rows are shown, and never spin: only `running`
        // gets the spinner prefix in the drawer list row. Tick is fixed at 0,
        // so the snapshot checks are deterministic with no timing.
        for (status, word) in [
            ("cancelled by user", "Cancelled: by user"),
            ("cancelled: by user", "Cancelled: by user"),
            ("killed (SIGKILL)", "Killed (SIGKILL)"),
            ("killed: signal 9", "Killed: signal 9"),
            ("paused: waiting for input", "Paused: waiting for input"),
            ("paused (checkpoint)", "Paused (checkpoint)"),
            ("stopped (stale)", "Stopped (stale)"),
            ("stopped: stale worker", "Stopped: stale worker"),
        ] {
            let entry = SubagentUiEntry {
                id: "sub_terminal_detail".to_string(),
                agent: "explore".to_string(),
                title: "Audit drawer".to_string(),
                status: status.to_string(),
                activity: status.to_string(),
                elapsed_secs: 3,
                turns: Vec::new(),
                log_tail: Vec::new(),
            };
            let visible = drawer_visible_subs(std::slice::from_ref(&entry), false);
            assert_eq!(visible.len(), 1, "{status}");
            assert_eq!(visible[0].1, word, "{status}");
            assert_eq!(
                drawer_visible_subs(std::slice::from_ref(&entry), true).len(),
                0,
                "{status}"
            );

            let finished = render_drawer_snapshot(&[entry], false);
            assert!(finished.contains(word), "{status} {finished}");
            assert!(finished.contains("Audit drawer"), "{finished}");
            assert!(!finished.contains("Running"), "{finished}");
            for frame in SPINNER_FRAMES {
                assert!(!finished.contains(frame), "{finished}");
            }
        }
    }

    #[test]
    fn drawer_snapshot_after_finished_shell_job_stays_visible_without_spinner() {
        // `BackgroundTaskQueue::finish` records shell/terminal jobs with
        // parenthetical/detail statuses the subagent enum never produces:
        // `completed (exit 0)`, `failed (exit 1)`, `killed`, and
        // `failed to spawn: …`. After finish the Shell-tab row must stay
        // visible when inactive rows are shown, title-case its head word
        // (`Completed (exit 0)`, `Failed (exit 1)`, `Killed`,
        // `Failed: to spawn: …`), and never spin: only `running` gets
        // the spinner prefix in the drawer list row. Tick is fixed at 0, so
        // the snapshot checks are deterministic with no timing.
        for (status, is_daemon, word) in [
            ("completed (exit 0)", false, "Completed (exit 0)"),
            ("failed (exit 1)", false, "Failed (exit 1)"),
            ("failed to spawn: oom", false, "Failed: to spawn: oom"),
            ("killed", false, "Killed"),
            ("completed (exit 0)", true, "Completed (exit 0)"),
        ] {
            let tab = if is_daemon {
                DrawerTab::Terminals
            } else {
                DrawerTab::Shell
            };
            let job = job_summary(status, is_daemon);
            let visible = drawer_visible_jobs(std::slice::from_ref(&job), tab, false);
            assert_eq!(visible.len(), 1, "{status}");
            assert_eq!(visible[0].1, word, "{status}");
            assert_eq!(visible[0].2, 0, "{status}");
            assert_eq!(
                drawer_visible_jobs(std::slice::from_ref(&job), tab, true).len(),
                0,
                "{status}"
            );

            let finished = render_job_drawer_snapshot(&[job], tab, false);
            assert!(finished.contains(word), "{status} {finished}");
            assert!(finished.contains("cargo test"), "{finished}");
            assert!(!finished.contains("Running"), "{finished}");
            for frame in SPINNER_FRAMES {
                assert!(!finished.contains(frame), "{finished}");
            }
            // The verbatim lowercase producer word must not survive.
            if word != status {
                assert!(!finished.contains(status), "{status} {finished}");
            }
        }
    }

    #[test]
    fn inspector_body_uses_canonical_modal_surface_and_status_glyph() {
        // The inspector body renders inside `draw_modal_frame` (bg_elevated):
        // every span must sit on that surface (not the transcript-card
        // bg_surface), and the per-turn header must use the shared
        // status glyph/color (like the inspector header), not a bespoke
        // cyan dot+label.
        let entry = SubagentUiEntry {
            id: "sub_canon_1".to_string(),
            agent: "Explore".to_string(),
            title: "Map the system".to_string(),
            status: "completed".to_string(),
            activity: "completed".to_string(),
            elapsed_secs: 2,
            turns: vec![crate::commands::chat::render::TurnRecord {
                user_query: "Map it".to_string(),
                reasoning: None,
                tools: Vec::new(),
                tool_items: Vec::new(),
                duration: std::time::Duration::from_secs(2),
                reply: "Done.".to_string(),
                command_output: false,
                stats: None,
            }],
            log_tail: Vec::new(),
        };
        let lines = build_subagent_inspector_lines(&entry, 80);
        for line in &lines {
            for span in &line.spans {
                assert_ne!(
                    span.style.bg,
                    Some(bg_surface()),
                    "inspector body span on card surface: {:?}",
                    span.content
                );
                assert_ne!(
                    span.style.fg,
                    Some(cyan_link()),
                    "inspector body span uses bespoke cyan: {:?}",
                    span.content
                );
            }
        }
        let text: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|sp| sp.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("\u{2713} Subagent [Explore]"), "{text}");
    }

    #[test]
    fn drawer_snapshot_after_wait_error_job_stays_visible_title_cased_without_spinner() {
        // `BackgroundTaskQueue` records a wait failure as `error: …` — the
        // last shell-job finish form. After finish the Shell-tab row must
        // stay visible when inactive rows are shown, title-case its head
        // word (`Error: …`), and never spin: only `running` gets the spinner
        // prefix in the drawer list row. Tick is fixed at 0, so the snapshot checks
        // are deterministic with no timing.
        for (status, word) in [("error: no child processes", "Error: no child processes")] {
            let job = job_summary(status, false);
            let visible = drawer_visible_jobs(std::slice::from_ref(&job), DrawerTab::Shell, false);
            assert_eq!(visible.len(), 1, "{status}");
            assert_eq!(visible[0].1, word, "{status}");
            assert_eq!(visible[0].2, 0, "{status}");
            assert_eq!(
                drawer_visible_jobs(std::slice::from_ref(&job), DrawerTab::Shell, true).len(),
                0,
                "{status}"
            );

            let finished = render_job_drawer_snapshot(&[job], DrawerTab::Shell, false);
            assert!(finished.contains(word), "{status} {finished}");
            assert!(finished.contains("cargo test"), "{finished}");
            assert!(!finished.contains("Running"), "{finished}");
            for frame in SPINNER_FRAMES {
                assert!(!finished.contains(frame), "{finished}");
            }
            // The verbatim lowercase producer word must not survive.
            assert!(!finished.contains(status), "{status} {finished}");
        }
    }
}
