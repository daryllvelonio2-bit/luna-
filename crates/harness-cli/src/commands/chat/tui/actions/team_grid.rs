//! Team grid actions inside the main TUI loop.
//!
//! Opening the grid, selecting a card (existing `switch_to_session`), and
//! sending to the orchestrator (existing composer/submit path through the
//! daemon bridge). No team runtimes, no duplicate turn logic.

use harness_core::team::{
    member_session_id, read_all_member_states, send_team_message, TeamManifest,
};

use super::super::interactive::state::{Env, Flow};
use super::super::state::{ActiveModal, TeamGridView, TuiState};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use harness_core::HarnessError;
use std::io;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

/// Open (or refresh) the team grid for `manifest` over the current session.
pub async fn open_team_grid(env: &mut Env<'_>, st: &mut TuiState, manifest: TeamManifest) {
    let states = read_all_member_states(&manifest);
    let selected = manifest
        .members
        .iter()
        .position(|m| m.is_orchestrator)
        .unwrap_or(0)
        .min(states.len().saturating_sub(1));
    let view = TeamGridView {
        manifest,
        states,
        selected,
        input: String::new(),
        input_cursor: 0,
        show_board: false,
        board_scroll: 0,
        card_rects: Vec::new(),
    };
    st.team_grid = Some(view);
    st.modal = ActiveModal::TeamGrid { selected };
    let _ = env;
}

