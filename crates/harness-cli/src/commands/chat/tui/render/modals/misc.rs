//! modals::misc — Editors, confirm/text/guide, sudo, help, and update-available modals.

use super::super::*;
use super::*;
use crate::commands::chat::tui::state::ApprovalInputMode;
use crate::commands::chat::tui::theme::accent_auto;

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
            ..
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
            for (idx, label) in ["Confirm — use this device", "Cancel — don't arm"]
                .iter()
                .enumerate()
            {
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
        ActiveModal::OrchestratorEditor {
            name,
            draft,
            selected,
            ..
        } => {
            use crate::commands::chat::tui::actions::orchestrator::{
                effort_stop_index, EFFORT_STOPS,
            };

            let add_row = draft.subagents.len() + 1;
            let save_row = draft.subagents.len() + 2;
            let desired_h = (draft.subagents.len() as u16 + 13).clamp(14, 26);
            let (w, h) = responsive_modal_size(screen, 6, 4, 58, 80, desired_h, 28);
            let rect = centered_rect(screen, w, h);
            st.modal_rect = Some(rect);
            let title = format!("Orchestrator · {name}");
            let inner = draw_modal_frame(
                frame,
                rect,
                &title,
                "↑/↓ select · ←/→ thinking · enter pick · del remove · ctrl+s save · esc",
            );

            let inner_w = inner.width as usize;
            let sel = (*selected).min(save_row);
            let mut lines: Vec<Line<'static>> = Vec::new();

            let push_row = |lines: &mut Vec<Line<'static>>,
                            label: String,
                            right: String,
                            is_sel: bool,
                            label_color: Color| {
                let bg = if is_sel { bg_selected() } else { bg_elevated() };
                let marker = if is_sel { "❯" } else { " " };
                let right_disp = if right.is_empty() || inner_w < 28 {
                    String::new()
                } else {
                    truncate_str(&format!(" {right} "), (inner_w / 2).min(30))
                };
                let max_left = inner_w.saturating_sub(right_disp.width() + 4);
                let left = format!(" {marker} {}", truncate_str(&label, max_left));
                let pad = inner_w.saturating_sub(left.width() + right_disp.width());
                lines.push(Line::from(vec![
                    Span::styled(left, Style::default().fg(label_color).bg(bg)),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    Span::styled(right_disp, Style::default().fg(text_muted()).bg(bg)),
                ]));
            };

            lines.push(Line::from(Span::styled(
                truncate_str(" Orchestrator", inner_w),
                Style::default()
                    .fg(text_muted())
                    .bg(bg_elevated())
                    .add_modifier(Modifier::BOLD),
            )));
            let orch_model = if draft.orchestrator.model.is_empty() {
                "(not set — press Enter)".to_string()
            } else {
                format!(
                    "{} / {}",
                    friendly_provider_name(&draft.orchestrator.provider),
                    draft.orchestrator.model
                )
            };
            let orch_effort = draft
                .orchestrator
                .thinking
                .map(|e| e.as_str().to_string())
                .unwrap_or_else(|| "off".to_string());
            push_row(
                &mut lines,
                format!("Main: {orch_model}"),
                format!(
                    "{} turns · {orch_effort}",
                    st.model_runs
                        .chat_turns(&draft.orchestrator.provider, &draft.orchestrator.model)
                ),
                sel == 0,
                if sel == 0 {
                    accent_coral()
                } else {
                    text_primary()
                },
            );

            lines.push(Line::from(Span::styled(
                " ".repeat(inner_w),
                Style::default().bg(bg_elevated()),
            )));
            lines.push(Line::from(Span::styled(
                truncate_str(" Subagents", inner_w),
                Style::default()
                    .fg(text_muted())
                    .bg(bg_elevated())
                    .add_modifier(Modifier::BOLD),
            )));

            for (idx, sub) in draft.subagents.iter().enumerate() {
                let row_idx = idx + 1;
                let sub_effort = sub
                    .thinking
                    .map(|e| e.as_str().to_string())
                    .unwrap_or_else(|| "off".to_string());
                let role = if idx == 0 { "implementer" } else { "spare" };
                let label = format!(
                    "Subagent #{}: {} / {} ({})",
                    idx + 1,
                    friendly_provider_name(&sub.provider),
                    sub.model,
                    role
                );
                push_row(
                    &mut lines,
                    label,
                    format!(
                        "{} runs · {sub_effort}",
                        st.model_runs.delegate_runs(&sub.provider, &sub.model)
                    ),
                    sel == row_idx,
                    if sel == row_idx {
                        accent_coral()
                    } else {
                        text_primary()
                    },
                );
            }

            push_row(
                &mut lines,
                "+ Add subagent".to_string(),
                String::new(),
                sel == add_row,
                if sel == add_row {
                    accent_auto()
                } else {
                    text_muted()
                },
            );

            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(border_subtle()).bg(bg_elevated()),
            )));

            // Effort/Thinking slider for the highlighted model (Orchestrator or a Subagent).
            let highlighted_effort = if sel == 0 {
                Some(draft.orchestrator.thinking)
            } else if sel >= 1 && sel <= draft.subagents.len() {
                Some(draft.subagents[sel - 1].thinking)
            } else {
                None
            };

            if let Some(effort) = highlighted_effort {
                let active_idx = effort_stop_index(effort);
                let stop_count = EFFORT_STOPS.len();
                let seg_w = ((inner_w.saturating_sub(10)) / (stop_count - 1)).clamp(4, 12);

                let mut track_spans = vec![Span::styled("  ", Style::default().bg(bg_elevated()))];
                for i in 0..stop_count {
                    let dot = if i <= active_idx { "●" } else { "○" };
                    let dot_fg = if i <= active_idx {
                        accent_auto()
                    } else {
                        text_muted()
                    };
                    track_spans.push(Span::styled(
                        dot,
                        Style::default().fg(dot_fg).bg(bg_elevated()),
                    ));
                    if i + 1 < stop_count {
                        let line_fg = if i < active_idx {
                            accent_auto()
                        } else {
                            text_muted()
                        };
                        track_spans.push(Span::styled(
                            "─".repeat(seg_w),
                            Style::default().fg(line_fg).bg(bg_elevated()),
                        ));
                    }
                }
                track_spans.push(Span::styled(
                    "  ◀ ▶",
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                ));
                lines.push(Line::from(track_spans));

                let mut label_spans = vec![Span::styled("  ", Style::default().bg(bg_elevated()))];
                for (i, (_, lbl)) in EFFORT_STOPS.iter().enumerate() {
                    let is_cur = i == active_idx;
                    let fg = if is_cur { accent_auto() } else { text_muted() };
                    let mut st_lbl = Style::default().fg(fg).bg(bg_elevated());
                    if is_cur {
                        st_lbl = st_lbl.add_modifier(Modifier::BOLD);
                    }
                    let cell_w = if i + 1 < stop_count {
                        seg_w + 1
                    } else {
                        lbl.len()
                    };
                    let padded = format!("{:<width$}", lbl, width = cell_w);
                    label_spans.push(Span::styled(padded, st_lbl));
                }
                lines.push(Line::from(label_spans));
            } else {
                lines.push(Line::from(Span::styled(
                    truncate_str("  Highlight a model row to adjust thinking (←/→)", inner_w),
                    Style::default().fg(text_muted()).bg(bg_elevated()),
                )));
            }

            lines.push(Line::from(Span::styled(
                " ".repeat(inner_w),
                Style::default().bg(bg_elevated()),
            )));
            push_row(
                &mut lines,
                "[ Save Orchestrator ]".to_string(),
                "ctrl+s".to_string(),
                sel == save_row,
                if sel == save_row {
                    green_ok()
                } else {
                    text_primary()
                },
            );

            frame.render_widget(Paragraph::new(lines), inner);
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
