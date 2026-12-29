//! modals::frame — Canonical modal frame: sizing, centering, borders, search row, and the update popup lines.

use super::super::*;

/// Canonical modal sizing: one place that turns a sizing request into the
/// centered rect every modal records in `TuiState::modal_rect`.
pub(crate) struct ModalSize {
    pub margin_x: u16,
    pub margin_y: u16,
    pub pref_min_w: u16,
    pub max_w: u16,
    pub pref_min_h: u16,
    pub max_h: u16,
}

/// The shared sizing most modals use (comfortable margins, capped growth).
pub(crate) const STANDARD_MODAL_SIZE: ModalSize = ModalSize {
    margin_x: 6,
    margin_y: 4,
    pref_min_w: 46,
    max_w: 76,
    pref_min_h: 10,
    max_h: 20,
};

impl ModalSize {
    pub(crate) fn resolve(self, screen: Rect) -> (u16, u16) {
        responsive_modal_size(
            screen,
            self.margin_x,
            self.margin_y,
            self.pref_min_w,
            self.max_w,
            self.pref_min_h,
            self.max_h,
        )
    }

    /// Centered outer rect for `screen`, recorded by the caller as the modal rect.
    pub(crate) fn rect(self, screen: Rect) -> Rect {
        let (w, h) = self.resolve(screen);
        centered_rect(screen, w, h)
    }
}

/// Open a standard modal: size + center + record `st.modal_rect` + draw the
/// canonical frame, returning the inner rect. This is the single entry point
/// picker/confirm/text-style modals use; approval keeps its thick frame via
/// [`open_approval_modal`], and dynamic-height modals keep their measured
/// sizing via [`ModalSize::rect`] with their own `max_h`.
pub(crate) fn open_modal_frame(
    frame: &mut Frame,
    screen: Rect,
    modal_rect: &mut Option<Rect>,
    size: ModalSize,
    title: &str,
    hint: &str,
) -> Rect {
    let rect = size.rect(screen);
    *modal_rect = Some(rect);
    draw_modal_frame(frame, rect, title, hint)
}

/// Approval variant of [`open_modal_frame`] (thick warning frame).
pub(crate) fn open_approval_modal(
    frame: &mut Frame,
    modal_rect: &mut Option<Rect>,
    rect: Rect,
    hint: &str,
) -> Rect {
    *modal_rect = Some(rect);
    draw_approval_frame(frame, rect, hint)
}

pub(crate) const UPDATE_CHOICES: [&str; 2] = ["Update now", "Update later"];

