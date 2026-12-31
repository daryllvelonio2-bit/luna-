//! Pure `ratatui` renderer for the full-screen TUI Settings screen.
//! Supports rounded cards, tag pills, preview cards, inline dropdowns, toggle
//! switches, inline model search bar, and collapsible provider model headers.

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::registry::{build_page, NAV_GROUPS};
use super::{
    PreviewCardOption, PreviewStyleKind, SettingsFocus, SettingsHitBox, SettingsHitTarget,
    SettingsPalette, SettingsRowDef, SettingsRowKind, SettingsSection, SettingsState,
};

const NAV_WIDTH: u16 = 24;
const COLUMN_GAP: u16 = 5;
const MAX_SHELL_WIDTH: u16 = 118;

pub(crate) fn render_settings_screen(
    frame: &mut Frame,
    area: Rect,
    state: &mut SettingsState,
    hit_boxes: &mut Vec<SettingsHitBox>,
) {
    hit_boxes.clear();
    let pal = SettingsPalette::active();

    frame.render_widget(
        Block::default().style(Style::default().bg(pal.canvas)),
        area,
    );

    if area.width < 46 || area.height < 10 {
        let msg = "Resize terminal wider to view Settings (Esc to close)";
        let x = area.x + area.width.saturating_sub(msg.len() as u16) / 2;
        let y = area.y + area.height / 2;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                msg,
                Style::default().fg(pal.desc).bg(pal.canvas),
            ))),
            Rect::new(x, y, area.width.min(msg.len() as u16), 1),
        );
        return;
    }

    let shell_w = area.width.saturating_sub(4).min(MAX_SHELL_WIDTH);
    let shell_x = area.x + (area.width.saturating_sub(shell_w)) / 2;
    let top_pad: u16 = if area.height >= 26 { 2 } else { 1 };
    let shell_y = area.y + top_pad;
    let shell_h = area.height.saturating_sub(top_pad + 1).max(6);

    let compact = shell_w < 74;
    let nav_w = if compact { shell_w.min(20) } else { NAV_WIDTH };
    let gap = if compact { 2 } else { COLUMN_GAP };
    let nav_rect = Rect::new(shell_x, shell_y, nav_w, shell_h);
    let main_x = shell_x + nav_w + gap;
    let main_w = shell_w.saturating_sub(nav_w + gap).max(20);
    let main_rect = Rect::new(main_x, shell_y, main_w, shell_h);

    render_nav_rail(frame, nav_rect, state, &pal, hit_boxes);
    render_main_pane(frame, main_rect, state, &pal, hit_boxes);
}

fn render_nav_rail(
    frame: &mut Frame,
    rect: Rect,
    state: &SettingsState,
    pal: &SettingsPalette,
    hit_boxes: &mut Vec<SettingsHitBox>,
) {
    let mut y = rect.y;

    if y < rect.bottom() {
        let back_rect = Rect::new(rect.x, y, rect.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                pad_or_clip(" ← Back to app", rect.width as usize),
                Style::default().fg(pal.nav_fg).bg(pal.canvas),
            ))),
            back_rect,
        );
        hit_boxes.push(SettingsHitBox {
            rect: back_rect,
            target: SettingsHitTarget::Close,
        });
        y += 2;
    }

    if y < rect.bottom() {
        let search_rect = Rect::new(rect.x, y, rect.width, 1);
        let search_focused = state.focus == SettingsFocus::Search;
        let bg = if search_focused {
            pal.row_focus
        } else {
            pal.canvas
        };
        let label = if state.query.is_empty() {
            " ⌕  Search".to_string()
        } else {
            format!(" ⌕  {}", state.query)
        };
        let fg = if state.query.is_empty() && !search_focused {
            pal.dim
        } else {
            pal.text
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                pad_or_clip(&label, rect.width as usize),
                Style::default().fg(fg).bg(bg),
            ))),
            search_rect,
        );
        if search_focused && state.section != SettingsSection::Models {
            let cursor_x = (search_rect.x + 4 + state.query.width() as u16)
                .min(search_rect.right().saturating_sub(1));
            frame.set_cursor_position((cursor_x, search_rect.y));
        }
        hit_boxes.push(SettingsHitBox {
            rect: search_rect,
            target: SettingsHitTarget::Search,
        });
        y += 2;
    }

    let nav_focused = state.focus == SettingsFocus::Nav;
    for (g_idx, group) in NAV_GROUPS.iter().enumerate() {
        if g_idx > 0 {
            y += 1;
        }
        for &sec in *group {
            if y >= rect.bottom() {
                return;
            }
            let row_rect = Rect::new(rect.x, y, rect.width, 1);
            let active = (state.query.trim().is_empty()
                || state.section == SettingsSection::Models)
                && state.section == sec;
            let (bg, fg, bold) = if active {
                (pal.nav_active, pal.nav_active_fg, true)
            } else {
                (pal.canvas, pal.nav_fg, false)
            };
            let mut style = Style::default().fg(fg).bg(bg);
            if bold || (active && nav_focused) {
                style = style.add_modifier(Modifier::BOLD);
            }
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    pad_or_clip(
                        &format!(" {}  {}", sec.icon(), sec.title()),
                        rect.width as usize,
                    ),
                    style,
                ))),
                row_rect,
            );
            hit_boxes.push(SettingsHitBox {
                rect: row_rect,
                target: SettingsHitTarget::Nav(sec),
            });
            y += 1;
        }
    }
}

