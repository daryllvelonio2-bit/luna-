//! modals::approval — Approval and clarify question modals (thick warning frame family).

use super::super::*;
use super::*;
use crate::commands::chat::tui::state::ApprovalInputMode;

pub(super) fn render_modal(
    frame: &mut Frame,
    screen: Rect,
    st: &mut TuiState,
    _info: &FooterInfo<'_>,
) {
    st.modal_rect = None;
    let spinner_tick = st.spinner_tick;
    match &mut st.modal {
        ActiveModal::Approval {
            req,
            selected,
            diff_scroll,
            editing_input,
            input,
            asking,
            reply,
            reply_scroll,
            error,
            ..
        } => {
            let (max_w, max_h) = responsive_modal_size(screen, 4, 2, 58, 100, 10, 34);
            let edit_mode = ApprovalInputMode::from_selected(*selected);
            let hint = if *editing_input {
                match edit_mode {
                    ApprovalInputMode::Ask => "enter ask · ctrl+s suggest · esc back",
                    ApprovalInputMode::Suggest => "enter suggest · ctrl+s suggest · esc back",
                }
            } else if reply.is_some() {
                "↑/↓ · enter · q ask · s suggest · pgup/pgdn · [/] diff · ctrl+s suggest"
            } else if !input.trim().is_empty() {
                "↑/↓ · enter · q ask · s suggest · [/] diff · ctrl+s suggest"
            } else {
                "↑/↓ · enter · y/a/n/q/s · [/] diff"
            };
            let box_w_est = max_w.saturating_sub(4) as usize;
            let box_inner_w_est = box_w_est.saturating_sub(3).max(16);

            // Build data preview lines first so the popup prioritizes the actual payload.
            let preview_lines: Vec<String> = if let Some(ref diff) = req.diff {
                let mut raw: Vec<&str> = diff.lines().collect();
                if raw.first().is_some_and(|l| l.starts_with("--- "))
                    && raw.get(1).is_some_and(|l| l.starts_with("+++ "))
                {
                    raw.drain(..2);
                }
                if raw.len() > 1 && raw.first().is_some_and(|l| l.starts_with("@@ -0,0 ")) {
                    raw.remove(0);
                }
                raw.into_iter().map(str::to_string).collect()
            } else if req.tool == "terminal" {
                let mut rows = Vec::new();
                if let Some(cmd) = req.arguments.get("command").and_then(|c| c.as_str()) {
                    for (i, line) in cmd.lines().enumerate() {
                        let prefixed = if i == 0 {
                            format!("$ {line}")
                        } else {
                            format!("  {line}")
                        };
                        rows.extend(wrap_plain_text(&prefixed, box_inner_w_est));
                    }
                }
                if let Some(wd) = req
                    .arguments
                    .get("workdir")
                    .and_then(|w| w.as_str())
                    .filter(|w| !w.trim().is_empty())
                {
                    rows.push(format!("in {}", shorten_path(wd)));
                }
                rows
            } else if let Some(content) = req.arguments.get("content").and_then(|c| c.as_str()) {
                content.lines().map(|l| format!("+{l}")).collect()
            } else if !req.arguments.is_null()
                && !req.arguments.as_object().is_some_and(|obj| obj.is_empty())
            {
                let pretty = serde_json::to_string_pretty(&req.arguments)
                    .unwrap_or_else(|_| req.arguments.to_string());
                pretty
                    .lines()
                    .flat_map(|l| wrap_plain_text(l, box_inner_w_est))
                    .collect()
            } else {
                Vec::new()
            };
            let is_diff_preview = req.diff.is_some()
                || (req.tool != "terminal"
                    && req
                        .arguments
                        .get("content")
                        .and_then(|c| c.as_str())
                        .is_some());

            let reply_rendered: Vec<Line<'static>> = reply
                .as_deref()
                .map(|text| {
                    let mut md = render_markdown(text, box_inner_w_est.max(8));
                    while md.last().is_some_and(|l| l.spans.is_empty()) {
                        md.pop();
                    }
                    md
                })
                .unwrap_or_default();

            let has_input_row = *editing_input || !input.trim().is_empty();
            let choices_rows = 4usize;
            let header_rows = 2usize; // 1 header line + 1 spacer
            let input_rows = if has_input_row { 2usize } else { 0usize };
            let status_rows = if *asking || error.is_some() {
                2usize
            } else {
                0usize
            };
            let desired_preview = if preview_lines.is_empty() {
                0
            } else {
                preview_lines.len() + 1
            };
            let desired_reply = if reply_rendered.is_empty() {
                0
            } else {
                reply_rendered.len().min(6) + 1
            };
            let desired_inner_h = header_rows
                + desired_preview
                + desired_reply
                + status_rows
                + choices_rows
                + input_rows;
            let desired_h = (desired_inner_h as u16).saturating_add(2);
            let h = desired_h.clamp(10.min(max_h), max_h);
            let rect = centered_rect(screen, max_w, h);
            st.modal_rect = Some(rect);
            let inner = draw_approval_frame(frame, rect, hint);

            let inner_w = inner.width as usize;
            let inner_h = inner.height as usize;

            let fixed_rows = 1 + choices_rows + input_rows + status_rows;
            let body_budget = inner_h.saturating_sub(fixed_rows);
            let (preview_budget, reply_budget) =
                if !preview_lines.is_empty() && !reply_rendered.is_empty() {
                    let want_p = preview_lines.len();
                    let want_r = reply_rendered.len().min(6);
                    let avail = body_budget.saturating_sub(3); // spacers
                    if want_p + want_r <= avail {
                        (want_p, want_r)
                    } else {
                        let min_p = (avail / 2).max(2).min(want_p);
                        let r = want_r.min(avail.saturating_sub(min_p)).max(2.min(want_r));
                        let p = avail.saturating_sub(r).min(want_p).max(1);
                        (p, r)
                    }
                } else if !preview_lines.is_empty() {
                    (
                        preview_lines
                            .len()
                            .min(body_budget.saturating_sub(2).max(1)),
                        0,
                    )
                } else if !reply_rendered.is_empty() {
                    (
                        0,
                        reply_rendered
                            .len()
                            .min(body_budget.saturating_sub(2).max(1)),
                    )
                } else {
                    (0, 0)
                };

            let mut lines = Vec::new();
            let total_preview = preview_lines.len();
            let max_dscroll = total_preview.saturating_sub(preview_budget);
            let dscroll = (*diff_scroll).min(max_dscroll);
            *diff_scroll = dscroll;
            let range_badge = if preview_budget > 0 && total_preview > preview_budget {
                format!(
                    " {}-{} / {} ",
                    dscroll + 1,
                    dscroll + preview_budget,
                    total_preview
                )
            } else {
                String::new()
            };
            let target_part = req
                .target
                .as_deref()
                .filter(|t| !(req.tool == "terminal" && !preview_lines.is_empty() && t.len() > 40))
                .map(shorten_path)
                .unwrap_or_default();
            let tool_badge = format!(" {} ", truncate_str(&req.tool, inner_w.saturating_sub(4)));
            let left_prefix_w = 1 + tool_badge.width() + if target_part.is_empty() { 0 } else { 2 };
            let target_avail = inner_w.saturating_sub(left_prefix_w + range_badge.width() + 1);
            let mut hdr_spans = vec![
                Span::styled(" ", Style::default().bg(bg_approval())),
                Span::styled(
                    tool_badge.clone(),
                    Style::default()
                        .fg(bg_canvas())
                        .bg(accent_coral())
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            let mut hdr_used = 1 + tool_badge.width();
            if !target_part.is_empty() && target_avail > 4 {
                let target_disp = truncate_str(&target_part, target_avail);
                hdr_used += 2 + target_disp.width();
                hdr_spans.push(Span::styled("  ", Style::default().bg(bg_approval())));
                hdr_spans.push(Span::styled(
                    target_disp,
                    Style::default()
                        .fg(text_primary())
                        .bg(bg_approval())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if !range_badge.is_empty() && hdr_used + range_badge.width() <= inner_w {
                let pad = inner_w.saturating_sub(hdr_used + range_badge.width());
                hdr_spans.push(Span::styled(
                    " ".repeat(pad),
                    Style::default().bg(bg_approval()),
                ));
                hdr_spans.push(Span::styled(
                    range_badge,
                    Style::default()
                        .fg(yellow_warn())
                        .bg(bg_approval())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            lines.push(Line::from(hdr_spans));
            if inner_h >= 9 {
                lines.push(Line::default());
            }

            if preview_budget > 0 && !preview_lines.is_empty() {
                let box_bg = bg_code();
                let box_w = inner_w.saturating_sub(2);
                let box_inner_w = box_w.saturating_sub(3);
                for dline in preview_lines.iter().skip(dscroll).take(preview_budget) {
                    let trimmed_start = dline.trim_start();
                    let color = if dline.starts_with("@@") {
                        cyan_link()
                    } else if is_diff_preview && trimmed_start.starts_with('+') {
                        green_ok()
                    } else if is_diff_preview && trimmed_start.starts_with('-') {
                        red_err()
                    } else if req.tool == "terminal" && dline.starts_with("$ ") {
                        cyan_link()
                    } else if is_diff_preview {
                        text_muted()
                    } else {
                        text_primary()
                    };
                    let shown = truncate_str(dline, box_inner_w);
                    let pad = box_w.saturating_sub(2 + shown.width());
                    lines.push(Line::from(vec![
                        Span::styled(" ", Style::default().bg(bg_approval())),
                        Span::styled("┃ ", Style::default().fg(yellow_warn()).bg(box_bg)),
                        Span::styled(shown, Style::default().fg(color).bg(box_bg)),
                        Span::styled(" ".repeat(pad), Style::default().bg(box_bg)),
                        Span::styled(" ", Style::default().bg(bg_approval())),
                    ]));
                }
                lines.push(Line::default());
            }

            if *asking && status_rows > 0 {
                let spinner = crate::commands::chat::tui::appearance::spinner_frame(spinner_tick);
                lines.push(Line::from(Span::styled(
                    format!(" {spinner} Asking…"),
                    Style::default().fg(accent_coral()).bg(bg_approval()),
                )));
                lines.push(Line::default());
            } else if let Some(ref err) = error {
                if status_rows > 0 {
                    lines.push(Line::from(Span::styled(
                        format!(" ⚠ {}", truncate_str(err, inner_w.saturating_sub(4))),
                        Style::default().fg(red_err()).bg(bg_approval()),
                    )));
                    lines.push(Line::default());
                }
            } else if reply_budget > 0 && !reply_rendered.is_empty() {
                let box_bg = bg_surface();
                let box_w = inner_w.saturating_sub(2);
                let box_inner_w = box_w.saturating_sub(3);
                let max_scroll = reply_rendered.len().saturating_sub(reply_budget);
                let scroll = (*reply_scroll).min(max_scroll);
                *reply_scroll = scroll;
                for rline in reply_rendered.iter().skip(scroll).take(reply_budget) {
                    let mut spans = vec![
                        Span::styled(" ", Style::default().bg(bg_approval())),
                        Span::styled("│ ", Style::default().fg(accent_coral()).bg(box_bg)),
                    ];
                    let mut used = 0usize;
                    for sp in &rline.spans {
                        let w = sp.content.width();
                        if used + w > box_inner_w {
                            let avail = box_inner_w.saturating_sub(used);
                            let cut = truncate_str(&sp.content, avail);
                            used += cut.width();
                            spans.push(Span::styled(
                                cut,
                                sp.style
                                    .bg(box_bg)
                                    .fg(sp.style.fg.unwrap_or_else(text_primary)),
                            ));
                            break;
                        }
                        used += w;
                        spans.push(Span::styled(
                            sp.content.clone(),
                            sp.style
                                .bg(box_bg)
                                .fg(sp.style.fg.unwrap_or_else(text_primary)),
                        ));
                    }
                    let pad = box_w.saturating_sub(2 + used);
                    spans.push(Span::styled(" ".repeat(pad), Style::default().bg(box_bg)));
                    spans.push(Span::styled(" ", Style::default().bg(bg_approval())));
                    lines.push(Line::from(spans));
                }
                lines.push(Line::default());
            }

            let choices = [
                ("[y]", " Allow once", green_ok()),
                ("[a]", " Allow for this session (Auto mode)", yellow_warn()),
                ("[n]", " Deny", red_err()),
                ("[q]", " Ask a question", cyan_link()),
                ("[s]", " Suggest an alternative", cyan_link()),
            ];
            for (idx, (key, label, base_fg)) in choices.iter().enumerate() {
                let is_sel = !*editing_input && idx == *selected;
                let bg = if is_sel {
                    bg_approval_selected()
                } else {
                    bg_approval()
                };
                let prefix = if is_sel { " ▸ " } else { "   " };
                let full_len = prefix.width() + key.width() + label.width();
                let label_avail = inner_w.saturating_sub(prefix.width() + key.width());
                let shown_label = truncate_str(label, label_avail);
                let pad = inner_w.saturating_sub(full_len.min(inner_w));
                let mut key_style = Style::default()
                    .fg(*base_fg)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD);
                let mut label_style = Style::default()
                    .fg(if is_sel { text_primary() } else { *base_fg })
                    .bg(bg);
                if is_sel {
                    label_style = label_style.add_modifier(Modifier::BOLD);
                    key_style = key_style.add_modifier(Modifier::BOLD);
                }
                lines.push(Line::from(vec![
                    Span::styled(
                        prefix,
                        Style::default()
                            .fg(if is_sel { yellow_warn() } else { text_dim() })
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(*key, key_style),
                    Span::styled(shown_label, label_style),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                ]));
            }

            if *editing_input {
                if lines.len() + 2 <= inner_h {
                    lines.push(Line::default());
                }
                // Both modes use a short prefix so the narrow-width layout keeps working.
                let prompt_prefix = match edit_mode {
                    ApprovalInputMode::Ask => " ▸ Ask: ",
                    ApprovalInputMode::Suggest => " ▸ Suggest: ",
                };
                let avail = inner_w.saturating_sub(prompt_prefix.width() + 1);
                let mut shown = input.clone();
                if shown.width() > avail {
                    let mut chars: Vec<char> = shown.chars().collect();
                    while chars.iter().collect::<String>().width() > avail && !chars.is_empty() {
                        chars.remove(0);
                    }
                    shown = chars.into_iter().collect();
                }
                let row_text = format!("{prompt_prefix}{shown}");
                let pad = inner_w.saturating_sub(row_text.width());
                lines.push(Line::from(vec![
                    Span::styled(
                        prompt_prefix,
                        Style::default()
                            .fg(yellow_warn())
                            .bg(bg_approval_selected())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        shown.clone(),
                        Style::default()
                            .fg(text_primary())
                            .bg(bg_approval_selected()),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg_approval_selected())),
                ]));
                if inner.height > 0 {
                    let cur_x = (inner.x + prompt_prefix.width() as u16 + shown.width() as u16)
                        .min(inner.x + inner.width.saturating_sub(1));
                    let cur_y = (inner.y + (lines.len().saturating_sub(1)) as u16)
                        .min(inner.y + inner.height.saturating_sub(1));
                    frame.set_cursor_position((cur_x, cur_y));
                }
            } else if !input.trim().is_empty() {
                if lines.len() + 2 <= inner_h {
                    lines.push(Line::default());
                }
                let note_line = format!(
                    " Draft: \"{}\" · Ctrl+S send",
                    truncate_str(input.trim(), inner_w.saturating_sub(26))
                );
                lines.push(Line::from(Span::styled(
                    truncate_str(&note_line, inner_w),
                    Style::default().fg(text_muted()).bg(bg_approval()),
                )));
            }

            frame.render_widget(Paragraph::new(lines), inner);
        }
        ActiveModal::Clarify {
            req,
            question_idx,
            selected,
            custom,
            editing_custom,
            scroll,
            follow_selection,
            ..
        } => {
            let (max_w, max_h) = responsive_modal_size(screen, 6, 4, 48, 96, 10, 32);
            let min_w = 54.min(max_w);
            let title = format!(
                "Question {}/{}",
                *question_idx + 1,
                req.questions.len().max(1)
            );
            let q_opt = req.questions.get(*question_idx);
            let longest_content = q_opt
                .map(|q| {
                    let q_max = q
                        .question
                        .lines()
                        .map(UnicodeWidthStr::width)
                        .max()
                        .unwrap_or(0)
                        + 2;
                    let c_max = q.choices.iter().map(|c| c.width() + 5).max().unwrap_or(0);
                    let custom_max = custom.width() + 14;
                    q_max.max(c_max).max(custom_max).max(32)
                })
                .unwrap_or(48) as u16;
            let w = longest_content.saturating_add(4).clamp(min_w, max_w);
            let inner_w = w.saturating_sub(2) as usize;
            let wrap_w = inner_w.saturating_sub(5).max(8);

            let mut lines: Vec<Line<'static>> = Vec::new();
            let mut option_ranges: Vec<(usize, usize)> = Vec::new();
            let mut cursor_pos: Option<(usize, u16)> = None;

            if let Some(q) = q_opt {
                for para in q.question.lines() {
                    if para.trim().is_empty() {
                        lines.push(Line::default());
                    } else {
                        for wline in wrap_plain_text(para, inner_w.saturating_sub(2).max(8)) {
                            lines.push(Line::from(Span::styled(
                                format!(" {wline}"),
                                Style::default()
                                    .fg(text_primary())
                                    .bg(bg_elevated())
                                    .add_modifier(Modifier::BOLD),
                            )));
                        }
                    }
                }
                lines.push(Line::from(Span::styled(
                    format!(" {}", "─".repeat(inner_w.saturating_sub(2))),
                    Style::default().fg(border_subtle()).bg(bg_elevated()),
                )));

                // Wrap every choice upfront so nothing is truncated with `...`.
                let mut wrapped_choices: Vec<Vec<Line<'static>>> =
                    Vec::with_capacity(q.choices.len());
                for (idx, choice) in q.choices.iter().enumerate() {
                    let is_sel = !*editing_custom && idx == *selected;
                    let bg = if is_sel { bg_selected() } else { bg_elevated() };
                    let title_fg = if is_sel {
                        accent_coral()
                    } else {
                        text_primary()
                    };
                    let body_fg = if is_sel { text_primary() } else { text_muted() };

                    let split_opt = choice
                        .split_once(" \u{2013} ")
                        .map(|(h, b)| (h, " \u{2013} ", b))
                        .or_else(|| {
                            choice
                                .split_once(" \u{2014} ")
                                .map(|(h, b)| (h, " \u{2014} ", b))
                        })
                        .or_else(|| choice.split_once(" - ").map(|(h, b)| (h, " - ", b)));

                    let spans = if let Some((head, sep, body)) = split_opt {
                        vec![
                            Span::styled(
                                head.to_string(),
                                Style::default()
                                    .fg(title_fg)
                                    .bg(bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("{sep}{body}"),
                                Style::default().fg(body_fg).bg(bg),
                            ),
                        ]
                    } else {
                        vec![Span::styled(
                            choice.clone(),
                            Style::default().fg(title_fg).bg(bg),
                        )]
                    };
                    wrapped_choices.push(wrap_spans(&spans, wrap_w));
                }

                let any_choice_wrapped = wrapped_choices.iter().any(|wc| wc.len() > 1);
                for (idx, wlines) in wrapped_choices.into_iter().enumerate() {
                    let is_sel = !*editing_custom && idx == *selected;
                    let bg = if is_sel { bg_selected() } else { bg_elevated() };
                    let start_row = lines.len();
                    for (w_idx, mut wline) in wlines.into_iter().enumerate() {
                        let prefix = if w_idx == 0 && is_sel { " ▸ " } else { "   " };
                        let row_w = 3 + wline.width();
                        let pad = inner_w.saturating_sub(row_w);
                        let mut spans = Vec::with_capacity(wline.spans.len() + 2);
                        spans.push(Span::styled(
                            prefix,
                            Style::default()
                                .fg(if is_sel { accent_coral() } else { text_muted() })
                                .bg(bg),
                        ));
                        spans.append(&mut wline.spans);
                        spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
                        lines.push(Line::from(spans));
                    }
                    let end_row = lines.len().saturating_sub(1);
                    option_ranges.push((start_row, end_row));
                    if any_choice_wrapped && idx + 1 < q.choices.len() {
                        lines.push(Line::default());
                    }
                }

                if any_choice_wrapped && !q.choices.is_empty() {
                    lines.push(Line::default());
                }

                let custom_idx = q.choices.len();
                let is_sel = *editing_custom || *selected == custom_idx;
                let bg = if is_sel { bg_selected() } else { bg_elevated() };
                let start_row = lines.len();
                if *editing_custom || !custom.trim().is_empty() {
                    let custom_wrap_w = inner_w.saturating_sub(12).max(12);
                    let chunks = wrap_plain_text(custom, custom_wrap_w);
                    let chunk_count = chunks.len();
                    for (w_idx, chunk) in chunks.into_iter().enumerate() {
                        let prefix = if w_idx == 0 {
                            " ▸ Answer: "
                        } else {
                            "           "
                        };
                        let prefix_w = prefix.width();
                        let row_w = prefix_w + chunk.width();
                        let pad = inner_w.saturating_sub(row_w);
                        if *editing_custom && w_idx + 1 == chunk_count {
                            cursor_pos = Some((lines.len(), (prefix_w + chunk.width()) as u16));
                        }
                        lines.push(Line::from(vec![
                            Span::styled(
                                prefix,
                                Style::default()
                                    .fg(if is_sel { accent_coral() } else { text_muted() })
                                    .bg(bg),
                            ),
                            Span::styled(chunk, Style::default().fg(text_primary()).bg(bg)),
                            Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                        ]));
                    }
                } else {
                    let label = if is_sel {
                        " ▸ Type your answer..."
                    } else {
                        "   Type your answer..."
                    };
                    let pad = inner_w.saturating_sub(label.width());
                    lines.push(Line::from(vec![
                        Span::styled(
                            label,
                            Style::default()
                                .fg(if is_sel { accent_coral() } else { text_muted() })
                                .bg(bg),
                        ),
                        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                    ]));
                }
                let end_row = lines.len().saturating_sub(1);
                option_ranges.push((start_row, end_row));
            }

            let desired_h = (lines.len() as u16).saturating_add(2);
            let h = desired_h.clamp(8.min(max_h), max_h);
            let rect = centered_rect(screen, w, h);
            st.modal_rect = Some(rect);

            let inner_h = rect.height.saturating_sub(2) as usize;
            let max_scroll = lines.len().saturating_sub(inner_h);
            if *follow_selection {
                if let Some(q) = q_opt {
                    let active_opt = if *editing_custom {
                        q.choices.len()
                    } else {
                        (*selected).min(option_ranges.len().saturating_sub(1))
                    };
                    if let Some(&(sel_start, sel_end)) = option_ranges.get(active_opt) {
                        if sel_end >= *scroll + inner_h {
                            *scroll = sel_end + 1 - inner_h;
                        }
                        if sel_start < *scroll {
                            *scroll = sel_start;
                        }
                        if *selected == 0 && !*editing_custom && sel_end < inner_h {
                            *scroll = 0;
                        }
                    }
                }
            }
            *scroll = (*scroll).min(max_scroll);

            let hint = if *editing_custom {
                "enter submit · esc back"
            } else if max_scroll > 0 {
                "↑/↓ · pgup/pgdn · enter · esc"
            } else {
                "↑/↓ · enter · esc"
            };
            let inner = draw_modal_frame(frame, rect, &title, hint);

            let visible_lines: Vec<Line<'static>> = lines
                .into_iter()
                .skip(*scroll)
                .take(inner.height as usize)
                .collect();
            frame.render_widget(Paragraph::new(visible_lines), inner);

            if let Some((cline, ccol)) = cursor_pos {
                if cline >= *scroll && cline < *scroll + inner.height as usize {
                    let cur_x = (inner.x + ccol).min(inner.x + inner.width.saturating_sub(1));
                    let cur_y = inner.y + (cline - *scroll) as u16;
                    frame.set_cursor_position((cur_x, cur_y));
                }
            }
        }
        _ => {}
    }
}