/// Build the popup body lines: version summary, an expandable release-notes
/// block, then the two choices. Pure over `(status, expanded, selected)` so the
/// layout is testable without a terminal.
pub(crate) fn update_popup_lines(
    status: &crate::commands::update::UpdateStatus,
    expanded: bool,
    selected: usize,
    inner_w: usize,
) -> Vec<Line<'static>> {
    let sel = selected.min(UPDATE_CHOICES.len() - 1);
    let mut lines: Vec<Line<'static>> = Vec::new();

    let summary = format!("{} → {}", status.current_label(), status.latest_label());
    lines.push(Line::from(vec![
        Span::styled(" ", Style::default().bg(bg_elevated())),
        Span::styled(
            "A newer version of Luna is available",
            Style::default().fg(text_muted()).bg(bg_elevated()),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled(" ", Style::default().bg(bg_elevated())),
        Span::styled(
            truncate_str(&summary, inner_w.saturating_sub(2)),
            Style::default()
                .fg(text_primary())
                .bg(bg_elevated())
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    let notes = status.release_notes.trim();
    if !notes.is_empty() {
        let marker = if expanded { "▾" } else { "▸" };
        let toggle = format!(" {marker} View details");
        let toggle_w = toggle.width() + 1;
        let hint = " space / enter to expand ";
        let url_part = if expanded && !status.release_url.is_empty() {
            format!(" · {}", status.release_url)
        } else {
            String::new()
        };
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled(
                toggle,
                Style::default()
                    .fg(cyan_link())
                    .bg(bg_elevated())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                truncate_str(
                    &format!("{hint}{url_part}"),
                    inner_w.saturating_sub(toggle_w + 1),
                ),
                Style::default().fg(text_dim()).bg(bg_elevated()),
            ),
        ]));
        if expanded {
            let body_w = inner_w.saturating_sub(4).max(8);
            for raw in notes.lines() {
                let line = raw.trim_end();
                if line.is_empty() {
                    lines.push(Line::default());
                    continue;
                }
                for wrapped in wrap_plain_text(line, body_w) {
                    lines.push(Line::from(Span::styled(
                        format!("   {wrapped}"),
                        Style::default().fg(text_primary()).bg(bg_elevated()),
                    )));
                }
            }
        }
    } else if !status.release_url.is_empty() {
        lines.push(Line::from(Span::styled(
            truncate_str(&format!(" {}", status.release_url), inner_w),
            Style::default().fg(text_dim()).bg(bg_elevated()),
        )));
    }

    lines.push(Line::default());
    for (idx, choice) in UPDATE_CHOICES.iter().enumerate() {
        let is_sel = idx == sel;
        let bg = if is_sel { bg_selected() } else { bg_elevated() };
        let prefix = if is_sel { " ▸ " } else { "   " };
        let text = format!("{prefix}{choice}");
        let pad = inner_w.saturating_sub(text.width());
        lines.push(Line::from(vec![
            Span::styled(
                text,
                Style::default()
                    .fg(if is_sel {
                        accent_coral()
                    } else {
                        text_primary()
                    })
                    .bg(bg)
                    .add_modifier(if is_sel {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
            Span::styled(" ".repeat(pad), Style::default().bg(bg)),
        ]));
    }
    lines
}

/// Right-aligned `start-end/total` scroll badge for windowed picker lists,
/// appended as a dim footer line only when the list actually scrolls.
pub(crate) fn picker_range_badge(
    scroll: usize,
    visible: usize,
    total: usize,
    inner_w: usize,
) -> Option<Line<'static>> {
    if total <= visible || total == 0 {
        return None;
    }
    let end = (scroll + visible).min(total);
    let text = format!("{}-{} / {}", scroll + 1, end, total);
    Some(Line::from(Span::styled(
        truncate_str(
            &format!(
                "{}{}",
                " ".repeat(inner_w.saturating_sub(text.width())),
                text
            ),
            inner_w,
        ),
        Style::default().fg(text_dim()).bg(bg_elevated()),
    )))
}

/// One selectable list row in the canonical modal style: padded label on the
/// left, right-aligned muted status on the right, `bg_selected` wash when
/// selected. Shared by the command palette, session picker, and the
/// background-work drawer so every list surface looks identical. The drawer
/// passes a wider right cap than the modal default: its statuses
/// (`Failed: to spawn: oom`, `Error: no child processes`) carry detail the
/// 20-cell modal budget would ellipsize.
pub(crate) fn modal_list_row_capped(
    left: &str,
    right: &str,
    selected: bool,
    width: usize,
    max_right: usize,
) -> Line<'static> {
    let bg = if selected {
        bg_selected()
    } else {
        bg_elevated()
    };
    let raw_right = format!(" {right} ");
    let right_disp = if width < 18 {
        String::new()
    } else {
        truncate_str(&raw_right, max_right)
    };
    let max_left = width.saturating_sub(right_disp.width() + 2);
    let left_disp = format!(" {} ", truncate_str(left, max_left));
    let pad = width.saturating_sub(left_disp.width() + right_disp.width());
    Line::from(vec![
        Span::styled(
            left_disp,
            Style::default()
                .fg(text_primary())
                .bg(bg)
                .add_modifier(if selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
        Span::styled(
            right_disp,
            Style::default()
                .fg(if selected {
                    accent_coral()
                } else {
                    text_muted()
                })
                .bg(bg),
        ),
    ])
}

pub(crate) fn draw_modal_frame(frame: &mut Frame, rect: Rect, title: &str, hint: &str) -> Rect {
    frame.render_widget(Clear, rect);
    let border_text_w = rect.width.saturating_sub(4) as usize;
    let title_disp = truncate_str(title, border_text_w);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_subtle()).bg(bg_elevated()))
        .style(Style::default().bg(bg_elevated()))
        .title(Span::styled(
            format!(" {title_disp} "),
            Style::default()
                .fg(text_primary())
                .bg(bg_elevated())
                .add_modifier(Modifier::BOLD),
        ));
    if border_text_w >= 8 && !hint.is_empty() {
        let hint_disp = truncate_hint_preserving_keys(hint, border_text_w);
        block = block.title_bottom(
            Line::from(Span::styled(
                format!(" {hint_disp} "),
                Style::default().fg(text_muted()).bg(bg_elevated()),
            ))
            .right_aligned(),
        );
    }
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

/// Truncate a modal hint so trailing key affordances (`esc`, `ctrl+s`)
/// survive: if the full hint fits, keep it; else if it ends with a key
/// phrase, show head + `…` + that tail; otherwise plain cell truncation.
pub(super) fn truncate_hint_preserving_keys(hint: &str, max_cells: usize) -> String {
    if hint.width() <= max_cells {
        return hint.to_string();
    }
    for key in ["esc later", "ctrl+s", "esc"] {
        if let Some(pos) = hint.rfind(key) {
            let tail = &hint[pos..];
            let tail_w = tail.width();
            if tail_w + 1 < max_cells {
                let head_budget = max_cells - tail_w - 1;
                let head = truncate_str(&hint[..pos], head_budget + 1);
                let head = head.trim_end_matches('…');
                return format!("{head}…{tail}");
            }
        }
    }
    truncate_str(hint, max_cells)
}

pub(crate) fn draw_approval_frame(frame: &mut Frame, rect: Rect, hint: &str) -> Rect {
    frame.render_widget(Clear, rect);
    let border_text_w = rect.width.saturating_sub(4) as usize;
    let badge = " ⚠ APPROVAL REQUIRED ";
    let title_line = if border_text_w >= badge.width() + 20 {
        Line::from(vec![
            Span::styled(
                badge,
                Style::default()
                    .fg(bg_canvas())
                    .bg(yellow_warn())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " Approve Tool Call ",
                Style::default()
                    .fg(yellow_warn())
                    .bg(bg_approval())
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    } else {
        Line::from(Span::styled(
            truncate_str(badge, border_text_w),
            Style::default()
                .fg(bg_canvas())
                .bg(yellow_warn())
                .add_modifier(Modifier::BOLD),
        ))
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(yellow_warn()).bg(bg_approval()))
        .style(Style::default().bg(bg_approval()))
        .title(title_line);
    if border_text_w >= 8 && !hint.is_empty() {
        let hint_disp = truncate_str(hint, border_text_w);
        block = block.title_bottom(
            Line::from(Span::styled(
                format!(" {hint_disp} "),
                Style::default().fg(text_muted()).bg(bg_approval()),
            ))
            .right_aligned(),
        );
    }
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

pub(crate) fn search_input_line(query: &str, width: usize) -> Line<'static> {
    let prefix = " > ";
    let shown = if query.is_empty() { "Search..." } else { query };
    let color = if query.is_empty() {
        text_muted()
    } else {
        text_primary()
    };
    let pad = width.saturating_sub(prefix.width() + shown.width());
    Line::from(vec![
        Span::styled(
            prefix,
            Style::default().fg(accent_coral()).bg(bg_elevated()),
        ),
        Span::styled(
            shown.to_string(),
            Style::default().fg(color).bg(bg_elevated()),
        ),
        Span::styled(" ".repeat(pad), Style::default().bg(bg_elevated())),
    ])
}

/// Compute responsive `(width, height)` for a modal on `screen`.
/// Preserves `(margin_x, margin_y)` and caps at `(max_w, max_h)` on roomy screens,
/// then gracefully shrinks margins down to 2 (or 0 on ultra-tiny screens) as the
/// terminal gets smaller so popups stay legible and centered without overflowing.
pub(crate) fn responsive_modal_size(
    screen: Rect,
    margin_x: u16,
    margin_y: u16,
    pref_min_w: u16,
    max_w: u16,
    pref_min_h: u16,
    max_h: u16,
) -> (u16, u16) {
    let avail_w = if screen.width >= pref_min_w.saturating_add(margin_x) {
        screen.width.saturating_sub(margin_x)
    } else if screen.width > 12 {
        screen.width.saturating_sub(2)
    } else {
        screen.width
    };
    let avail_h = if screen.height >= pref_min_h.saturating_add(margin_y) {
        screen.height.saturating_sub(margin_y)
    } else if screen.height > 6 {
        screen.height.saturating_sub(2)
    } else {
        screen.height
    };
    let w = avail_w.min(max_w).max(screen.width.min(1));
    let h = avail_h.min(max_h).max(screen.height.min(1));
    (w, h)
}

pub(crate) fn centered_rect(area: Rect, w: u16, h: u16) -> Rect {
    let width = w.min(area.width);
    let height = h.min(area.height);
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}