fn render_main_pane(
    frame: &mut Frame,
    rect: Rect,
    state: &mut SettingsState,
    pal: &SettingsPalette,
    hit_boxes: &mut Vec<SettingsHitBox>,
) {
    let page = build_page(
        state.section,
        &state.snapshot,
        &state.query,
        &state.expanded_providers,
    );
    let mut y = rect.y;

    // Header
    if y < rect.bottom() {
        let title_style = Style::default()
            .fg(pal.text)
            .bg(pal.canvas)
            .add_modifier(Modifier::BOLD);
        if let Some(ref link) = page.right_link {
            let link_w = link.width() as u16;
            let left_w = rect.width.saturating_sub(link_w + 2);
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    pad_or_clip(&page.title, left_w as usize),
                    title_style,
                ))),
                Rect::new(rect.x, y, left_w, 1),
            );
            let link_rect = Rect::new(rect.right().saturating_sub(link_w), y, link_w, 1);
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    link.clone(),
                    Style::default()
                        .fg(pal.nav_fg)
                        .bg(pal.canvas)
                        .add_modifier(Modifier::UNDERLINED),
                ))),
                link_rect,
            );
            hit_boxes.push(SettingsHitBox {
                rect: link_rect,
                target: SettingsHitTarget::RightLink,
            });
        } else {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    pad_or_clip(&page.title, rect.width as usize),
                    title_style,
                ))),
                Rect::new(rect.x, y, rect.width, 1),
            );
        }
        y += 1;
    }

    // Subtitle
    if y < rect.bottom() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                pad_or_clip(&page.subtitle, rect.width as usize),
                Style::default().fg(pal.desc).bg(pal.canvas),
            ))),
            Rect::new(rect.x, y, rect.width, 1),
        );
        y += 2;
    }

    // Inline rounded search bar (for `Settings → Models`, matching reference screenshot)
    if page.show_inline_search && y + 3 < rect.bottom() {
        let s_rect = Rect::new(rect.x, y, rect.width, 3);
        let focused = state.focus == SettingsFocus::Search;
        let b_color = if focused { pal.accent_blue } else { pal.border };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(b_color).bg(pal.card))
            .style(Style::default().bg(pal.card));
        frame.render_widget(block, s_rect);
        let inner_w = s_rect.width.saturating_sub(4) as usize;
        let text = if state.query.is_empty() {
            "⌕  Search models".to_string()
        } else {
            format!("⌕  {}", state.query)
        };
        let fg = if state.query.is_empty() && !focused {
            pal.dim
        } else {
            pal.text
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                pad_or_clip(&text, inner_w),
                Style::default().fg(fg).bg(pal.card),
            ))),
            Rect::new(s_rect.x + 2, s_rect.y + 1, inner_w as u16, 1),
        );
        if focused {
            let cx =
                (s_rect.x + 5 + state.query.width() as u16).min(s_rect.right().saturating_sub(2));
            frame.set_cursor_position((cx, s_rect.y + 1));
        }
        hit_boxes.push(SettingsHitBox {
            rect: s_rect,
            target: SettingsHitTarget::Search,
        });
        y += 4;
    }

    // Footer hint strip
    let footer_h = 1u16;
    let body_bottom = rect.bottom().saturating_sub(footer_h + 1);
    if rect.height >= 8 {
        let hint = match state.focus {
            SettingsFocus::Nav => "↑↓ section  ·  →/Enter edit  ·  / search  ·  Esc back",
            SettingsFocus::Search => "Type to filter  ·  ↓ results  ·  Esc clear",
            SettingsFocus::Content => {
                "↑↓ row  ·  ←→ cycle  ·  Enter/Space apply  ·  ← nav  ·  Esc back"
            }
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                pad_or_clip(hint, rect.width as usize),
                Style::default().fg(pal.dim).bg(pal.canvas),
            ))),
            Rect::new(rect.x, rect.bottom().saturating_sub(1), rect.width, 1),
        );
    }

    if page.cards.is_empty() {
        if y < body_bottom {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "No settings match your search.",
                    Style::default().fg(pal.desc).bg(pal.canvas),
                ))),
                Rect::new(rect.x, y, rect.width, 1),
            );
        }
        return;
    }

    // Measure virtual height & keep focused row scrolled into view.
    let inner_w = rect.width.saturating_sub(4).max(16) as usize;
    let view_h = body_bottom.saturating_sub(y) as usize;
    let mut selected_span: Option<(usize, usize)> = None;
    let mut measure_y = 0usize;
    let mut measure_idx = 0usize;
    for card in &page.cards {
        if card.rows.len() == 1 && card.rows[0].standalone {
            if measure_idx == state.selected_row {
                selected_span = Some((measure_y, measure_y + 1));
            }
            measure_y += 2; // 1 line header + 1 line gap
            measure_idx += 1;
            continue;
        }
        if card.heading.is_some() {
            measure_y += 2;
        }
        measure_y += 1; // top border
        for (ri, row) in card.rows.iter().enumerate() {
            let rh = row_height(row);
            if measure_idx == state.selected_row {
                selected_span = Some((measure_y, measure_y + rh));
            }
            measure_y += rh;
            if ri + 1 < card.rows.len() {
                measure_y += 1;
            }
            measure_idx += 1;
        }
        measure_y += 2; // bottom border + spacing
    }
    let max_scroll = measure_y.saturating_sub(view_h);
    if state.focus == SettingsFocus::Content {
        if let Some((sy, ey)) = selected_span {
            if sy < state.scroll {
                state.scroll = sy;
            } else if ey > state.scroll + view_h {
                state.scroll = ey.saturating_sub(view_h);
            }
        }
    }
    state.scroll = state.scroll.min(max_scroll);
    let scroll = state.scroll;

    let mut flat_row_index = 0usize;
    let mut virtual_y = 0usize;

    for card in &page.cards {
        // Standalone collapsible header row (`›  ◆ Antigravity CLI      ⋯`)
        if card.rows.len() == 1 && card.rows[0].standalone {
            let row = &card.rows[0];
            if virtual_y >= scroll {
                let sy = y + (virtual_y - scroll) as u16;
                if sy < body_bottom {
                    let is_focused = state.focus == SettingsFocus::Content
                        && flat_row_index == state.selected_row;
                    let row_bg = if is_focused {
                        pal.row_focus
                    } else {
                        pal.canvas
                    };
                    let h_rect = Rect::new(rect.x, sy, rect.width, 1);
                    render_group_header(frame, h_rect, row, row_bg, pal);
                    hit_boxes.push(SettingsHitBox {
                        rect: h_rect,
                        target: SettingsHitTarget::Row(flat_row_index),
                    });
                }
            }
            virtual_y += 2;
            flat_row_index += 1;
            continue;
        }

        if let Some(ref heading) = card.heading {
            if virtual_y >= scroll {
                let sy = y + (virtual_y - scroll) as u16;
                if sy < body_bottom {
                    frame.render_widget(
                        Paragraph::new(Line::from(Span::styled(
                            pad_or_clip(heading, rect.width as usize),
                            Style::default()
                                .fg(pal.text)
                                .bg(pal.canvas)
                                .add_modifier(Modifier::BOLD),
                        ))),
                        Rect::new(rect.x, sy, rect.width, 1),
                    );
                }
            }
            virtual_y += 2;
        }

        let card_top_v = virtual_y;
        let card_inner_h: usize = card
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| row_height(r) + usize::from(i + 1 < card.rows.len()))
            .sum();
        let card_bot_v = card_top_v + 1 + card_inner_h;

        let border_style = Style::default().fg(pal.border).bg(pal.card);
        if card_top_v >= scroll {
            let sy = y + (card_top_v - scroll) as u16;
            if sy < body_bottom {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        format!("╭{}╮", "─".repeat(rect.width.saturating_sub(2) as usize)),
                        border_style,
                    ))),
                    Rect::new(rect.x, sy, rect.width, 1),
                );
            }
        }
        virtual_y += 1;

        for (ri, row) in card.rows.iter().enumerate() {
            let rh = row_height(row);
            let is_focused =
                state.focus == SettingsFocus::Content && flat_row_index == state.selected_row;
            let row_bg = if is_focused { pal.row_focus } else { pal.card };

            if virtual_y + rh > scroll && virtual_y < scroll + view_h {
                let row_screen_top = y as isize + (virtual_y as isize - scroll as isize);
                let visible_top = (row_screen_top.max(y as isize)) as u16;
                let visible_bot = (row_screen_top + rh as isize).min(body_bottom as isize) as u16;
                if visible_bot > visible_top {
                    for sy in visible_top..visible_bot {
                        frame.render_widget(
                            Paragraph::new(Line::from(vec![
                                Span::styled("│", Style::default().fg(pal.border).bg(row_bg)),
                                Span::styled(
                                    " ".repeat(rect.width.saturating_sub(2) as usize),
                                    Style::default().bg(row_bg),
                                ),
                                Span::styled("│", Style::default().fg(pal.border).bg(row_bg)),
                            ])),
                            Rect::new(rect.x, sy, rect.width, 1),
                        );
                    }
                    hit_boxes.push(SettingsHitBox {
                        rect: Rect::new(
                            rect.x + 1,
                            visible_top,
                            rect.width.saturating_sub(2),
                            visible_bot - visible_top,
                        ),
                        target: SettingsHitTarget::Row(flat_row_index),
                    });

                    if row_screen_top >= y as isize
                        && row_screen_top + rh as isize <= body_bottom as isize
                    {
                        render_row_content(
                            frame,
                            Rect::new(rect.x + 2, row_screen_top as u16, inner_w as u16, rh as u16),
                            row,
                            row_bg,
                            pal,
                            flat_row_index,
                            hit_boxes,
                        );
                    }
                }
            }

            virtual_y += rh;
            if ri + 1 < card.rows.len() {
                if virtual_y >= scroll {
                    let sy = y + (virtual_y - scroll) as u16;
                    if sy < body_bottom {
                        frame.render_widget(
                            Paragraph::new(Line::from(vec![
                                Span::styled("│", Style::default().fg(pal.border).bg(pal.card)),
                                Span::styled(" ", Style::default().bg(pal.card)),
                                Span::styled(
                                    "─".repeat(rect.width.saturating_sub(4) as usize),
                                    Style::default().fg(pal.divider).bg(pal.card),
                                ),
                                Span::styled(" ", Style::default().bg(pal.card)),
                                Span::styled("│", Style::default().fg(pal.border).bg(pal.card)),
                            ])),
                            Rect::new(rect.x, sy, rect.width, 1),
                        );
                    }
                }
                virtual_y += 1;
            }
            flat_row_index += 1;
        }

        if card_bot_v >= scroll {
            let sy = y + (card_bot_v - scroll) as u16;
            if sy < body_bottom {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        format!("╰{}╯", "─".repeat(rect.width.saturating_sub(2) as usize)),
                        border_style,
                    ))),
                    Rect::new(rect.x, sy, rect.width, 1),
                );
            }
        }
        virtual_y += 2;
    }
}

