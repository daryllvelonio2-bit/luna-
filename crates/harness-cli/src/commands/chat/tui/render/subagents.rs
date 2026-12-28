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
    "←/→ tabs · enter open · q stdin · ctrl+d stop · ctrl+a inactive · esc"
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
                    crate::commands::chat::tui::appearance::spinner_frame(spinner_tick)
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

/// Render the subagent inspector in the full TUI layout (no floating popup box):
/// the main transcript area shows the selected subagent's conversation
/// on the normal `#0e0e0f` canvas (starting from `area.y`, with no top header
/// since the drawer already lists titles/status), and the bottom input-box area
/// is replaced by the subagent list drawer + model/key-hint row. Returns the
/// drawer `Rect` for mouse click hit-testing.
pub(crate) fn subagent_inspector_fingerprint(item: &SubagentUiEntry) -> u64 {
    let mut h = super::FNV_SEED;
    super::fnv_str(&mut h, &item.id);
    super::fnv_str(&mut h, &item.title);
    super::fnv_str(&mut h, &item.model);
    super::fnv_str(&mut h, &item.status);
    super::fnv_mix(&mut h, item.turns.len() as u64);
    for turn in &item.turns {
        super::fnv_str(&mut h, &turn.user_query);
        super::fnv_str(&mut h, &turn.reply);
        super::fnv_mix(&mut h, turn.tool_items.len() as u64);
        super::fnv_mix(&mut h, turn.tools.len() as u64);
    }
    super::fnv_mix(&mut h, item.log_tail.len() as u64);
    h
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_subagent_inspector_full_tui(
    frame: &mut Frame,
    area: Rect,
    items: &[SubagentUiEntry],
    jobs: &[harness_core::tasks::JobSummary],
    current_idx: usize,
    scroll: &mut usize,
    spinner_tick: usize,
    cache: &mut super::super::state::SubagentInspectorCache,
    revision: u64,
) -> Rect {
    let margin = if area.width >= 48 { 2 } else { 1 };
    let content_x = area.x + margin;
    let content_w = area.width.saturating_sub(margin * 2).max(16);

    let drawer_h = DRAWER_HEIGHT
        .min(area.height.saturating_sub(7).max(4))
        .max(4);
    let hint_h: u16 = 1;
    let drawer_y = area.y + area.height.saturating_sub(drawer_h + hint_h);
    let drawer_area = Rect {
        x: content_x,
        y: drawer_y,
        width: content_w,
        height: drawer_h,
    };

    if let Some(item) = items.get(current_idx) {
        let body_y = area.y;
        let body_h = drawer_y.saturating_sub(body_y);
        if body_h > 0 {
            let body_rect = Rect {
                x: content_x,
                y: body_y,
                width: content_w,
                height: body_h,
            };
            let card_inner_w = (content_w as usize).saturating_sub(4).max(10);
            let key = super::super::state::SubagentInspectorCacheKey {
                item_id: item.id.clone(),
                revision,
                fingerprint: subagent_inspector_fingerprint(item),
                width: content_w as usize,
                card_inner_w,
                theme: crate::commands::chat::tui::theme::active_theme(),
                theme_variant: crate::commands::chat::tui::theme::active_variant(),
            };
            if !cache.matches(&key) {
                let lines = build_subagent_inspector_lines(item, content_w as usize);
                cache.store(key, lines);
            }
            let content_lines = &cache.lines;
            let visible_h = body_h as usize;
            let max_scroll = content_lines.len().saturating_sub(visible_h);
            let clamped_scroll = (*scroll).min(max_scroll);
            *scroll = clamped_scroll;
            let rows: Vec<Line<'static>> = content_lines
                .iter()
                .skip(clamped_scroll)
                .take(visible_h)
                .cloned()
                .collect();
            frame.render_widget(Paragraph::new(rows), body_rect);
        }
    }

    // Bottom area: subagent list drawer replacing the composer input box.
    render_drawer(
        frame,
        drawer_area,
        items,
        jobs,
        DrawerTab::Subagents,
        current_idx,
        false,
        spinner_tick,
    );

    // Bottom 1-row footer: active subagent model + key hints matching normal TUI chrome.
    let hint_y = drawer_area.y + drawer_area.height;
    if hint_y < area.y + area.height {
        let base_hint = if items.len() > 1 {
            "esc back · ↑/↓ scroll · tab/click switch subagent · x stop"
        } else {
            "esc back · ↑/↓ scroll · x stop"
        };
        let model_label = items
            .get(current_idx)
            .map(|i| i.model.trim())
            .filter(|m| !m.is_empty());
        let spans = if let Some(model) = model_label {
            let max_w = content_w as usize;
            let model_part = truncate_str(model, max_w / 2);
            let sep = " · ";
            let rem = max_w.saturating_sub(model_part.width() + sep.len());
            vec![
                Span::styled(
                    model_part,
                    Style::default()
                        .fg(accent_coral())
                        .add_modifier(Modifier::BOLD)
                        .bg(bg_canvas()),
                ),
                Span::styled(sep, Style::default().fg(text_muted()).bg(bg_canvas())),
                Span::styled(
                    truncate_str(base_hint, rem),
                    Style::default().fg(text_muted()).bg(bg_canvas()),
                ),
            ]
        } else {
            vec![Span::styled(
                truncate_str(base_hint, content_w as usize),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            )]
        };
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect {
                x: content_x,
                y: hint_y,
                width: content_w,
                height: 1,
            },
        );
    }

    drawer_area
}

