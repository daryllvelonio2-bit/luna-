//! modals::misc — Editors, confirm/text/guide, sudo, help, and update-available modals.

use super::super::*;
use super::*;

pub(super) fn render_modal(
    frame: &mut Frame,
    screen: Rect,
    st: &mut TuiState,
    _info: &FooterInfo<'_>,
) {
    st.modal_rect = None;
    let _spinner_tick = st.spinner_tick;
    match &mut st.modal {
        ActiveModal::InputModal {
            title,
            prompt,
            value,
            placeholder,
            secret,
            ..
        } => {
            let (w, max_h) = responsive_modal_size(screen, 6, 4, 46, 76, 7, 14);
            let inner_w = w.saturating_sub(2) as usize;
            let prompt_lines = wrap_plain_text(prompt, inner_w.saturating_sub(2).max(8));
            let desired_h = (prompt_lines.len() as u16)
                .saturating_add(4)
                .clamp(7, max_h);
            let rect = centered_rect(screen, w, desired_h.min(max_h));
            st.modal_rect = Some(rect);
            let inner = draw_modal_frame(frame, rect, title, "enter · esc");
            let actual_w = inner.width as usize;
            let actual_h = inner.height as usize;
            // Hint-only: an empty field shows the dimmed placeholder, and the first keystroke
            // replaces it. The value itself is never pre-filled.
            let showing_hint = value.is_empty() && placeholder.is_some();
            let masked = if *secret {
                "*".repeat(value.chars().count())
            } else if showing_hint {
                placeholder.clone().unwrap_or_default()
            } else {
                value.clone()
            };
            let avail_input = actual_w.saturating_sub(3);
            let mut shown = masked;
            if shown.width() > avail_input {
                let mut chars: Vec<char> = shown.chars().collect();
                while chars.iter().collect::<String>().width() > avail_input && !chars.is_empty() {
                    chars.remove(0);
                }
                shown = chars.into_iter().collect();
            }
            let max_prompt_rows = actual_h.saturating_sub(2).max(1);
            let mut lines: Vec<Line<'static>> = prompt_lines
                .into_iter()
                .take(max_prompt_rows)
                .map(|pl| {
                    Line::from(Span::styled(
                        format!(" {}", truncate_str(&pl, actual_w.saturating_sub(2))),
                        Style::default().fg(text_muted()).bg(bg_elevated()),
                    ))
                })
                .collect();
            if lines.len() + 2 <= actual_h {
                lines.push(Line::default());
            }
            // The hint reads as a placeholder: dim text with a dim caret, not the coral caret a
            // real (typed) value gets.
            let (field_color, caret) = if showing_hint {
                (text_muted(), " ")
            } else {
                (accent_coral(), "_")
            };
            lines.push(Line::from(Span::styled(
                format!(" {shown}{caret}"),
                Style::default().fg(field_color).bg(bg_elevated()),
            )));
            if actual_h > 0 {
                let cur_x = (inner.x + 1 + shown.width() as u16)
                    .min(inner.x + inner.width.saturating_sub(1));
                let cur_y = (inner.y + lines.len().saturating_sub(1) as u16)
                    .min(inner.y + inner.height.saturating_sub(1));
                frame.set_cursor_position((cur_x, cur_y));
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::GuideModal { title, lines, .. } => {
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 50,
                    max_w: 82,
                    pref_min_h: 12,
                    max_h: 24,
                },
                title,
                "enter = done · esc",
            );
            let visible = (inner.height as usize).max(1);
            let mut rows: Vec<Line<'static>> = lines
                .iter()
                .take(visible.saturating_sub(2))
                .map(|line| {
                    Line::from(Span::styled(
                        truncate_str(line, (inner.width as usize).saturating_sub(1)),
                        Style::default().fg(text_primary()).bg(bg_elevated()),
                    ))
                })
                .collect();
            rows.push(Line::from(Span::styled(
                "  [ Done — cable connected ]",
                Style::default().fg(accent_coral()).bg(bg_elevated()),
            )));
            frame.render_widget(Paragraph::new(rows), inner);
        }
        ActiveModal::ConfirmModal {
            title,
            lines,
            selected,
            action,
        } => {
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 50,
                    max_w: 82,
                    pref_min_h: 12,
                    max_h: 24,
                },
                title,
                "↑/↓ · enter · esc",
            );
            let visible = (inner.height as usize).max(1);
            let mut rows: Vec<Line<'static>> = lines
                .iter()
                .take(visible.saturating_sub(2))
                .map(|line| {
                    Line::from(Span::styled(
                        truncate_str(line, (inner.width as usize).saturating_sub(1)),
                        Style::default().fg(text_primary()).bg(bg_elevated()),
                    ))
                })
                .collect();
            // ConfirmModal has two irreversible-confirm callers (bypass device
            // setup and session-tab deletion); label the rows per action.
            let labels: [&str; 2] = match action {
                SelectAction::DeleteSessionConfirm { .. } => {
                    ["Delete session permanently", "Cancel — keep session"]
                }
                _ => ["Confirm — use this device", "Cancel — don't arm"],
            };
            for (idx, label) in labels.iter().enumerate() {
                let is_sel = idx == *selected;
                let prefix = if is_sel { " ▸ " } else { "   " };
                rows.push(Line::from(Span::styled(
                    format!("{prefix}[ {label} ]"),
                    Style::default()
                        .fg(if is_sel { accent_coral() } else { text_muted() })
                        .bg(bg_elevated()),
                )));
            }
            frame.render_widget(Paragraph::new(rows), inner);
        }
        ActiveModal::GithubLogin { code, url } => {
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 56,
                    max_w: 76,
                    pref_min_h: 11,
                    max_h: 16,
                },
                "Sign in to GitHub",
                "enter open browser · esc cancel",
            );
            let width = inner.width as usize;
            let url_text = url
                .as_deref()
                .unwrap_or(crate::commands::github::DEVICE_LOGIN_URL);
            let code_text = code
                .clone()
                .unwrap_or_else(|| "Starting gh auth login…".to_string());
            let rows = vec![
                Line::from(Span::styled(
                    " 1. Open this page in your browser:",
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )),
                Line::from(Span::styled(
                    format!("    {}", truncate_str(url_text, width.saturating_sub(5))),
                    Style::default().fg(text_primary()).bg(bg_elevated()),
                )),
                Line::default(),
                Line::from(Span::styled(
                    " 2. Enter this one-time code:",
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )),
                Line::from(Span::styled(
                    format!(
                        "    {}  ",
                        truncate_str(&code_text, width.saturating_sub(7))
                    ),
                    Style::default()
                        .fg(accent_coral())
                        .add_modifier(ratatui::style::Modifier::BOLD)
                        .bg(bg_elevated()),
                )),
                Line::default(),
                Line::from(Span::styled(
                    " Waiting for authorization — Luna returns automatically.",
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )),
            ];
            frame.render_widget(Paragraph::new(rows), inner);
        }
        ActiveModal::DiffViewer {
            title,
            lines,
            scroll,
        } => {
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 4,
                    margin_y: 3,
                    pref_min_w: 56,
                    max_w: 110,
                    pref_min_h: 12,
                    max_h: 34,
                },
                title,
                "↑/↓ · pgup/pgdn · esc",
            );
            let visible = (inner.height as usize).max(1);
            let max_scroll = lines.len().saturating_sub(visible);
            let clamped_scroll = (*scroll).min(max_scroll);
            *scroll = clamped_scroll;
            let width = (inner.width as usize).max(1);
            let mut rows: Vec<Line<'static>> = Vec::new();
            for line in lines.iter().skip(clamped_scroll) {
                for row in render_verbatim(line, width) {
                    if rows.len() >= visible {
                        break;
                    }
                    rows.push(row);
                }
                if rows.len() >= visible {
                    break;
                }
            }
            if rows.is_empty() {
                rows.push(Line::from(Span::styled(
                    "  (empty)",
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )));
            }
            frame.render_widget(
                Paragraph::new(rows).style(Style::default().bg(bg_elevated())),
                inner,
            );
        }
        ActiveModal::TextModal {
            title,
            lines,
            scroll,
        } => {
            let inner = open_modal_frame(
                frame,
                screen,
                &mut st.modal_rect,
                ModalSize {
                    margin_x: 6,
                    margin_y: 4,
                    pref_min_w: 50,
                    max_w: 82,
                    pref_min_h: 12,
                    max_h: 24,
                },
                title,
                "↑/↓ · pgup/pgdn · esc",
            );
            let visible = (inner.height as usize).max(1);
            let max_scroll = lines.len().saturating_sub(visible);
            let clamped_scroll = (*scroll).min(max_scroll);
            *scroll = clamped_scroll;
            let rows: Vec<Line<'static>> = if lines.is_empty() {
                vec![Line::from(Span::styled(
                    truncate_str("  (empty)", (inner.width as usize).saturating_sub(1)),
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                ))]
            } else {
                lines
                    .iter()
                    .skip(clamped_scroll)
                    .take(visible)
                    .map(|line| {
                        Line::from(Span::styled(
                            truncate_str(line, (inner.width as usize).saturating_sub(1)),
                            Style::default().fg(text_primary()).bg(bg_elevated()),
                        ))
                    })
                    .collect()
            };
            frame.render_widget(Paragraph::new(rows), inner);
        }
        ActiveModal::Sudo { prompt, input, .. } => {
            let size = ModalSize {
                margin_x: 6,
                margin_y: 4,
                pref_min_w: 44,
                max_w: 68,
                pref_min_h: 7,
                max_h: 12,
            };
            let (w, max_h) = size.resolve(screen);
            let inner_w = w.saturating_sub(2) as usize;
            let prompt_lines = wrap_plain_text(prompt, inner_w.saturating_sub(2).max(8));
            let desired_h = (prompt_lines.len() as u16)
                .saturating_add(4)
                .clamp(7, max_h);
            let rect = centered_rect(screen, w, desired_h.min(max_h));
            st.modal_rect = Some(rect);
            let inner = draw_modal_frame(frame, rect, "Authentication Required", "enter · esc");
            let actual_w = inner.width as usize;
            let actual_h = inner.height as usize;
            let prefix = " Password: ";
            let avail = actual_w.saturating_sub(prefix.width() + 1);
            let masked_len = input.chars().count().min(avail);
            let masked = "*".repeat(masked_len);
            let max_prompt_rows = actual_h.saturating_sub(2).max(1);
            let mut lines: Vec<Line<'static>> = prompt_lines
                .into_iter()
                .take(max_prompt_rows)
                .map(|pl| {
                    Line::from(Span::styled(
                        format!(" {}", truncate_str(&pl, actual_w.saturating_sub(2))),
                        Style::default().fg(text_primary()).bg(bg_elevated()),
                    ))
                })
                .collect();
            if lines.len() + 2 <= actual_h {
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled(
                format!("{prefix}{masked}_"),
                Style::default().fg(accent_coral()).bg(bg_elevated()),
            )));
            if actual_h > 0 {
                let cur_x = (inner.x + prefix.width() as u16 + masked.width() as u16)
                    .min(inner.x + inner.width.saturating_sub(1));
                let cur_y = (inner.y + lines.len().saturating_sub(1) as u16)
                    .min(inner.y + inner.height.saturating_sub(1));
                frame.set_cursor_position((cur_x, cur_y));
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::Help { scroll } => {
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
                    max_h: 24,
                },
                "Keyboard & Commands",
                "↑/↓ · esc",
            );
            let help_rows = [
                ("ctrl+p", "Open command palette"),
                ("shift+tab", "Cycle agent mode (Build / Auto / Plan)"),
                ("ctrl+n", "Open a new session tab"),
                ("ctrl+o", "Expand/collapse reasoning & tool details"),
                ("ctrl+shift+o", "Toggle todo list"),
                ("ctrl+t", "Open team grid"),
                ("ctrl+v", "Paste clipboard image or text"),
                ("shift+enter / alt+enter", "Insert newline in composer"),
                ("pageup / pagedown / scroll", "Scroll transcript"),
                ("esc", "Interrupt running turn / close dialog"),
                ("ctrl+c (x2)", "Exit Luna"),
                ("", ""),
                ("/model [name]", "Switch provider and model"),
                ("/thinking [level]", "Set reasoning effort (off..max)"),
                ("/sessions", "Switch between saved sessions"),
                ("/new", "Start a new session"),
                ("/compact", "Compact conversation context"),
                ("/diff", "Show turn file diffs"),
                ("/usage", "Show token usage summary"),
                ("/jobs", "View background tasks and subagents"),
                ("ctrl+b", "Inspect subagents and tasks"),
            ];
            let visible_h = (inner.height as usize).max(1);
            let max_scroll = help_rows.len().saturating_sub(visible_h);
            let clamped_scroll = (*scroll).min(max_scroll);
            *scroll = clamped_scroll;
            let inner_w = inner.width as usize;
            let key_col = (inner_w / 3).clamp(8, 28);
            let desc_max = inner_w.saturating_sub(key_col + 2);
            let lines: Vec<Line<'static>> = help_rows
                .iter()
                .skip(clamped_scroll)
                .take(visible_h)
                .map(|(k, v)| {
                    if k.is_empty() {
                        return Line::default();
                    }
                    let key_disp = truncate_str(k, key_col.saturating_sub(1));
                    let pad = key_col.saturating_sub(key_disp.width());
                    Line::from(vec![
                        Span::styled(
                            format!(" {key_disp}{}", " ".repeat(pad)),
                            Style::default().fg(accent_coral()).bg(bg_elevated()),
                        ),
                        Span::styled(
                            truncate_str(v, desc_max),
                            Style::default().fg(text_primary()).bg(bg_elevated()),
                        ),
                    ])
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::UpdateAvailable {
            status,
            expanded,
            selected,
            scroll,
        } => {
            // Measure at the widest the popup can get, then size to fit: collapsed
            // is a small confirmation; expanded grows to the notes (capped).
            let est_w = screen.width.saturating_sub(6).clamp(20, 76) as usize;
            let est_inner = est_w.saturating_sub(2);
            let body = update_popup_lines(status, *expanded, *selected, est_inner);
            let has_notes = !status.release_notes.trim().is_empty();
            let desired_h = (body.len() as u16 + 2).clamp(9, 26);
            let (w, h) = responsive_modal_size(screen, 6, 4, 46, 76, 9, desired_h);
            let rect = centered_rect(screen, w, h);
            st.modal_rect = Some(rect);
            let hint = if has_notes {
                "↑/↓ · space details · enter · esc later"
            } else {
                "↑/↓ · enter · esc later"
            };
            let inner = draw_modal_frame(frame, rect, "Update available", hint);
            let inner_w = inner.width as usize;
            let body = if inner_w == est_inner {
                body
            } else {
                update_popup_lines(status, *expanded, *selected, inner_w)
            };
            let visible = (inner.height as usize).max(1);
            let max_scroll = body.len().saturating_sub(visible);
            let clamped = (*scroll).min(max_scroll);
            if clamped != *scroll {
                *scroll = clamped;
            }
            let rows: Vec<Line<'static>> = body.into_iter().skip(clamped).take(visible).collect();
            frame.render_widget(Paragraph::new(rows), inner);
        }
        _ => {}
    }
}
