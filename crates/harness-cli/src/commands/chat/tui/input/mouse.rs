//! Mouse event handling, clicks, drag selection, and auto-scrolling for the TUI.

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use harness_core::HarnessError;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::super::interactive::state::{Env, Flow};
use super::super::actions::{
    create_new_session, open_ban_context_menu, open_session_picker, switch_to_session,
    sync_slash_popup,
};
use super::super::render::subagents::{
    drawer_click_index, drawer_visible_jobs, drawer_visible_subs,
};
use super::super::render::{
    filtered_models, filtered_palette_items, filtered_providers, filtered_sessions,
};
use super::super::state::{
    ActiveModal, DrawerTab, LiveThinkingView, SelectAction, TabHitTarget, TextSelection,
    TranscriptClickTarget, TuiState,
};
use super::modals::close_modal_with_cancel;

/// Right-click ban target for a settled transcript tool box: resolve a
/// `ToggleTurnTools(turn_idx, group_idx)` hit to that item's shell command.
/// `group_idx` counts only tool items (thinking/prose excluded), mirroring
/// the settled-turn renderer.
fn settled_tool_command(
    turns: &[crate::commands::chat::render::TurnRecord],
    turn_idx: usize,
    group_idx: usize,
) -> Option<String> {
    turns
        .get(turn_idx)
        .and_then(|turn| {
            turn.tool_items
                .iter()
                .filter(|item| !item.is_thinking() && !item.is_assistant_text())
                .nth(group_idx)
        })
        .and_then(|item| {
            item.arguments
                .as_ref()
                .and_then(|args| args.get("command"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
}

pub async fn handle_mouse(
    env: &mut Env<'_>,
    st: &mut TuiState,
    mouse: MouseEvent,
) -> Result<Flow, HarnessError> {
    // A blocking modal owns the pointer: drop any in-flight drag selection
    // so its highlight never survives behind the modal.
    if !matches!(st.modal, ActiveModal::None) {
        st.composer_selection = None;
        st.selection = None;
        st.pending_transcript_click = None;
    }
    st.pointer = Some((mouse.column, mouse.row));
    if !matches!(st.modal, ActiveModal::None) {
        match mouse.kind {
            MouseEventKind::ScrollUp => match &mut st.modal {
                ActiveModal::CommandPalette { selected, .. }
                | ActiveModal::SessionPicker { selected, .. }
                | ActiveModal::ProviderPicker { selected, .. }
                | ActiveModal::ModelPicker { selected, .. }
                | ActiveModal::ThinkingPicker { selected, .. }
                | ActiveModal::McpList { selected, .. }
                | ActiveModal::SkillsList { selected, .. } => {
                    *selected = selected.saturating_sub(1);
                }
                ActiveModal::TextModal { scroll, .. }
                | ActiveModal::DiffViewer { scroll, .. }
                | ActiveModal::SubagentInspector { scroll, .. }
                | ActiveModal::Help { scroll } => {
                    *scroll = scroll.saturating_sub(3);
                }
                ActiveModal::JobInspector { scroll, follow, .. } => {
                    *scroll = scroll.saturating_sub(3);
                    *follow = false;
                }
                ActiveModal::TeamGrid => {
                    if let Some(view) = st.team_grid.as_mut() {
                        if view.show_board {
                            view.board_scroll = view.board_scroll.saturating_sub(3);
                        }
                    }
                }
                ActiveModal::Settings(ref mut s) => {
                    s.scroll = s.scroll.saturating_sub(3);
                }
                ActiveModal::SubagentsModal {
                    selected,
                    selected_sub,
                    selected_job,
                    items,
                    jobs,
                    tab,
                    active_only,
                    ..
                } => {
                    let count = drawer_visible_count(items, jobs, *tab, *active_only);
                    let current = match *tab {
                        DrawerTab::Subagents => *selected_sub,
                        _ => *selected_job,
                    };
                    let next = if count == 0 {
                        0
                    } else {
                        current.saturating_sub(1).min(count.saturating_sub(1))
                    };
                    match tab {
                        DrawerTab::Subagents => *selected_sub = next,
                        _ => *selected_job = next,
                    }
                    *selected = next;
                }
                ActiveModal::Clarify {
                    request_id: _,
                    scroll,
                    follow_selection,
                    ..
                } => {
                    *scroll = scroll.saturating_sub(3);
                    *follow_selection = false;
                }
                ActiveModal::Approval {
                    request_id: _,
                    reply,
                    reply_scroll,
                    diff_scroll,
                    ..
                } => {
                    if reply.is_some() {
                        *reply_scroll = reply_scroll.saturating_sub(3);
                    } else {
                        *diff_scroll = diff_scroll.saturating_sub(3);
                    }
                }
                _ => {}
            },
            MouseEventKind::ScrollDown => match &mut st.modal {
                ActiveModal::CommandPalette { query, selected } => {
                    let count = filtered_palette_items(query).len();
                    if count > 0 {
                        *selected = (*selected + 1).min(count.saturating_sub(1));
                    }
                }
                ActiveModal::SessionPicker {
                    query,
                    sessions,
                    selected,
                } => {
                    let count = filtered_sessions(sessions, query).len();
                    if count > 0 {
                        *selected = (*selected + 1).min(count.saturating_sub(1));
                    }
                }
                ActiveModal::ProviderPicker {
                    query,
                    items,
                    selected,
                    ..
                } => {
                    let count = filtered_providers(items, query).len();
                    if count > 0 {
                        *selected = (*selected + 1).min(count.saturating_sub(1));
                    }
                }
                ActiveModal::ModelPicker {
                    query,
                    items,
                    selected,
                    ..
                } => {
                    let count = filtered_models(items, query).len();
                    if count > 0 {
                        *selected = (*selected + 1).min(count.saturating_sub(1));
                    }
                }
                ActiveModal::ThinkingPicker { selected, .. } => {
                    *selected = (*selected + 1).min(6);
                }
                ActiveModal::SubagentsModal {
                    selected,
                    selected_sub,
                    selected_job,
                    items,
                    jobs,
                    tab,
                    active_only,
                    ..
                } => {
                    let count = drawer_visible_count(items, jobs, *tab, *active_only);
                    let current = match *tab {
                        DrawerTab::Subagents => *selected_sub,
                        _ => *selected_job,
                    };
                    let next = if count == 0 {
                        0
                    } else {
                        (current + 1).min(count.saturating_sub(1))
                    };
                    match tab {
                        DrawerTab::Subagents => *selected_sub = next,
                        _ => *selected_job = next,
                    }
                    *selected = next;
                }
                ActiveModal::McpList { entries, selected } => {
                    *selected = (*selected + 1).min(entries.len().saturating_sub(1));
                }
                ActiveModal::SkillsList { entries, selected } => {
                    *selected = (*selected + 1).min(entries.len().saturating_sub(1));
                }
                ActiveModal::TextModal { lines, scroll, .. }
                | ActiveModal::DiffViewer { lines, scroll, .. } => {
                    let max_s = lines.len().saturating_sub(1);
                    *scroll = (*scroll + 3).min(max_s);
                }
                ActiveModal::SubagentInspector { scroll, .. } => {
                    *scroll += 3;
                }
                ActiveModal::JobInspector { scroll, follow, .. } => {
                    *scroll += 3;
                    *follow = false;
                }
                ActiveModal::TeamGrid => {
                    if let Some(view) = st.team_grid.as_mut() {
                        if view.show_board {
                            view.board_scroll = view.board_scroll.saturating_add(3);
                        }
                    }
                }
                ActiveModal::Settings(ref mut s) => {
                    s.scroll = s.scroll.saturating_add(3);
                }
                ActiveModal::Help { scroll } => {
                    *scroll += 3;
                }
                ActiveModal::Clarify {
                    request_id: _,
                    scroll,
                    follow_selection,
                    ..
                } => {
                    *scroll = scroll.saturating_add(3);
                    *follow_selection = false;
                }
                ActiveModal::Approval {
                    request_id: _,
                    reply,
                    reply_scroll,
                    diff_scroll,
                    ..
                } => {
                    if reply.is_some() {
                        *reply_scroll += 3;
                    } else {
                        *diff_scroll += 3;
                    }
                }
                _ => {}
            },
            MouseEventKind::Down(MouseButton::Left)
                if matches!(st.modal, ActiveModal::TeamGrid) =>
            {
                super::super::actions::team_grid_click(st, mouse.column, mouse.row);
            }
            MouseEventKind::Down(MouseButton::Left)
                if matches!(st.modal, ActiveModal::Settings(_)) =>
            {
                crate::commands::chat::tui::settings_view::handle_settings_click(
                    env,
                    st,
                    mouse.column,
                    mouse.row,
                )
                .await;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(r) = st.modal_rect {
                    if mouse.column < r.x
                        || mouse.column >= r.x + r.width
                        || mouse.row < r.y
                        || mouse.row >= r.y + r.height
                    {
                        // Approval/Clarify/Sudo block a daemon turn on a
                        // oneshot: an outside click is not a decision, so
                        // it must never synthesize Deny/cancel. Dismissive
                        // pickers keep their outside-click close.
                        if !matches!(
                            st.modal,
                            ActiveModal::Approval { .. }
                                | ActiveModal::Clarify { .. }
                                | ActiveModal::Sudo { .. }
                        ) {
                            close_modal_with_cancel(st);
                        }
                    } else if matches!(
                        st.modal,
                        ActiveModal::SubagentsModal { .. } | ActiveModal::SubagentInspector { .. }
                    ) {
                        // Drawer clicks: tab bar row switches tab; list rows move the cursor.
                        let rel_row = mouse.row - r.y;
                        if let ActiveModal::SubagentInspector {
                            items,
                            current_idx,
                            scroll,
                            ..
                        } = &mut st.modal
                        {
                            if rel_row >= 1 {
                                if let Some(idx) = drawer_click_index(
                                    rel_row as usize,
                                    *current_idx,
                                    r.height,
                                    items.len(),
                                ) {
                                    *current_idx = idx;
                                    *scroll = usize::MAX;
                                }
                            }
                        } else if let ActiveModal::SubagentsModal {
                            tab,
                            selected,
                            selected_sub,
                            selected_job,
                            items,
                            jobs,
                            active_only,
                        } = &mut st.modal
                        {
                            if rel_row == 1 {
                                let rel_col = mouse.column - r.x;
                                *tab = if rel_col < 12 {
                                    DrawerTab::Subagents
                                } else if rel_col < 22 {
                                    DrawerTab::Shell
                                } else {
                                    DrawerTab::Terminals
                                };
                                *selected = match *tab {
                                    DrawerTab::Subagents => *selected_sub,
                                    _ => *selected_job,
                                };
                            } else if rel_row >= 3 {
                                let idx = drawer_click_index(
                                    rel_row as usize,
                                    *selected,
                                    r.height,
                                    match *tab {
                                        DrawerTab::Subagents => {
                                            drawer_visible_subs(items, *active_only).len()
                                        }
                                        _ => drawer_visible_jobs(jobs, *tab, *active_only).len(),
                                    },
                                );
                                if let Some(idx) = idx {
                                    match tab {
                                        DrawerTab::Subagents => *selected_sub = idx,
                                        _ => *selected_job = idx,
                                    }
                                    *selected = idx;
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        return Ok(Flow::Continue);
    }
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            st.scroll_transcript_up(3);
            clear_selection(st);
        }
        MouseEventKind::ScrollDown => {
            st.scroll_transcript_down(3);
            clear_selection(st);
        }
        MouseEventKind::Down(MouseButton::Right) => {
            // Queued-count hint badge: right-click acts on the first queued
            // message (the same row the count names). Checked before the
            // transcript so the composer row never falls through to a
            // transcript target at the same coordinates.
            if let Some(hb) = st.hint_hit_boxes.iter().find(|hb| {
                mouse.row == hb.y && mouse.column >= hb.x_start && mouse.column < hb.x_end
            }) {
                if matches!(hb.target, TranscriptClickTarget::OpenHeldQueueMenu) {
                    if let Some(text) = st.queue.front().cloned() {
                        let key = super::super::state::HeldMessageKey::Queued { index: 0, text };
                        super::super::actions::open_held_message_menu(env, st, key).await;
                    }
                    return Ok(Flow::Continue);
                }
            }
            let (tx, ty, tw, th) = st.transcript_area;
            let in_transcript = tw > 0
                && th > 0
                && mouse.column >= tx
                && mouse.column < tx.saturating_add(tw)
                && mouse.row >= ty
                && mouse.row < ty.saturating_add(th);
            if in_transcript {
                // Held mid-turn cards push a right-click target per line
                // alongside their left-click toggle target; prefer it here
                // so the menu opens instead of falling through to ban.
                let held_text = st
                    .transcript_hit_boxes
                    .iter()
                    .filter(|hb| {
                        hb.y == mouse.row && mouse.column >= hb.x_start && mouse.column < hb.x_end
                    })
                    .find_map(|hb| match &hb.target {
                        TranscriptClickTarget::OpenHeldMessageMenu(text) => Some(text.clone()),
                        _ => None,
                    });
                if let Some(text) = held_text {
                    let key = super::super::state::HeldMessageKey::LocalPending(text);
                    super::super::actions::open_held_message_menu(env, st, key).await;
                    return Ok(Flow::Continue);
                }
                let target = st
                    .transcript_hit_boxes
                    .iter()
                    .find(|hb| {
                        hb.y == mouse.row && mouse.column >= hb.x_start && mouse.column < hb.x_end
                    })
                    .map(|hb| hb.target.clone());
                if let Some(TranscriptClickTarget::ToggleLiveToolStep(step_idx)) = target {
                    let command = env
                        .in_flight_tools
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(step_idx)
                        .and_then(|item| {
                            item.arguments
                                .as_ref()
                                .and_then(|args| args.get("command"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        });
                    if let Some(command) = command {
                        open_ban_context_menu(env, st, command).await;
                    }
                } else if let Some(TranscriptClickTarget::ToggleTurnTools(turn_idx, group_idx)) =
                    target
                {
                    // Settled tool boxes: same ban menu as the running card.
                    let command = settled_tool_command(&st.turns, turn_idx, group_idx);
                    if let Some(command) = command {
                        open_ban_context_menu(env, st, command).await;
                    }
                }
            }
        }
        MouseEventKind::Down(MouseButton::Left) if mouse.row == 0 => {
            clear_selection(st);
            let hit = st
                .hit_boxes
                .iter()
                .find(|hb| mouse.column >= hb.x_start && mouse.column < hb.x_end)
                .map(|hb| hb.target.clone());
            if let Some(target) = hit {
                match target {
                    TabHitTarget::OverflowButton => {
                        open_session_picker(env, st).await;
                    }
                    TabHitTarget::DeleteSession(id) => {
                        let title = st
                            .tabs
                            .iter()
                            .find(|t| t.id == id)
                            .map(|t| t.title.clone())
                            .unwrap_or_else(|| id.clone());
                        st.modal = ActiveModal::ConfirmModal {
                            title: "Delete session?".to_string(),
                            lines: vec![
                                "This permanently deletes the session and its history.".to_string(),
                                String::new(),
                                format!("  Session: {title}"),
                                format!("  Id:      {id}"),
                                String::new(),
                                "This cannot be undone. Cancel keeps the session.".to_string(),
                            ],
                            // Default to Cancel: Enter must not delete by accident.
                            selected: 1,
                            action: SelectAction::DeleteSessionConfirm { id, title },
                        };
                    }
                    TabHitTarget::Session(id) => {
                        if let Err(e) = switch_to_session(env, st, &id).await {
                            env.ui
                                .set_transient_error(Some(format!("Session switch failed: {e}")));
                        }
                    }
                    TabHitTarget::NewSession => {
                        if let Err(e) = create_new_session(env, st).await {
                            env.ui
                                .set_transient_error(Some(format!("New session failed: {e}")));
                        }
                    }
                }
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            // Hint-row badge (subagent count): same action as Ctrl+B,
            // fired on mouse-up via the pending-transcript-click slot so a
            // drag starting on the badge still ends as a click, not a toggle.
            if let Some(hb) = st
                .hint_hit_boxes
                .iter()
                .find(|hb| {
                    mouse.row == hb.y && mouse.column >= hb.x_start && mouse.column < hb.x_end
                })
                .map(|hb| hb.target.clone())
            {
                st.pending_transcript_click = Some(hb);
                st.composer_selection = None;
                return Ok(Flow::Continue);
            }
            let attachment = st
                .composer_hit_boxes
                .iter()
                .find(|hit| {
                    mouse.row == hit.y && mouse.column >= hit.x_start && mouse.column < hit.x_end
                })
                .map(|hit| hit.token.clone());
            if let Some(token) = attachment {
                st.composer.remove_attachment(&token);
                st.composer_selection = None;
                clear_selection(st);
            } else {
                begin_left_down(env, st, mouse);
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            extend_composer_selection(st, mouse);
            extend_selection(st, mouse);
        }
        MouseEventKind::Moved => {
            // Pointer-only move: `st.pointer` was updated at handler entry;
            // the event loop redraws so hover washes follow the cursor.
        }
        MouseEventKind::Up(MouseButton::Left) => {
            finish_left_up(env, st).await;
        }
        MouseEventKind::Down(MouseButton::Middle) => {
            let (cx, cy, cw, ch) = st.composer_input_area;
            if cw > 0
                && ch > 0
                && mouse.column >= cx
                && mouse.column < cx + cw
                && mouse.row >= cy
                && mouse.row < cy + ch
            {
                st.composer_selection = None;
                if let Some(text) = crate::commands::clipboard_image::read_primary_text()
                    .or_else(crate::commands::clipboard_image::read_clipboard_text)
                {
                    st.composer.paste_text(&text);
                    sync_slash_popup(env, st);
                }
            }
        }
        _ => {}
    }
    Ok(Flow::Continue)
}

fn drawer_visible_count(
    items: &[super::super::state::SubagentUiEntry],
    jobs: &[harness_core::tasks::JobSummary],
    tab: DrawerTab,
    active_only: bool,
) -> usize {
    match tab {
        DrawerTab::Subagents => drawer_visible_subs(items, active_only).len(),
        DrawerTab::Shell | DrawerTab::Terminals => {
            drawer_visible_jobs(jobs, tab, active_only).len()
        }
    }
}

pub fn clear_selection(st: &mut TuiState) {
    st.selection = None;
    st.pending_transcript_click = None;
    st.composer_selection = None;
}

fn begin_left_down(env: &Env<'_>, st: &mut TuiState, mouse: MouseEvent) {
    let now = std::time::Instant::now();
    let is_multi = if let Some((last_time, last_c, last_r)) = st.last_click {
        now.duration_since(last_time).as_millis() <= 400
            && (mouse.column as i32 - last_c as i32).abs() <= 1
            && mouse.row == last_r
    } else {
        false
    };
    if is_multi {
        st.click_count = (st.click_count % 3) + 1;
    } else {
        st.click_count = 1;
    }
    st.last_click = Some((now, mouse.column, mouse.row));

    let (cx, cy, cw, ch) = st.composer_input_area;
    if cw > 0
        && ch > 0
        && mouse.column >= cx
        && mouse.column < cx + cw
        && mouse.row >= cy
        && mouse.row < cy + ch
    {
        let target_line = (mouse.row - cy) as usize + st.composer_scroll_off;
        let target_col = (mouse.column - cx) as usize;
        let max_w = (st.composer_area.2 as usize).saturating_sub(4).max(12);
        let byte = cursor_byte_from_coords(&st.composer.text, target_line, target_col, max_w);
        st.composer.cursor = byte;
        st.selection = None;
        st.pending_transcript_click = None;
        if st.click_count == 2 {
            // Double-click: select the word under the pointer and copy it.
            let line_bounds = composer_line_bounds(&st.composer.text, byte);
            let (ws, we) = find_word_bounds(
                &st.composer.text[line_bounds.0..line_bounds.1],
                byte_col_in_line(&st.composer.text, line_bounds.0, byte),
            );
            if we > ws {
                let b0 = line_bounds.0
                    + byte_at_col(&st.composer.text[line_bounds.0..line_bounds.1], ws);
                let b1 = line_bounds.0
                    + byte_at_col(&st.composer.text[line_bounds.0..line_bounds.1], we);
                st.composer_selection = Some((b0, b1, true));
                copy_composer_selection_to_clipboard(env, st);
            } else {
                st.composer_selection = Some((byte, byte, true));
            }
        } else if st.click_count == 3 {
            let line_bounds = composer_line_bounds(&st.composer.text, byte);
            st.composer_selection = Some((line_bounds.0, line_bounds.1, true));
            copy_composer_selection_to_clipboard(env, st);
        } else {
            // Single click: place the cursor and arm a potential drag
            // (anchor at the click byte; Drag extends it, Up with no
            // movement just leaves the cursor placed).
            st.composer_selection = Some((byte, byte, true));
        }
        return;
    }

    let (tx, ty, tw, th) = st.transcript_area;
    let in_transcript = tw > 0
        && th > 0
        && mouse.column >= tx
        && mouse.column < tx.saturating_add(tw)
        && mouse.row >= ty
        && mouse.row < ty.saturating_add(th);

    let hit = st
        .transcript_hit_boxes
        .iter()
        .find(|hb| hb.y == mouse.row && mouse.column >= hb.x_start && mouse.column < hb.x_end)
        .map(|hb| hb.target.clone());

    if in_transcript {
        let line = st.transcript_start + (mouse.row - ty) as usize;
        let column = (mouse.column - tx) as usize;
        let line_text = st
            .transcript_visible_text
            .get((mouse.row - ty) as usize)
            .cloned()
            .unwrap_or_default();

        if st.click_count == 2 {
            let (start_col, end_col) = find_word_bounds(&line_text, column);
            st.selection = Some(TextSelection {
                anchor: (line, start_col),
                cursor: (line, end_col.saturating_sub(1)),
                dragging: true,
            });
            st.pending_transcript_click = None;
            copy_selection_to_clipboard(env, st);
            return;
        } else if st.click_count == 3 {
            let line_w = line_text.width().max(1);
            st.selection = Some(TextSelection {
                anchor: (line, 0),
                cursor: (line, line_w.saturating_sub(1)),
                dragging: false,
            });
            st.pending_transcript_click = None;
            copy_selection_to_clipboard(env, st);
            return;
        }

        st.selection = None;
        st.pending_transcript_click = hit;
    } else {
        st.selection = None;
        st.pending_transcript_click = hit;
        if st.pending_transcript_click.is_none() {
            clear_selection(st);
        }
    }
}

/// Byte range `(start, end)` of the logical (`\n`-separated) line holding `byte`.
pub fn composer_line_bounds(text: &str, byte: usize) -> (usize, usize) {
    let byte = byte.min(text.len());
    let start = text[..byte].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = text[byte..]
        .find('\n')
        .map(|off| byte + off)
        .unwrap_or(text.len());
    (start, end)
}

/// Byte offset (relative to `line`) of the first char starting at or after cell `col`.
pub fn byte_at_col(line: &str, col: usize) -> usize {
    let mut cell = 0usize;
    for (off, ch) in line.char_indices() {
        if cell >= col {
            return off;
        }
        cell += ch.width().unwrap_or(0);
    }
    line.len()
}

/// Cell column of `byte` within its logical line.
pub fn byte_col_in_line(text: &str, line_start: usize, byte: usize) -> usize {
    text[line_start..byte.min(text.len())].width()
}

/// Ordered `(start, end)` byte range of the composer selection, if any.
pub fn composer_selection_range(st: &TuiState) -> Option<(usize, usize)> {
    let (a, b, _) = st.composer_selection?;
    let start = a.min(b).min(st.composer.text.len());
    let end = a.max(b).min(st.composer.text.len());
    Some((start, end))
}

pub fn copy_composer_selection_to_clipboard(env: &Env<'_>, st: &mut TuiState) {
    let Some((start, end)) = composer_selection_range(st) else {
        return;
    };
    if start >= end {
        return;
    }
    let selected = st.composer.text[start..end].to_string();
    if selected.is_empty() {
        return;
    }
    match crate::commands::clipboard_image::write_clipboard_text(&selected) {
        Ok(()) => {
            let chars = selected.chars().count();
            let noun = if chars == 1 {
                "character"
            } else {
                "characters"
            };
            st.selection_notice = Some((
                format!("Copied {chars} {noun} to clipboard"),
                std::time::Instant::now(),
            ));
        }
        Err(e) => env
            .ui
            .set_transient_error(Some(format!("Copy failed: {e}"))),
    }
}

fn extend_composer_selection(st: &mut TuiState, mouse: MouseEvent) {
    let Some((anchor, _, dragging)) = st.composer_selection else {
        return;
    };
    if !dragging {
        return;
    }
    let (cx, cy, cw, ch) = st.composer_input_area;
    if cw == 0 || ch == 0 {
        return;
    }
    let row = mouse.row.clamp(cy, cy + ch - 1);
    let col = (mouse.column.saturating_sub(cx)) as usize;
    let target_line = (row - cy) as usize + st.composer_scroll_off;
    let max_w = (st.composer_area.2 as usize).saturating_sub(4).max(12);
    let byte = cursor_byte_from_coords(&st.composer.text, target_line, col, max_w);
    st.composer_selection = Some((anchor, byte, true));
    if anchor != byte {
        st.pending_transcript_click = None;
    }
}

fn extend_selection(st: &mut TuiState, mouse: MouseEvent) {
    let (tx, ty, tw, th) = st.transcript_area;
    if tw == 0 || th == 0 {
        return;
    }
    let Some(mut selection) = st.selection else {
        return;
    };
    if !selection.dragging {
        return;
    }

    if mouse.row < ty && st.scroll_from_bottom < st.max_scroll {
        st.scroll_transcript_up(1);
        st.transcript_start = st.transcript_start.saturating_sub(1);
    } else if mouse.row >= ty.saturating_add(th) && st.scroll_from_bottom > 0 {
        st.scroll_transcript_down(1);
        st.transcript_start = st.transcript_start.saturating_add(1);
    }

    let row = mouse.row.clamp(ty, ty.saturating_add(th).saturating_sub(1));
    let column = mouse
        .column
        .clamp(tx, tx.saturating_add(tw).saturating_sub(1));
    selection.cursor = (
        st.transcript_start + (row - ty) as usize,
        (column - tx) as usize,
    );
    if selection.is_range() {
        st.pending_transcript_click = None;
    }
    st.selection = Some(selection);
}

pub async fn finish_left_up(env: &mut Env<'_>, st: &mut TuiState) {
    // Composer drag: copy a non-empty range on release and keep it
    // highlighted (dragging=false); a zero-length click just placed the
    // cursor, so drop the armed anchor.
    if let Some((a, b, dragging)) = st.composer_selection {
        if dragging {
            if a != b {
                copy_composer_selection_to_clipboard(env, st);
                st.composer_selection = Some((a.min(b), a.max(b), false));
                st.pending_transcript_click = None;
            } else if st.click_count < 2 {
                st.composer_selection = None;
            }
            // click_count >= 2 already copied in begin_left_down; keep the
            // selection visible with dragging cleared.
            if let Some((a2, b2, _)) = st.composer_selection {
                if a2 != b2 {
                    st.composer_selection = Some((a2.min(b2), a2.max(b2), false));
                }
            }
            if st.pending_transcript_click.is_some() && a == b {
                // Fall through: a plain composer click never arms a
                // transcript target, so nothing to dispatch.
            }
            return;
        }
        return;
    }
    let Some(selection) = st.selection else {
        if let Some(target) = st.pending_transcript_click.take() {
            apply_transcript_click(env, st, target).await;
        }
        return;
    };

    if !selection.dragging {
        return;
    }

    if selection.is_range() || st.click_count >= 2 {
        copy_selection_to_clipboard(env, st);
        st.selection = Some(TextSelection {
            dragging: false,
            ..selection
        });
        st.pending_transcript_click = None;
    } else {
        st.selection = None;
        if let Some(target) = st.pending_transcript_click.take() {
            apply_transcript_click(env, st, target).await;
        }
    }
}

pub fn copy_selection_to_clipboard(env: &Env<'_>, st: &mut TuiState) {
    let Some(selection) = st.selection else {
        return;
    };
    if selection.is_range() || st.click_count >= 2 {
        let text = selection_text(st, selection);
        if !text.is_empty() {
            match crate::commands::clipboard_image::write_clipboard_text(&text) {
                Ok(()) => {
                    let chars = text.chars().count();
                    let noun = if chars == 1 {
                        "character"
                    } else {
                        "characters"
                    };
                    st.selection_notice = Some((
                        format!("Copied {chars} {noun} to clipboard"),
                        std::time::Instant::now(),
                    ));
                }
                Err(e) => env
                    .ui
                    .set_transient_error(Some(format!("Copy failed: {e}"))),
            }
        }
    }
}

pub async fn apply_transcript_click(
    env: &Env<'_>,
    st: &mut TuiState,
    target: TranscriptClickTarget,
) {
    match target {
        TranscriptClickTarget::OpenSubagents => {
            super::super::actions::open_subagents_list(env, st).await;
        }
        TranscriptClickTarget::OpenHeldMessageMenu(text) => {
            let key = super::super::state::HeldMessageKey::LocalPending(text);
            super::super::actions::open_held_message_menu(env, st, key).await;
        }
        TranscriptClickTarget::OpenHeldQueueMenu => {
            if let Some(text) = st.queue.front().cloned() {
                let key = super::super::state::HeldMessageKey::Queued { index: 0, text };
                super::super::actions::open_held_message_menu(env, st, key).await;
            }
        }
        TranscriptClickTarget::OpenSubagent(id) => {
            super::super::actions::open_subagent_inspector(env, st, &id).await;
        }
        TranscriptClickTarget::ToggleTurnThinking(idx, step_idx) => {
            if !st.expanded_thinking.remove(&(idx, step_idx)) {
                st.expanded_thinking.insert((idx, step_idx));
            }
        }
        TranscriptClickTarget::ToggleTurnProcess(idx) => {
            if st.process_expanded {
                if !st.collapsed_turns.remove(&idx) {
                    st.collapsed_turns.insert(idx);
                }
            } else if !st.expanded_turns.remove(&idx) {
                st.expanded_turns.insert(idx);
            }
        }
        TranscriptClickTarget::ToggleTurnTools(idx, group_idx) => {
            if !st.expanded_tools.remove(&(idx, group_idx)) {
                st.expanded_tools.insert((idx, group_idx));
            }
        }
        TranscriptClickTarget::ToggleLiveThinkingStep(step_idx) => {
            if !st.expanded_live_thinking.remove(&step_idx) {
                st.expanded_live_thinking.insert(step_idx);
            }
        }
        TranscriptClickTarget::ToggleLiveToolStep(step_idx) => {
            // A step that is still running also owns the live tail in ChatUi (shared with
            // Ctrl+O). Keep the two in step so one click expands the header and the tail
            // together, and a click after Ctrl+O collapses instead of re-expanding.
            let is_running = env
                .in_flight_tools
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(step_idx)
                .is_some_and(|item| {
                    !item.is_thinking()
                        && !item.is_assistant_text()
                        && !item.is_user_message()
                        && item.result_formatted.is_empty()
                });
            let was_open = st.expanded_live_tools.contains(&step_idx)
                || (is_running && env.ui.live_tool_output_expanded());
            if was_open {
                st.expanded_live_tools.remove(&step_idx);
            } else {
                st.expanded_live_tools.insert(step_idx);
            }
            if is_running {
                env.ui.set_live_tool_output_expanded(!was_open);
            }
        }
        TranscriptClickTarget::ToggleLiveThinking => {
            st.live_thinking_view = match st.live_thinking_view {
                LiveThinkingView::Tail => LiveThinkingView::Expanded,
                LiveThinkingView::Expanded => LiveThinkingView::Collapsed,
                LiveThinkingView::Collapsed => LiveThinkingView::Expanded,
            };
        }
        TranscriptClickTarget::JumpToLatest => {
            st.jump_to_latest();
            clear_selection(st);
        }
        TranscriptClickTarget::CopyCodeBlock(code) => {
            let line_noun = {
                let lines = code.lines().count().max(1);
                if lines == 1 {
                    "1 line".to_string()
                } else {
                    format!("{lines} lines")
                }
            };
            match crate::commands::clipboard_image::write_clipboard_text(&code) {
                Ok(()) => {
                    st.selection_notice = Some((
                        format!("Copied {line_noun} to clipboard"),
                        std::time::Instant::now(),
                    ));
                }
                Err(e) => env
                    .ui
                    .set_transient_error(Some(format!("Copy failed: {e}"))),
            }
            clear_selection(st);
        }
    }
}

pub fn selection_text(st: &TuiState, selection: TextSelection) -> String {
    let ((start_line, start_col), (end_line, end_col)) = selection.bounds();
    let width = st.transcript_area.2 as usize;
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut first = true;

    for line_idx in start_line..=end_line {
        let line_text: Option<String> =
            if let Some(vis_idx) = line_idx.checked_sub(st.transcript_start) {
                st.transcript_visible_text
                    .get(vis_idx)
                    .cloned()
                    .or_else(|| {
                        if line_idx < st.settled_cache.lines.len() {
                            Some(super::super::render::line_plain_text(
                                &st.settled_cache.lines[line_idx],
                            ))
                        } else {
                            None
                        }
                    })
            } else if line_idx < st.settled_cache.lines.len() {
                Some(super::super::render::line_plain_text(
                    &st.settled_cache.lines[line_idx],
                ))
            } else {
                None
            };
        let Some(line) = line_text else {
            continue;
        };
        let from = if line_idx == start_line { start_col } else { 0 };
        let to = if line_idx == end_line {
            end_col.saturating_add(1)
        } else {
            width
        }
        .min(width);
        if !first {
            out.push('\n');
        }
        first = false;
        out.push_str(&slice_cells(&line, from, to));
    }
    out
}

pub fn find_word_bounds(text: &str, target_col: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let mut chars_with_cols = Vec::new();
    let mut col = 0usize;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        let start = col;
        col += w;
        chars_with_cols.push((ch, start, col));
    }
    if chars_with_cols.is_empty() {
        return (0, 0);
    }
    let target_idx = chars_with_cols
        .iter()
        .position(|&(_, start, end)| target_col >= start && target_col < end)
        .unwrap_or(chars_with_cols.len().saturating_sub(1));

    let (target_char, _, _) = chars_with_cols[target_idx];
    let is_word_char =
        |c: char| c.is_alphanumeric() || c == '_' || c == '-' || c == '/' || c == '.' || c == ':';
    let target_is_word = is_word_char(target_char);

    let mut left = target_idx;
    while left > 0 {
        let (c, _, _) = chars_with_cols[left - 1];
        if is_word_char(c) == target_is_word && !c.is_whitespace() {
            left -= 1;
        } else {
            break;
        }
    }

    let mut right = target_idx;
    while right + 1 < chars_with_cols.len() {
        let (c, _, _) = chars_with_cols[right + 1];
        if is_word_char(c) == target_is_word && !c.is_whitespace() {
            right += 1;
        } else {
            break;
        }
    }

    (chars_with_cols[left].1, chars_with_cols[right].2)
}

/// Clear the composer drag selection (typing/cursor moves/submit like a
/// normal text field). Byte offsets are re-clamped on render, so an empty
/// or out-of-range selection simply highlights nothing.
pub fn clear_composer_selection(st: &mut TuiState) {
    st.composer_selection = None;
}

pub fn cursor_byte_from_coords(
    text: &str,
    target_line: usize,
    target_col: usize,
    max_width: usize,
) -> usize {
    let width = max_width.max(8);
    let mut current_line = 0usize;
    let mut byte_pos = 0usize;

    for (raw_idx, raw_line) in text.split('\n').enumerate() {
        if raw_idx > 0 {
            byte_pos += 1;
        }
        if raw_line.is_empty() {
            if current_line == target_line {
                return byte_pos;
            }
            current_line += 1;
            continue;
        }
        let mut cur_w = 0usize;
        for ch in raw_line.chars() {
            let ch_len = ch.len_utf8();
            let cw = ch.width().unwrap_or(0);
            if cur_w + cw > width && cur_w > 0 {
                if current_line == target_line {
                    return byte_pos;
                }
                current_line += 1;
                cur_w = 0;
            }
            if current_line == target_line && cur_w + cw > target_col {
                return byte_pos;
            }
            cur_w += cw;
            byte_pos += ch_len;
        }
        if current_line == target_line {
            return byte_pos;
        }
        current_line += 1;
    }
    byte_pos
}

#[cfg(test)]
pub fn selection_text_from(
    visible_text: &[String],
    transcript_start: usize,
    width: usize,
    selection: TextSelection,
) -> String {
    let ((start_line, start_col), (end_line, end_col)) = selection.bounds();
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut first = true;

    for line_idx in start_line..=end_line {
        let Some(visible_idx) = line_idx.checked_sub(transcript_start) else {
            continue;
        };
        let Some(line) = visible_text.get(visible_idx) else {
            continue;
        };
        let from = if line_idx == start_line { start_col } else { 0 };
        let to = if line_idx == end_line {
            end_col.saturating_add(1)
        } else {
            width
        }
        .min(width);
        if !first {
            out.push('\n');
        }
        first = false;
        out.push_str(&slice_cells(line, from, to));
    }
    out
}

pub fn slice_cells(text: &str, from_col: usize, to_col: usize) -> String {
    if to_col <= from_col {
        return String::new();
    }
    let mut out = String::new();
    let mut col = 0usize;
    for ch in text.chars() {
        let width = ch.width().unwrap_or(0);
        if width == 0 {
            if col >= from_col && col <= to_col {
                out.push(ch);
            }
            continue;
        }
        if col >= to_col {
            break;
        }
        if col + width > from_col && col < to_col {
            out.push(ch);
        }
        col += width;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::settled_tool_command;
    use crate::commands::chat::render::{TurnProcessItem, TurnRecord};
    use std::time::Duration;

    fn tool_item(name: &str, args: serde_json::Value) -> TurnProcessItem {
        TurnProcessItem {
            tool_name: name.to_string(),
            call_formatted: name.to_string(),
            result_formatted: "✔ ok".to_string(),
            diff_lines: Vec::new(),
            output: String::new(),
            output_dropped: 0,
            arguments: Some(args),
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }
    }

    #[test]
    fn settled_tool_command_skips_thinking_and_prose_groups() {
        let turn = TurnRecord {
            user_query: "q".to_string(),
            reasoning: None,
            tools: Vec::new(),
            tool_items: vec![
                TurnProcessItem::thinking("a thought"),
                tool_item("read_file", serde_json::json!({ "path": "a.rs" })),
                TurnProcessItem::assistant_text("some prose"),
                tool_item("terminal", serde_json::json!({ "command": "cargo test" })),
            ],
            duration: Duration::from_secs(1),
            reply: "r".to_string(),
            command_output: false,
            stats: None,
        };
        let turns = vec![turn];
        // Group 0 is the read_file call: no `command` argument, so no ban.
        assert_eq!(settled_tool_command(&turns, 0, 0), None);
        // Group 1 is the settled terminal box: its command bans.
        assert_eq!(
            settled_tool_command(&turns, 0, 1).as_deref(),
            Some("cargo test")
        );
        assert_eq!(settled_tool_command(&turns, 0, 2), None);
        assert_eq!(settled_tool_command(&turns, 9, 1), None);
    }
}
