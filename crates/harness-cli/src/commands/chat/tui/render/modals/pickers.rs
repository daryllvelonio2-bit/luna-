//! modals::pickers — Searchable list modals (palette, sessions, providers, models, selects, skills, MCP).

use super::super::*;
use super::*;

pub(super) fn render_modal(
    frame: &mut Frame,
    screen: Rect,
    st: &mut TuiState,
    info: &FooterInfo<'_>,
) {
    st.modal_rect = None;
    let spinner_tick = st.spinner_tick;
    match &mut st.modal {
        ActiveModal::None => {}
        ActiveModal::CommandPalette { query, selected } => {
            let items = filtered_palette_items(query);
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 44,
                    max_w: 72,
                    pref_min_h: 10,
                    max_h: 20,
                },
                "Commands",
                "esc",
            );

            let inner_w = inner.width as usize;
            let mut lines = Vec::new();
            lines.push(search_input_line(query, inner_w));
            let cur_x =
                (inner.x + 3 + query.width() as u16).min(inner.x + inner.width.saturating_sub(1));
            if inner.height > 0 {
                frame.set_cursor_position((cur_x, inner.y));
            }
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(border_subtle()).bg(bg_elevated()),
            )));

            let list_h = (inner.height as usize).saturating_sub(2).max(1);
            let sel = (*selected).min(items.len().saturating_sub(1));
            let scroll = sel.saturating_sub(list_h.saturating_sub(1));

            for (idx, item) in items.iter().enumerate().skip(scroll).take(list_h) {
                let is_sel = idx == sel;
                let bg = if is_sel { bg_selected() } else { bg_elevated() };
                let raw_right = if item.shortcut.is_empty() {
                    format!(" {} ", item.category)
                } else {
                    format!(" {} ", item.shortcut)
                };
                let max_right = (inner_w / 2).min(20);
                let right = if inner_w < 18 {
                    String::new()
                } else {
                    truncate_str(&raw_right, max_right)
                };
                let max_title = inner_w.saturating_sub(right.width() + 2);
                let left = format!(" {} ", truncate_str(&item.title, max_title));
                let pad = inner_w.saturating_sub(left.width() + right.width());
                lines.push(Line::from(vec![
                    Span::styled(
                        left,
                        Style::default()
                            .fg(text_primary())
                            .bg(bg)
                            .add_modifier(if is_sel {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            }),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(
                        right,
                        Style::default()
                            .fg(if is_sel { accent_coral() } else { text_muted() })
                            .bg(bg),
                    ),
                ]));
            }
            if items.is_empty() {
                lines.push(Line::from(Span::styled(
                    truncate_str(" No matching commands", inner_w),
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )));
            }
            if let Some(badge) = picker_range_badge(scroll, list_h, items.len(), inner_w) {
                lines.push(badge);
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::SessionPicker {
            query,
            sessions,
            selected,
        } => {
            let filtered = filtered_sessions(sessions, query);
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 48,
                    max_w: 76,
                    pref_min_h: 10,
                    max_h: 20,
                },
                "Sessions",
                "enter switch · esc",
            );

            let inner_w = inner.width as usize;
            let mut lines = Vec::new();
            lines.push(search_input_line(query, inner_w));
            let cur_x =
                (inner.x + 3 + query.width() as u16).min(inner.x + inner.width.saturating_sub(1));
            if inner.height > 0 {
                frame.set_cursor_position((cur_x, inner.y));
            }
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(border_subtle()).bg(bg_elevated()),
            )));

            let list_h = (inner.height as usize).saturating_sub(2).max(1);
            let sel = (*selected).min(filtered.len().saturating_sub(1));
            let scroll = sel.saturating_sub(list_h.saturating_sub(1));

            let colourful = crate::commands::chat::tui::theme::active_variant()
                == harness_core::ThemeVariant::Colourful;
            // Comet centre for the selected row's sweep (Colourful only):
            // ping-pongs across the full inner width on the spinner tick, so
            // the highlight visibly travels instead of sitting flat. The main
            // loop only advances the tick for this modal under Colourful.
            let sweep_centre = if inner_w > 0 {
                ping_pong(spinner_tick / 2, inner_w.saturating_sub(1))
            } else {
                0
            };

            for (idx, sess) in filtered.iter().enumerate().skip(scroll).take(list_h) {
                let is_sel = idx == sel;
                let bg = if is_sel { bg_selected() } else { bg_elevated() };
                let is_cur = sess.id == info.session_id;
                let marker = if is_cur { "●" } else { " " };
                let label = if !sess.name.is_empty() {
                    sess.name.clone()
                } else if !sess.title.is_empty() {
                    sess.title.clone()
                } else {
                    "New session".to_string()
                };
                let raw_right = format!(
                    " {} msgs · {} ",
                    sess.message_count,
                    &sess.id[..sess.id.len().min(8)]
                );
                let right = if inner_w < 26 {
                    String::new()
                } else {
                    truncate_str(&raw_right, (inner_w / 2).min(24))
                };
                let max_name = inner_w.saturating_sub(right.width() + 4);
                let left = format!(" {marker} {}", truncate_str(&label, max_name));
                let pad = inner_w.saturating_sub(left.width() + right.width());
                if is_sel && colourful {
                    let fg = picker_selected_fg();
                    let mut spans: Vec<Span<'static>> = Vec::new();
                    // Per-cell sweep: walk the row text, painting the comet
                    // over the base highlight; merge adjacent equal-bgs.
                    let row_text = format!("{left}{}{right}", " ".repeat(pad));
                    let mut cells: Vec<(char, Color)> =
                        Vec::with_capacity(row_text.chars().count());
                    let mut col = 0usize;
                    for ch in row_text.chars() {
                        let dist = col.abs_diff(sweep_centre);
                        let cell_bg = if dist == 0 {
                            picker_sweep_color(0)
                        } else if dist == 1 {
                            picker_sweep_color(1)
                        } else if dist <= 3 {
                            picker_sweep_color(2)
                        } else {
                            picker_selected_bg()
                        };
                        cells.push((ch, cell_bg));
                        col += ch.width().unwrap_or(0);
                    }
                    let mut run_text = String::new();
                    let mut run_bg: Option<Color> = None;
                    for (ch, cell_bg) in cells {
                        if run_bg != Some(cell_bg) {
                            if let Some(b) = run_bg.take() {
                                spans.push(Span::styled(
                                    std::mem::take(&mut run_text),
                                    Style::default().fg(fg).bg(b),
                                ));
                            }
                            run_bg = Some(cell_bg);
                        }
                        run_text.push(ch);
                    }
                    if let Some(b) = run_bg {
                        spans.push(Span::styled(run_text, Style::default().fg(fg).bg(b)));
                    }
                    lines.push(Line::from(spans));
                } else {
                    lines.push(Line::from(vec![
                        Span::styled(
                            left,
                            Style::default()
                                .fg(if is_cur {
                                    accent_coral()
                                } else {
                                    text_primary()
                                })
                                .bg(bg),
                        ),
                        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                        Span::styled(right, Style::default().fg(text_muted()).bg(bg)),
                    ]));
                }
            }
            if filtered.is_empty() {
                lines.push(Line::from(Span::styled(
                    truncate_str(" No sessions match", inner_w),
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )));
            }
            if let Some(badge) = picker_range_badge(scroll, list_h, filtered.len(), inner_w) {
                lines.push(badge);
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::ProviderPicker {
            query,
            items,
            selected,
            ..
        } => {
            let filtered = filtered_providers(items, query);
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 50,
                    max_w: 78,
                    pref_min_h: 10,
                    max_h: 22,
                },
                "Select Provider",
                "enter models · esc",
            );

            let inner_w = inner.width as usize;
            let mut lines = Vec::new();
            lines.push(search_input_line(query, inner_w));
            let cur_x =
                (inner.x + 3 + query.width() as u16).min(inner.x + inner.width.saturating_sub(1));
            if inner.height > 0 {
                frame.set_cursor_position((cur_x, inner.y));
            }
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(border_subtle()).bg(bg_elevated()),
            )));

            let list_h = (inner.height as usize).saturating_sub(2).max(1);
            let sel = (*selected).min(filtered.len().saturating_sub(1));
            let scroll = sel.saturating_sub(list_h.saturating_sub(1));

            for (idx, item) in filtered.iter().enumerate().skip(scroll).take(list_h) {
                let is_sel = idx == sel;
                let bg = if is_sel { bg_selected() } else { bg_elevated() };
                let marker = if item.is_current { "●" } else { " " };
                let right = if item.tag.is_empty() {
                    format!(" {} ", item.id)
                } else {
                    format!(" {} · {} ", item.id, item.tag)
                };
                let right_disp = if inner_w < 24 {
                    String::new()
                } else {
                    truncate_str(&right, (inner_w / 2).min(24))
                };
                let max_name = inner_w.saturating_sub(right_disp.width() + 4);
                let left = format!(" {marker} {}", truncate_str(&item.display_name, max_name));
                let pad = inner_w.saturating_sub(left.width() + right_disp.width());
                lines.push(Line::from(vec![
                    Span::styled(
                        left,
                        Style::default()
                            .fg(if item.is_current {
                                accent_coral()
                            } else {
                                text_primary()
                            })
                            .bg(bg),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(right_disp, Style::default().fg(text_muted()).bg(bg)),
                ]));
            }
            if filtered.is_empty() {
                let loading = st.picker_loading.is_some();
                let (msg, fg) = if loading {
                    (
                        format!(
                            " {} Loading providers…",
                            crate::commands::chat::tui::appearance::spinner_frame(st.spinner_tick)
                        ),
                        accent_coral(),
                    )
                } else {
                    (" No providers match".to_string(), text_muted())
                };
                lines.push(Line::from(Span::styled(
                    truncate_str(&msg, inner_w),
                    Style::default().fg(fg).bg(bg_elevated()),
                )));
            }
            if let Some(badge) = picker_range_badge(scroll, list_h, filtered.len(), inner_w) {
                lines.push(badge);
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::ModelPicker {
            provider,
            provider_display,
            query,
            items,
            selected,
            ..
        } => {
            let filtered = filtered_models(items, query);
            let title = format!("Models · {provider_display}");
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 50,
                    max_w: 78,
                    pref_min_h: 10,
                    max_h: 22,
                },
                &title,
                "enter select · ← providers · esc",
            );

            let inner_w = inner.width as usize;
            let mut lines = Vec::new();
            lines.push(search_input_line(query, inner_w));
            let cur_x =
                (inner.x + 3 + query.width() as u16).min(inner.x + inner.width.saturating_sub(1));
            if inner.height > 0 {
                frame.set_cursor_position((cur_x, inner.y));
            }
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(border_subtle()).bg(bg_elevated()),
            )));

            let list_h = (inner.height as usize).saturating_sub(2).max(1);
            let sel = (*selected).min(filtered.len().saturating_sub(1));
            let scroll = sel.saturating_sub(list_h.saturating_sub(1));

            for (idx, item) in filtered.iter().enumerate().skip(scroll).take(list_h) {
                let is_sel = idx == sel;
                let bg = if is_sel { bg_selected() } else { bg_elevated() };
                let marker = if item.is_current { "●" } else { " " };
                let right = if item.model != item.display_name {
                    format!(" {} ", item.model)
                } else {
                    String::new()
                };
                let right_disp = if right.is_empty() || inner_w < 26 {
                    String::new()
                } else {
                    truncate_str(&right, (inner_w / 2).min(28))
                };
                let max_name = inner_w.saturating_sub(right_disp.width() + 4);
                let left = format!(" {marker} {}", truncate_str(&item.display_name, max_name));
                let pad = inner_w.saturating_sub(left.width() + right_disp.width());
                lines.push(Line::from(vec![
                    Span::styled(
                        left,
                        Style::default()
                            .fg(if item.is_current {
                                accent_coral()
                            } else {
                                text_primary()
                            })
                            .bg(bg),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(right_disp, Style::default().fg(text_muted()).bg(bg)),
                ]));
            }
            if filtered.is_empty() {
                let (msg, fg) = if st
                    .picker_loading
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(provider))
                {
                    (
                        format!(
                            " {} Loading models…",
                            crate::commands::chat::tui::appearance::spinner_frame(st.spinner_tick)
                        ),
                        accent_coral(),
                    )
                } else {
                    (" No models match".to_string(), text_muted())
                };
                lines.push(Line::from(Span::styled(
                    truncate_str(&msg, inner_w),
                    Style::default().fg(fg).bg(bg_elevated()),
                )));
            }
            if let Some(badge) = picker_range_badge(scroll, list_h, filtered.len(), inner_w) {
                lines.push(badge);
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::SelectModal {
            title,
            items,
            selected,
            action,
        } => {
            let desired_h = (items.len() as u16).saturating_add(2).clamp(6, 20);
            let (w, h) = responsive_modal_size(screen, 6, 4, 46, 76, 6, desired_h);
            let rect = centered_rect(screen, w, h);
            st.modal_rect = Some(rect);
            let hint = if matches!(
                action,
                crate::commands::chat::tui::state::SelectAction::SettingsMain
            ) {
                "↑/↓ · space toggle · enter · esc"
            } else if matches!(
                action,
                crate::commands::chat::tui::state::SelectAction::SettingsVoice
                    | crate::commands::chat::tui::state::SelectAction::SettingsVoiceList
            ) {
                "↑/↓ · enter · backspace back · esc"
            } else {
                "↑/↓ · enter · esc"
            };
            let inner = draw_modal_frame(frame, rect, title, hint);
            let list_h = (inner.height as usize).max(1);
            let sel = (*selected).min(items.len().saturating_sub(1));
            let scroll = sel.saturating_sub(list_h.saturating_sub(1));
            let mut lines: Vec<Line<'static>> = if items.is_empty() {
                vec![Line::from(Span::styled(
                    truncate_str("  No items", (inner.width as usize).saturating_sub(1)),
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                ))]
            } else {
                items
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(list_h)
                    .map(|(idx, item)| {
                        let is_sel = idx == sel;
                        let bg = if is_sel { bg_selected() } else { bg_elevated() };
                        let prefix = if is_sel { " ▸ " } else { "   " };
                        let text = format!(
                            "{prefix}{}",
                            truncate_str(item, (inner.width as usize).saturating_sub(3))
                        );
                        let pad = (inner.width as usize).saturating_sub(text.width());
                        Line::from(vec![
                            Span::styled(
                                text,
                                Style::default()
                                    .fg(if is_sel {
                                        accent_coral()
                                    } else {
                                        text_primary()
                                    })
                                    .bg(bg),
                            ),
                            Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                        ])
                    })
                    .collect()
            };
            if let Some(badge) =
                picker_range_badge(scroll, list_h, items.len(), inner.width as usize)
            {
                lines.push(badge);
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::ThinkingPicker { current, selected } => {
            let options = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 34,
                    max_w: 44,
                    pref_min_h: 9,
                    max_h: 11,
                },
                "Thinking Level",
                "enter · esc",
            );
            let cur_str = current
                .map(|e| e.to_string())
                .unwrap_or_else(|| "off".to_string());
            let list_h = (inner.height as usize).max(1);
            let sel = (*selected).min(options.len().saturating_sub(1));
            let scroll = sel.saturating_sub(list_h.saturating_sub(1));
            let mut lines: Vec<Line<'static>> = options
                .iter()
                .enumerate()
                .skip(scroll)
                .take(list_h)
                .map(|(idx, opt)| {
                    let is_sel = idx == sel;
                    let is_cur = *opt == cur_str;
                    let bg = if is_sel { bg_selected() } else { bg_elevated() };
                    let marker = if is_cur { "●" } else { " " };
                    let text = truncate_str(&format!(" {marker} {opt}"), inner.width as usize);
                    let pad = (inner.width as usize).saturating_sub(text.width());
                    Line::from(vec![
                        Span::styled(
                            text,
                            Style::default()
                                .fg(if is_cur {
                                    accent_coral()
                                } else {
                                    text_primary()
                                })
                                .bg(bg),
                        ),
                        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    ])
                })
                .collect();
            if let Some(badge) =
                picker_range_badge(scroll, list_h, options.len(), inner.width as usize)
            {
                lines.push(badge);
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::SkillsList { entries, selected } => {
            let (w, h) = responsive_modal_size(screen, 4, 2, 54, 88, 12, 24);
            let rect = centered_rect(screen, w, h);
            st.modal_rect = Some(rect);
            let inner =
                draw_modal_frame(frame, rect, "Skills list", "↑/↓ move · space toggle · esc");
            let inner_w = inner.width as usize;
            let name_w = entries
                .iter()
                .map(|e| e.name.len())
                .max()
                .unwrap_or(0)
                .clamp(8, 28);
            let mut lines: Vec<Line<'static>> = Vec::new();
            if entries.is_empty() {
                lines.push(Line::from(Span::styled(
                    truncate_str("  No skills found", inner_w),
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )));
            }
            // Window to the inner height
            let list_h = (inner.height as usize).max(1);
            let start = (*selected).saturating_sub(list_h.saturating_sub(1));
            for (idx, entry) in entries.iter().enumerate().skip(start).take(list_h) {
                let is_sel = idx == *selected;
                let prefix = if is_sel { " ▸ " } else { "   " };
                let row = format!(
                    "{prefix}{:<name_w$}   {}",
                    truncate_str(&entry.name, name_w),
                    entry.status_label(),
                    name_w = name_w
                );
                let style = if is_sel {
                    Style::default()
                        .fg(text_primary())
                        .bg(bg_approval_selected())
                } else {
                    Style::default().fg(text_muted()).bg(bg_elevated())
                };
                lines.push(Line::from(Span::styled(truncate_str(&row, inner_w), style)));
            }
            if let Some(badge) = picker_range_badge(start, list_h, entries.len(), inner_w) {
                lines.push(badge);
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::McpList { entries, selected } => {
            let (w, h) = responsive_modal_size(screen, 4, 2, 54, 88, 12, 24);
            let rect = centered_rect(screen, w, h);
            st.modal_rect = Some(rect);
            let inner = draw_modal_frame(
                frame,
                rect,
                "MCP list",
                "↑/↓ move · space toggle · esc close",
            );
            let inner_w = inner.width as usize;
            // The name column leaves room for the longest status so the statuses line up.
            let status_w = "enabled for this session".len();
            let name_w = inner_w.saturating_sub(status_w + 6).max(8);
            let mut lines: Vec<Line<'static>> = Vec::new();
            if entries.is_empty() {
                lines.push(Line::from(Span::styled(
                    truncate_str(
                        "  no MCP servers configured — add an `mcp.servers` block to the config",
                        inner_w,
                    ),
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )));
            }
            // Window like every other list: without this the selection
            // scrolls off-screen past ~22 rows and toggles act invisibly.
            let list_h = (inner.height as usize).max(1);
            let start = (*selected).saturating_sub(list_h.saturating_sub(1));
            for (idx, entry) in entries.iter().enumerate().skip(start).take(list_h) {
                let is_sel = idx == *selected;
                let prefix = if is_sel { " ▸ " } else { "   " };
                let fg = if entry.session {
                    yellow_warn()
                } else if entry.global {
                    green_ok()
                } else {
                    text_muted()
                };
                let mut style = Style::default().fg(fg).bg(bg_elevated());
                if is_sel {
                    style = style.add_modifier(Modifier::BOLD);
                }
                let name = truncate_str(&entry.name, name_w);
                let row = format!(
                    "{prefix}{name:<name_w$}  {}",
                    entry.status_label(),
                    name_w = name_w
                );
                lines.push(Line::from(Span::styled(truncate_str(&row, inner_w), style)));
            }
            if let Some(badge) = picker_range_badge(start, list_h, entries.len(), inner_w) {
                lines.push(badge);
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        _ => {}
    }
}
