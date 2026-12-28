//! Full-screen team grid inside the main TUI loop.
//!
//! This is a *view*, not a loop: cards show live member states, selecting a
//! card switches to that member's normal session (existing
//! `switch_to_session`), and the bottom input sends to the orchestrator
//! session through the existing composer/submit path. No team logic lives
//! here beyond drawing.

use harness_core::team::{member_session_id, read_board, read_messages_log};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use super::super::state::TeamGridView;
use super::*;

fn truncate_line(text: &str, max_chars: usize) -> String {
    let single = text.replace(['\n', '\r'], " ");
    let trimmed = single.trim();
    if max_chars <= 3 || trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars - 1).collect();
    format!("{prefix}…")
}

/// Draw the team grid over `area` (already the tab-bar-adjusted body).
/// Returns nothing; card rects are recorded on `view.card_rects` for clicks.
pub(crate) fn render_team_grid_full_tui(
    frame: &mut Frame,
    area: Rect,
    view: &mut TeamGridView,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(8), Constraint::Length(3)])
        .split(area);

    view.card_rects.clear();
    let count = view.states.len();
    if count > 0 {
        let cols = if area.width >= 132 && count >= 3 {
            3
        } else if count >= 2 {
            2
        } else {
            1
        };
        let rows = count.div_ceil(cols);
        let row_constraints = vec![Constraint::Ratio(1, rows as u32); rows];
        let row_areas = Layout::default()
            .direction(Direction::Vertical)
            .constraints(row_constraints)
            .split(chunks[0]);

        for r in 0..rows {
            let col_constraints = vec![Constraint::Ratio(1, cols as u32); cols];
            let col_areas = Layout::default()
                .direction(Direction::Horizontal)
                .constraints(col_constraints)
                .split(row_areas[r]);
            for (c, rect) in col_areas.iter().enumerate() {
                let idx = r * cols + c;
                let Some(member) = view.states.get(idx).cloned() else {
                    continue;
                };
                let is_selected = idx == view.selected;
                let border_color = if is_selected {
                    text_primary()
                } else if member.is_orchestrator {
                    cyan_link()
                } else if member.status == "running" {
                    green_ok()
                } else {
                    border_subtle()
                };
                let badge = if member.is_orchestrator {
                    "ORCHESTRATOR"
                } else {
                    "MEMBER"
                };
                let model_label = format!(
                    "{}/{} · {}",
                    member.provider.as_deref().unwrap_or("default"),
                    member.model.as_deref().unwrap_or("default"),
                    member.reasoning_effort
                );
                let status_color = match member.status.as_str() {
                    "running" => green_ok(),
                    "paused" => yellow_warn(),
                    "stopped" | "error" => red_err(),
                    _ => text_muted(),
                };
                let unread = if member.unread_count > 0 {
                    format!(" · {} unread", member.unread_count)
                } else {
                    String::new()
                };
                let tool_call = member
                    .latest_tool_call
                    .as_deref()
                    .unwrap_or("— no tool call yet");
                let tool_res = member
                    .latest_tool_result
                    .as_deref()
                    .unwrap_or("— no result yet");

                let lines = vec![
                    Line::from(vec![
                        Span::styled(
                            format!("[{badge}] "),
                            Style::default().fg(if member.is_orchestrator {
                                cyan_link()
                            } else {
                                text_muted()
                            }),
                        ),
                        Span::styled(
                            member.name.clone(),
                            Style::default()
                                .fg(text_primary())
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("  {}  ", member.status.to_uppercase()),
                            Style::default().fg(status_color),
                        ),
                        Span::styled(unread, Style::default().fg(yellow_warn())),
                    ]),
                    Line::from(Span::styled(
                        format!("{} — {}", member.role, member.job),
                        Style::default().fg(text_primary()),
                    )),
                    Line::from(Span::styled(
                        model_label,
                        Style::default().fg(text_dim()),
                    )),
                    Line::from(""),
                    Line::from(vec![
                        Span::styled(
                            "CALL  ",
                            Style::default().fg(text_dim()),
                        ),
                        Span::styled(
                            truncate_line(
                                tool_call,
                                rect.width.saturating_sub(10) as usize,
                            ),
                            Style::default().fg(cyan_link()),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            "RES   ",
                            Style::default().fg(text_dim()),
                        ),
                        Span::styled(
                            truncate_line(
                                tool_res,
                                rect.width.saturating_sub(10) as usize,
                            ),
                            Style::default().fg(green_ok()),
                        ),
                    ]),
                ];
                let card = Paragraph::new(lines)
                    .wrap(Wrap { trim: true })
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(border_color))
                            .style(Style::default().bg(bg_surface())),
                    );
                frame.render_widget(card, *rect);
                view.card_rects.push((*rect, idx));
            }
        }
    }

    // Bottom orchestrator input: typing goes only to the orchestrator session.
    let orch_name = view
        .manifest
        .members
        .get(view.orchestrator_index())
        .map(|m| m.name.as_str())
        .unwrap_or("orchestrator")
        .to_string();
    let orch_session = member_session_id(&view.manifest.name, &orch_name);
    let prompt_display = if view.input.is_empty() {
        format!(" › Message {orch_name} ({orch_session}) — Enter with empty opens selected card")
    } else {
        format!(" › {}▌", view.input)
    };
    let input_box = Paragraph::new(Line::from(Span::styled(
        prompt_display,
        Style::default().fg(if view.input.is_empty() {
            text_dim()
        } else {
            text_primary()
        }),
    )))
    .block(
        Block::default()
            .title(Span::styled(
                format!(" {orch_name} "),
                Style::default()
                    .fg(text_primary())
                    .add_modifier(Modifier::BOLD),
            ))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(text_primary()))
            .style(Style::default().bg(bg_surface())),
    );
    frame.render_widget(input_box, chunks[1]);

    if view.show_board {
        render_team_board_overlay(frame, area, view);
    }
}

fn render_team_board_overlay(frame: &mut Frame, area: Rect, view: &TeamGridView) {
    let w = area.width.saturating_sub(8).min(110);
    let h = area.height.saturating_sub(6).min(36);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    );
    frame.render_widget(Clear, rect);

    let board = read_board(&view.manifest.team_dir);
    let messages = read_messages_log(&view.manifest.team_dir, 40);
    let mut lines = vec![Line::from(Span::styled(
        "══ BOARD.md ══",
        Style::default()
            .fg(text_primary())
            .add_modifier(Modifier::BOLD),
    ))];
    for line in board.lines() {
        lines.push(Line::from(Span::styled(
            line.to_string(),
            Style::default().fg(text_primary()),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "══ RECENT TEAM MESSAGES ══",
        Style::default()
            .fg(text_primary())
            .add_modifier(Modifier::BOLD),
    )));
    if messages.is_empty() {
        lines.push(Line::from(Span::styled(
            "(no messages exchanged yet)",
            Style::default().fg(text_dim()),
        )));
    } else {
        for msg in messages {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("[{}] ", msg.kind),
                    Style::default().fg(cyan_link()),
                ),
                Span::styled(
                    format!("{} -> {}: ", msg.from, msg.to),
                    Style::default()
                        .fg(text_primary())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(msg.body, Style::default().fg(text_primary())),
            ]));
        }
    }

    let overlay = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((view.board_scroll, 0))
        .block(
            Block::default()
                .title(" TEAM BOARD & MESSAGES (Esc/m to close · Up/Down scroll) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(text_primary()))
                .style(Style::default().bg(bg_surface())),
        );
    frame.render_widget(overlay, rect);
}