fn render_group_header(
    frame: &mut Frame,
    rect: Rect,
    row: &SettingsRowDef,
    row_bg: Color,
    pal: &SettingsPalette,
) {
    let (icon, expanded, badge) = match &row.kind {
        SettingsRowKind::GroupHeader {
            icon,
            expanded,
            badge,
        } => (*icon, *expanded, badge.as_deref()),
        _ => ("", false, None),
    };
    let chevron = if expanded { "⌄" } else { "›" };
    let mut left_spans = vec![
        Span::styled(
            format!(" {chevron}  "),
            Style::default().fg(pal.dim).bg(row_bg),
        ),
        Span::styled(
            format!("{icon}  "),
            Style::default()
                .fg(if row.active {
                    pal.accent_blue
                } else {
                    pal.nav_fg
                })
                .bg(row_bg),
        ),
        Span::styled(
            row.title.clone(),
            Style::default()
                .fg(pal.text)
                .bg(row_bg)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(ref tag) = row.tag {
        left_spans.push(Span::styled("  ", Style::default().bg(row_bg)));
        left_spans.push(Span::styled(
            format!(" {tag} "),
            Style::default().fg(pal.tag_fg).bg(pal.tag_bg),
        ));
    }
    let right_text = match badge {
        Some(b) => format!("{b}   ⋯ "),
        None => "⋯ ".to_string(),
    };
    let right_w = right_text.width() as u16;
    let left_w = rect.width.saturating_sub(right_w + 1);
    frame.render_widget(
        Paragraph::new(Line::from(left_spans)).style(Style::default().bg(row_bg)),
        Rect::new(rect.x, rect.y, left_w, 1),
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            right_text,
            Style::default().fg(pal.dim).bg(row_bg),
        ))),
        Rect::new(rect.right().saturating_sub(right_w), rect.y, right_w, 1),
    );
}