/// Handle keys while the team grid owns input (called from `handle_modal_key`).
pub async fn handle_team_grid_key(
    env: &mut Env<'_>,
    st: &mut TuiState,
    key: KeyEvent,
) -> Result<Flow, HarnessError> {
    // Board overlay owns keys while open (matches old grid/board split).
    let board_open = st
        .team_grid
        .as_ref()
        .is_some_and(|v| v.show_board);
    if board_open {
        match key.code {
            KeyCode::Esc | KeyCode::Char('m') | KeyCode::Char('q') => {
                if let Some(view) = st.team_grid.as_mut() {
                    view.show_board = false;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(view) = st.team_grid.as_mut() {
                    view.board_scroll = view.board_scroll.saturating_add(1);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(view) = st.team_grid.as_mut() {
                    view.board_scroll = view.board_scroll.saturating_sub(1);
                }
            }
            _ => {}
        }
        return Ok(Flow::Continue);
    }

    // Ctrl+M toggles board (also plain `m` with empty input, below).
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('m') {
        if let Some(view) = st.team_grid.as_mut() {
            view.show_board = !view.show_board;
            view.board_scroll = 0;
        }
        return Ok(Flow::Continue);
    }

    let Some(view) = st.team_grid.as_mut() else {
        st.modal = ActiveModal::None;
        return Ok(Flow::Continue);
    };
    let count = view.states.len().max(1);
    let cols = if view.manifest.members.len() >= 3 { 3 } else { 2usize.min(count) };

    match key.code {
        KeyCode::Esc => {
            if !view.input.is_empty() {
                view.input.clear();
                view.input_cursor = 0;
                let sel = view.selected;
                st.modal = ActiveModal::TeamGrid { selected: sel };
            } else {
                st.modal = ActiveModal::None;
            }
        }
        KeyCode::Tab | KeyCode::Right => {
            view.selected = (view.selected + 1) % count;
            let sel = view.selected;
            st.modal = ActiveModal::TeamGrid { selected: sel };
        }
        KeyCode::BackTab | KeyCode::Left => {
            view.selected = (view.selected + count - 1) % count;
            let sel = view.selected;
            st.modal = ActiveModal::TeamGrid { selected: sel };
        }
        KeyCode::Down => {
            view.selected = (view.selected + cols).min(count - 1);
            let sel = view.selected;
            st.modal = ActiveModal::TeamGrid { selected: sel };
        }
        KeyCode::Up => {
            view.selected = view.selected.saturating_sub(cols);
            let sel = view.selected;
            st.modal = ActiveModal::TeamGrid { selected: sel };
        }
        KeyCode::Char('m') if view.input.is_empty() => {
            view.show_board = true;
            view.board_scroll = 0;
            let sel = view.selected;
            st.modal = ActiveModal::TeamGrid { selected: sel };
        }
        KeyCode::Char('q') if view.input.is_empty() => {
            st.modal = ActiveModal::None;
            return Ok(Flow::Break);
        }
        KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let idx = view.selected;
            let sid = view
                .manifest
                .members
                .get(idx)
                .map(|m| member_session_id(&view.manifest.name, &m.name));
            st.modal = ActiveModal::None;
            if let Some(sid) = sid {
                super::switch_to_session(env, st, &sid).await?;
            }
        }
        KeyCode::Backspace => {
            if view.input_cursor > 0 && view.input_cursor <= view.input.len() {
                let prev = view.input[..view.input_cursor]
                    .char_indices()
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                view.input.drain(prev..view.input_cursor);
                view.input_cursor = prev;
            }
            let sel = view.selected;
            st.modal = ActiveModal::TeamGrid { selected: sel };
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            view.input.insert(view.input_cursor, c);
            view.input_cursor += c.len_utf8();
            let sel = view.selected;
            st.modal = ActiveModal::TeamGrid { selected: sel };
        }
        KeyCode::Enter => {
            let text = view.input.trim().to_string();
            if text.is_empty() {
                // Open selected member's normal session.
                let idx = view.selected;
                let sid = view
                    .manifest
                    .members
                    .get(idx)
                    .map(|m| member_session_id(&view.manifest.name, &m.name));
                st.modal = ActiveModal::None;
                if let Some(sid) = sid {
                    super::switch_to_session(env, st, &sid).await?;
                }
            } else {
                // Talk only to the orchestrator, through the daemon (normal
                // send path; wake/steer handled daemon-side).
                let orch_idx = view.orchestrator_index();
                let orch = view.manifest.members.get(orch_idx).cloned();
                let manifest = view.manifest.clone();
                view.input.clear();
                view.input_cursor = 0;
                let sel = view.selected;
                st.modal = ActiveModal::TeamGrid { selected: sel };
                if let Some(member) = orch {
                    let _ = send_team_message(&manifest, "user", &member.name, "user", &text);
                    let sid = member_session_id(&manifest.name, &member.name);
                    if let Some(bridge) = &env.web_bridge {
                        let mode = if st.remote_turn_active {
                            "steer"
                        } else {
                            ""
                        };
                        if let Err(err) =
                            bridge.send_message(&sid, text, Vec::new(), mode).await
                        {
                            env.ui.set_transient_error(Some(format!(
                                "Team send to {} failed: {err}",
                                member.name
                            )));
                        }
                    } else {
                        env.ui.set_transient_error(Some(
                            "Team send needs the luna web daemon (web-only mode).".to_string(),
                        ));
                    }
                }
            }
        }
        _ => {
            let sel = view.selected;
            st.modal = ActiveModal::TeamGrid { selected: sel };
        }
    }
    Ok(Flow::Continue)
}

/// Grid click handling: select on click, open on double-click handled by the
/// caller mapping (single click selects; Enter opens). Returns `true` when
/// the click hit a card.
pub(crate) fn team_grid_click(st: &mut TuiState, column: u16, row: u16) -> bool {
    let Some(view) = st.team_grid.as_mut() else {
        return false;
    };
    if view.show_board {
        return false;
    }
    for (rect, idx) in view.card_rects.iter().copied() {
        if column >= rect.x
            && column < rect.x + rect.width
            && row >= rect.y
            && row < rect.y + rect.height
        {
            view.selected = idx;
            st.modal = ActiveModal::TeamGrid { selected: idx };
            return true;
        }
    }
    false
}

#[allow(dead_code)]
fn _terminal_type(_t: &Terminal<CrosstermBackend<io::Stdout>>) {}