/// Empty-transcript fallback, styled with the main transcript's plain
/// canvas/surface tones (goal rendered as a user card, log tail as plain
/// canvas lines) — no bespoke elevated mixture.
fn push_inspector_fallback_lines(
    lines: &mut Vec<Line<'static>>,
    item: &SubagentUiEntry,
    width: usize,
    card_inner_w: usize,
) {
    if !item.title.trim().is_empty() {
        push_user_card(lines, &item.title, width, card_inner_w);
        lines.push(Line::default());
    }
    if !item.log_tail.is_empty() {
        for raw in &item.log_tail {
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
            let mut style = Style::default().fg(color).bg(bg_canvas());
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
        lines.push(Line::default());
    } else if item.status == "running" {
        lines.push(Line::from(Span::styled(
            "  Tools and responses will appear here live.",
            Style::default().fg(text_muted()).bg(bg_canvas()),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            format!("  No transcript recorded. (Status: {})", item.status),
            Style::default().fg(text_muted()).bg(bg_canvas()),
        )));
    }
}

pub(crate) fn build_subagent_inspector_lines(
    item: &SubagentUiEntry,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let card_inner_w = width.saturating_sub(4).max(10);

    if item.turns.is_empty() {
        push_inspector_fallback_lines(&mut lines, item, width, card_inner_w);
        return lines;
    }

    // Reuse the ORIGINAL main TUI settled-turn renderer for each child turn:
    // same user/tool/thinking cards, theme, headers, and block_limit behavior
    // as the conversation transcript. Hit targets are collected but inert
    // here (the modal owns mouse input; scroll only).
    let mut hit_targets: Vec<(usize, TranscriptClickTarget)> = Vec::new();
    let empty_thinking: std::collections::HashSet<(usize, usize)> =
        std::collections::HashSet::new();
    let empty_tools: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    let empty_turns: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for (turn_idx, turn) in item.turns.iter().enumerate() {
        render_single_settled_turn(
            &mut lines,
            &mut hit_targets,
            turn_idx,
            turn,
            None,
            true,
            true,
            None,
            &empty_thinking,
            &empty_tools,
            &empty_turns,
            &empty_turns,
            "Subagent",
            item.model.as_str(),
            width,
            card_inner_w,
        );
    }
    let _ = hit_targets;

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
            let agent_name = agent
                .map(capitalize_first)
                .unwrap_or_else(|| "General".to_string());
            let label = match (agent, desc) {
                (Some(_), Some(d)) => format!("{agent_name} Subagent — {d}"),
                (None, Some(d)) => format!("General Subagent — {d}"),
                (Some(_), None) => format!("{agent_name} Subagent"),
                (None, None) => "General Subagent".to_string(),
            };
            Some(("", label))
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
                Some((
                    "",
                    format!("{} Subagent — {desc}{extra}", capitalize_first(agent)),
                ))
            } else if action == Some("spawn") {
                Some(("", format!("{} Subagent", capitalize_first(agent))))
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

/// Spawn-invocation title for the flat subagent design: prefer the
/// formatted header (`General Subagent — …`), fall back to the raw call
/// line (which the header formatter already summarised at execute time).
pub(crate) fn fallback_title_for_subagent(
    item: &crate::commands::chat::render::TurnProcessItem,
) -> String {
    let (_, body) = format_opencode_tool_header(
        &item.tool_name,
        item.arguments.as_ref(),
        Some(&item.call_formatted),
    );
    let body = body.trim().to_string();
    if !body.is_empty() {
        return body;
    }
    let clean = clean_terminal_text(&item.call_formatted);
    let clean = clean.trim().trim_start_matches("🤖").trim();
    if clean.is_empty() {
        "General Subagent".to_string()
    } else {
        clean.to_string()
    }
}

pub(crate) fn push_subagent_background_card_body(
    out: &mut Vec<Line<'static>>,
    _hit_targets: &mut Vec<(usize, TranscriptClickTarget)>,
    click_target: &TranscriptClickTarget,
    item: &crate::commands::chat::render::TurnProcessItem,
    _border_color: Color,
    _width: usize,
    card_inner_w: usize,
) {
    let _ = click_target;
    let ids = extract_subagent_ids(item.arguments.as_ref(), &item.output);
    let not_started = parse_not_started_count(&item.output);
    let push_plain = |out: &mut Vec<Line<'static>>, text: &str, color: Color| {
        out.push(Line::from(vec![
            Span::styled("  ", Style::default().bg(bg_canvas())),
            Span::styled(
                truncate_str(text, card_inner_w),
                Style::default().fg(color).bg(bg_canvas()),
            ),
        ]));
    };

    if ids.is_empty() && not_started > 0 {
        push_plain(
            out,
            "Not started (concurrency limit reached) · click to view subagents",
            yellow_warn(),
        );
        return;
    }

    if ids.len() <= 1 {
        let status_line = match ids.first() {
            Some(sid) => format!("Spawned in background ({sid}) · click to view progress"),
            None => "Spawned in background · click to view progress".to_string(),
        };
        push_plain(out, &status_line, text_muted());
    } else {
        let header = format!(
            "Spawned {} in background · click to view progress",
            ids.len()
        );
        push_plain(out, &header, text_muted());
        for (idx, sid) in ids.iter().enumerate() {
            let row = match batch_task_title_for_index(item, idx) {
                Some(title) => format!("· {sid} · {title}"),
                None => format!("· {sid}"),
            };
            push_plain(out, &row, text_dim());
        }
    }

    if not_started > 0 {
        let warn = format!("{not_started} task(s) not started (max concurrent limit)");
        push_plain(out, &warn, yellow_warn());
    }
}

/// Full-TUI live view of one background job: header (command/status), the
/// output tail on the main canvas, and a one-row key hint. Esc returns to the
/// drawer; output refreshes on the subagent tick.
pub(crate) struct JobInspectorView<'a> {
    pub command: &'a str,
    pub status: &'a str,
    pub elapsed_secs: u64,
    pub lines: &'a [String],
}