fn row_height(row: &SettingsRowDef) -> usize {
    match row.kind {
        SettingsRowKind::PreviewCards(_) => 5,
        _ => 3,
    }
}

fn render_row_content(
    frame: &mut Frame,
    rect: Rect,
    row: &SettingsRowDef,
    row_bg: Color,
    pal: &SettingsPalette,
    row_index: usize,
    hit_boxes: &mut Vec<SettingsHitBox>,
) {
    let text_top = if rect.height >= 5 { rect.y + 1 } else { rect.y };

    let right_w: u16 = match &row.kind {
        SettingsRowKind::PreviewCards(opts) => {
            let card_w = 13u16;
            let gap = 1u16;
            (opts.len() as u16) * card_w + (opts.len().saturating_sub(1) as u16) * gap
        }
        SettingsRowKind::Select { value } => (value.width() as u16 + 3).min(rect.width / 2),
        SettingsRowKind::Toggle { badge, .. } => {
            let b_w = badge.as_deref().map(|b| b.width() as u16 + 2).unwrap_or(0);
            b_w + 6
        }
        SettingsRowKind::Action { label, .. } => (label.width() as u16 + 2).min(rect.width / 2),
        SettingsRowKind::Manage { value } => (value.width() as u16 + 7).min(rect.width / 2),
        SettingsRowKind::GroupHeader { .. } => 0,
        SettingsRowKind::Info { value } => (value.width() as u16 + 1).min(rect.width / 2),
    };

    let left_w = rect.width.saturating_sub(right_w + 3).max(8) as usize;

    // Title + optional inline tag pill (`[CLI · warm]`, `[API key]`, `[Recommended]`)
    let mut title_spans = vec![Span::styled(
        row.title.clone(),
        Style::default()
            .fg(pal.text)
            .bg(row_bg)
            .add_modifier(Modifier::BOLD),
    )];
    if let Some(ref tag) = row.tag {
        title_spans.push(Span::styled("  ", Style::default().bg(row_bg)));
        let tag_fg = if tag.contains("Warm") || tag == "Active" {
            pal.ok_fg
        } else {
            pal.tag_fg
        };
        title_spans.push(Span::styled(
            format!(" {tag} "),
            Style::default().fg(tag_fg).bg(pal.tag_bg),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(title_spans)).style(Style::default().bg(row_bg)),
        Rect::new(rect.x, text_top, left_w as u16, 1),
    );
    if !row.desc.is_empty() && text_top + 1 < rect.bottom() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                pad_or_clip(&row.desc, left_w),
                Style::default().fg(pal.desc).bg(row_bg),
            ))),
            Rect::new(rect.x, text_top + 1, left_w as u16, 1),
        );
    }

    let right_x = rect.right().saturating_sub(right_w);
    match &row.kind {
        SettingsRowKind::PreviewCards(opts) => {
            render_preview_cards(
                frame, right_x, rect.y, opts, row_bg, pal, row_index, hit_boxes,
            );
        }
        SettingsRowKind::Select { value } => {
            let cy = rect.y + 1;
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        value.clone(),
                        Style::default()
                            .fg(pal.text)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" ⌄", Style::default().fg(pal.dim).bg(row_bg)),
                ])),
                Rect::new(right_x, cy, right_w, 1),
            );
        }
        SettingsRowKind::Toggle { on, badge } => {
            let cy = rect.y + 1;
            let mut spans = Vec::new();
            if let Some(b) = badge {
                spans.push(Span::styled(
                    format!("{b}  "),
                    Style::default()
                        .fg(if *on { pal.desc } else { pal.dim })
                        .bg(row_bg),
                ));
            }
            if *on {
                spans.push(Span::styled("   ", Style::default().bg(pal.accent_blue)));
                spans.push(Span::styled(
                    "██",
                    Style::default().fg(pal.toggle_thumb).bg(pal.accent_blue),
                ));
            } else {
                spans.push(Span::styled(
                    "██",
                    Style::default().fg(pal.toggle_thumb).bg(pal.toggle_off),
                ));
                spans.push(Span::styled("   ", Style::default().bg(pal.toggle_off)));
            }
            frame.render_widget(
                Paragraph::new(Line::from(spans)),
                Rect::new(right_x, cy, right_w, 1),
            );
        }
        SettingsRowKind::Action { label, emphasize } => {
            let cy = rect.y + 1;
            let style = if *emphasize {
                Style::default()
                    .fg(Color::White)
                    .bg(pal.accent_blue)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(pal.text).bg(pal.btn_bg)
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(format!(" {label} "), style))),
                Rect::new(right_x, cy, right_w, 1),
            );
        }
        SettingsRowKind::Manage { value } => {
            let cy = rect.y + 1;
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(value.clone(), Style::default().fg(pal.text).bg(row_bg)),
                    Span::styled(" ⌄   ⋯", Style::default().fg(pal.dim).bg(row_bg)),
                ])),
                Rect::new(right_x, cy, right_w, 1),
            );
        }
        SettingsRowKind::GroupHeader { .. } => {}
        SettingsRowKind::Info { value } => {
            let cy = rect.y + 1;
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    value.clone(),
                    Style::default().fg(pal.desc).bg(row_bg),
                ))),
                Rect::new(right_x, cy, right_w, 1),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_preview_cards(
    frame: &mut Frame,
    start_x: u16,
    y: u16,
    opts: &[PreviewCardOption],
    row_bg: Color,
    pal: &SettingsPalette,
    row_index: usize,
    hit_boxes: &mut Vec<SettingsHitBox>,
) {
    let card_w = 13u16;
    let card_h = 4u16;
    for (idx, opt) in opts.iter().enumerate() {
        let cx = start_x + (idx as u16) * (card_w + 1);
        let card_rect = Rect::new(cx, y, card_w, card_h);
        let (mock_bg, mock_bar, mock_accent) = match opt.style_kind {
            PreviewStyleKind::ThemeDark => (
                Color::Rgb(20, 22, 28),
                Color::Rgb(58, 62, 76),
                Color::Rgb(92, 124, 248),
            ),
            PreviewStyleKind::ThemeLight => (
                Color::Rgb(236, 238, 242),
                Color::Rgb(176, 180, 192),
                Color::Rgb(79, 110, 247),
            ),
            PreviewStyleKind::ThemeTransparent => (
                pal.canvas,
                Color::Rgb(104, 108, 122),
                Color::Rgb(124, 148, 248),
            ),
            PreviewStyleKind::VariantDefault => (
                Color::Rgb(22, 23, 28),
                Color::Rgb(84, 88, 102),
                Color::Rgb(158, 166, 182),
            ),
            PreviewStyleKind::VariantColourful => (
                Color::Rgb(22, 23, 28),
                Color::Rgb(255, 116, 72),
                Color::Rgb(74, 214, 128),
            ),
        };
        let b_color = if opt.selected {
            pal.preview_border_active
        } else {
            pal.preview_border
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(b_color).bg(row_bg))
            .style(Style::default().bg(mock_bg));
        frame.render_widget(block, card_rect);

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("━━━", Style::default().fg(mock_accent).bg(mock_bg)),
                Span::styled(" ━━━━━", Style::default().fg(mock_bar).bg(mock_bg)),
            ])),
            Rect::new(cx + 2, y + 1, card_w.saturating_sub(4), 1),
        );

        let label_fg = if opt.selected { pal.text } else { pal.desc };
        let label = format!("{:^width$}", opt.label, width = (card_w - 2) as usize);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                label,
                Style::default().fg(label_fg).bg(mock_bg),
            ))),
            Rect::new(cx + 1, y + 2, card_w - 2, 1),
        );

        if opt.selected {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "◉",
                    Style::default()
                        .fg(pal.accent_blue)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD),
                ))),
                Rect::new(cx + card_w - 2, y, 1, 1),
            );
        }

        hit_boxes.push(SettingsHitBox {
            rect: card_rect,
            target: SettingsHitTarget::PreviewCard(row_index, opt.action.clone()),
        });
    }
}

fn pad_or_clip(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let w = text.width();
    if w == max_width {
        return text.to_string();
    }
    if w < max_width {
        return format!("{text}{}", " ".repeat(max_width - w));
    }
    let mut out = String::new();
    let mut cur = 0usize;
    let target = max_width.saturating_sub(1);
    for ch in text.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if cur + cw > target {
            break;
        }
        out.push(ch);
        cur += cw;
    }
    out.push('…');
    out
}