pub(crate) fn render_job_inspector(
    frame: &mut Frame,
    area: Rect,
    view: JobInspectorView<'_>,
    scroll: &mut usize,
    follow: &mut bool,
) {
    let command = view.command;
    let status = view.status;
    let elapsed_secs = view.elapsed_secs;
    let lines = view.lines;
    let margin = if area.width >= 48 { 2 } else { 1 };
    let content_x = area.x + margin;
    let content_w = area.width.saturating_sub(margin * 2).max(16) as usize;
    let hint = "esc back · ↑/↓ scroll · G follow · q stdin · ctrl+d stop";
    let hint_label = format!("{status} · {elapsed_secs}s");
    let header_h: u16 = 2;
    let known = lines.len() + header_h as usize + 1;
    let visible_h = area.height.saturating_sub(header_h + 1) as usize;
    let max_scroll = known.saturating_sub(visible_h).max(1);
    if *follow {
        *scroll = known.saturating_sub(visible_h);
    }
    let clamped = (*scroll).min(max_scroll);
    *scroll = clamped;
    let mut body: Vec<Line<'static>> = Vec::with_capacity(header_h as usize + 1);
    body.push(Line::from(Span::styled(
        truncate_str(command, content_w),
        Style::default()
            .fg(accent_coral())
            .add_modifier(Modifier::BOLD)
            .bg(bg_canvas()),
    )));
    body.push(Line::from(Span::styled(
        truncate_str(&hint_label, content_w),
        Style::default().fg(text_muted()).bg(bg_canvas()),
    )));
    if lines.is_empty() && status == "running" {
        body.push(Line::from(Span::styled(
            "(no output yet)",
            Style::default().fg(text_muted()).bg(bg_canvas()),
        )));
    }
    for line in lines.iter().skip(clamped).take(visible_h) {
        body.push(Line::from(Span::styled(
            truncate_str(line, content_w),
            Style::default().fg(text_primary()).bg(bg_canvas()),
        )));
    }
    frame.render_widget(
        Paragraph::new(body),
        Rect {
            x: content_x,
            y: area.y,
            width: content_w as u16,
            height: area.height.saturating_sub(1).max(1),
        },
    );
    let hint_y = area.y + area.height.saturating_sub(1);
    if hint_y < area.y + area.height {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate_str(hint, content_w),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            ))),
            Rect {
                x: content_x,
                y: hint_y,
                width: content_w as u16,
                height: 1,
            },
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
            model: String::new(),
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
            model: String::new(),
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
            model: String::new(),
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
            model: String::new(),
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
            model: String::new(),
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
            model: String::new(),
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
                model: String::new(),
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
                model: String::new(),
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
                model: String::new(),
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
                model: String::new(),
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
                model: String::new(),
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
                model: String::new(),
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
    fn inspector_body_reuses_main_settled_turn_renderer() {
        // The inspector body reuses `render_single_settled_turn`: the query
        // lands in the main user card (bg_surface) and the reply in the
        // main markdown block, with no bespoke per-turn header row.
        let entry = SubagentUiEntry {
            id: "sub_canon_1".to_string(),
            agent: "Explore".to_string(),
            title: "Map the system".to_string(),
            status: "completed".to_string(),
            activity: "completed".to_string(),
            elapsed_secs: 2,
            model: String::new(),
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
        assert!(text.contains("Map it"), "{text}");
        assert!(text.contains("Done."), "{text}");
        assert!(!text.contains("Subagent [Explore]"), "{text}");
        // At least one span sits on the main card surface (user card).
        assert!(
            lines
                .iter()
                .flat_map(|l| l.spans.iter())
                .any(|sp| sp.style.bg == Some(bg_surface())),
            "inspector body must reuse main bg_surface cards: {text}"
        );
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

    #[test]
    fn inspector_omits_top_header_starts_at_latest_and_shows_model() {
        let mut turns = Vec::new();
        for i in 0..8 {
            turns.push(crate::commands::chat::render::TurnRecord {
                user_query: format!("Step {i}"),
                reasoning: None,
                tools: Vec::new(),
                tool_items: Vec::new(),
                duration: std::time::Duration::from_secs(1),
                reply: format!("Reply {i}"),
                command_output: false,
                stats: None,
            });
        }
        let entry = SubagentUiEntry {
            id: "sub_model_1".to_string(),
            agent: "Explore".to_string(),
            title: "Long run".to_string(),
            status: "running".to_string(),
            activity: "reading".to_string(),
            elapsed_secs: 12,
            model: "opencode-free/muse-ember-1.1-free".to_string(),
            turns,
            log_tail: Vec::new(),
        };
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let mut scroll = usize::MAX;
        terminal
            .draw(|f| {
                let area = f.area();
                let _ = render_subagent_inspector_full_tui(
                    f,
                    area,
                    std::slice::from_ref(&entry),
                    &[],
                    0,
                    &mut scroll,
                    0,
                    &mut crate::commands::chat::tui::state::SubagentInspectorCache::default(),
                    0,
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut screen = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                screen.push_str(buf[(x, y)].symbol());
            }
            screen.push('\n');
        }
        // Top header removed: no `ID:` / `Activity:` / `Tab: 1 of` banner.
        assert!(!screen.contains("ID: sub_model_1"), "{screen}");
        assert!(!screen.contains("Activity: reading"), "{screen}");
        // Starts at latest (bottom): Reply 7 is visible, Step 0 is scrolled past.
        assert!(screen.contains("Reply 7"), "{screen}");
        assert!(!screen.contains("Step 0"), "{screen}");
        // Model is displayed transparently.
        assert!(
            screen.contains("opencode-free/muse-ember-1.1-free"),
            "{screen}"
        );
    }
}

