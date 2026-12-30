//! Normal-mode keyboard input handling, shortcuts, and composer editing for the TUI.

use std::io;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use harness_core::HarnessError;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use super::super::super::interactive::state::{Env, Flow};
use super::super::actions::{
    apply_agent_mode, create_new_session, cycle_approvals, interrupt_turn, run_slash_command,
    set_all_process_expanded, submit_composer, sync_approval_level_remote, sync_slash_popup,
};
use super::super::state::{ActiveModal, TuiState};
use super::modals::{close_modal_with_cancel, handle_modal_key};
use super::mouse::{clear_composer_selection, clear_selection};

/// Dismiss the trailing slash-command output turn when idle, returning `true` if one was removed.
pub(crate) fn dismiss_command_output(st: &mut TuiState) -> bool {
    if st.turns.last().is_some_and(|t| t.command_output) {
        st.turns.pop();
        st.turn_meta.truncate(st.turns.len());
        st.settled_cache.clear();
        st.jump_to_latest();
        true
    } else {
        false
    }
}

pub async fn handle_key(
    env: &mut Env<'_>,
    st: &mut TuiState,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    key: KeyEvent,
) -> Result<Flow, HarnessError> {
    // Session switch loading: the conversation is being swapped underneath.
    // Only quit (double Ctrl+C) and resize-safe no-ops pass; everything else
    // is swallowed so a keystroke cannot land in the session about to be
    // replaced. The load itself runs on a background task, so this never
    // blocks waiting — it just waits for the apply arm.
    if st.session_switching.is_some() {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            if let Some(armed) = st.ctrl_c_armed {
                if armed.elapsed().as_secs() < 2 {
                    return Ok(Flow::Break);
                }
            }
            st.ctrl_c_armed = Some(std::time::Instant::now());
        }
        return Ok(Flow::Continue);
    }
    // Copy selected text to clipboard on Ctrl+C or Ctrl+Insert when a selection exists
    if (key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')))
        || (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Insert)
    {
        if let Some(selection) = st.selection {
            if selection.is_range() || st.click_count >= 2 {
                super::mouse::copy_selection_to_clipboard(env, st);
                return Ok(Flow::Continue);
            }
        }
        if super::mouse::composer_selection_range(st).is_some_and(|(a, b)| a < b) {
            super::mouse::copy_composer_selection_to_clipboard(env, st);
            return Ok(Flow::Continue);
        }
    }

    // Ctrl+C always works (interrupt active turn, or double-tap to exit).
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
    {
        if st.active_turn.is_some() || st.remote_turn_active {
            interrupt_turn(env, st).await;
            st.ctrl_c_armed = None;
            return Ok(Flow::Continue);
        }
        if !matches!(st.modal, ActiveModal::None) {
            close_modal_with_cancel(st);
            return Ok(Flow::Continue);
        }
        if let Some(armed) = st.ctrl_c_armed {
            if armed.elapsed().as_secs() < 2 {
                return Ok(Flow::Break);
            }
        }
        st.ctrl_c_armed = Some(std::time::Instant::now());
        return Ok(Flow::Continue);
    }

    // Disarm Ctrl+C exit prompt on any other key. The Esc arm must survive Esc itself,
    // or the second press that confirms the interrupt is never seen.
    st.ctrl_c_armed = None;
    if key.code != KeyCode::Esc {
        st.esc_armed = None;
    }

    // If a modal is active, it owns all keyboard input.
    if !matches!(st.modal, ActiveModal::None) {
        return handle_modal_key(env, st, terminal, key).await;
    }

    // Ctrl+P opens the Command Palette.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('p') {
        st.modal = ActiveModal::CommandPalette {
            query: String::new(),
            selected: 0,
        };
        return Ok(Flow::Continue);
    }

    // Ctrl+B (or Ctrl+Shift+B) opens the Subagents manager.
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && (key.code == KeyCode::Char('b') || key.code == KeyCode::Char('B'))
    {
        super::super::actions::open_subagents_list(env, st).await;
        return Ok(Flow::Continue);
    }

    // Ctrl+D in the free composer moves a blocking foreground command to
    // the background: the running terminal tool detaches its job, tells the
    // agent, and the turn can end while the command keeps running. With
    // nothing to detach it is a no-op with a hint (the drawer's Ctrl+D kill
    // keeps its meaning while a modal owns the keys, above).
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && (key.code == KeyCode::Char('d') || key.code == KeyCode::Char('D'))
    {
        if st.active_turn.is_some() || st.remote_turn_active {
            // The detach signal is process-local to the queue that owns the
            // running tool. In web-only mode that tool runs in the daemon, so
            // forward Ctrl+D there — signalling this process's queue would
            // show "Detaching…" while nothing actually detaches.
            if let Some(bridge) = &env.web_bridge {
                match bridge.request_job_detach(env.session_id).await {
                    Ok(_) => env.ui.set_transient_error(Some(
                        "Detaching the running command to the background…".to_string(),
                    )),
                    Err(error) => env
                        .ui
                        .set_transient_error(Some(format!("Ctrl+D detach failed: {error}"))),
                }
            } else {
                env.bg_queue.request_detach();
                env.ui.set_transient_error(Some(
                    "Detaching the running command to the background…".to_string(),
                ));
            }
        } else {
            env.ui.set_transient_error(Some(
                "Ctrl+D: nothing to detach — no command is running. \
                 (Ctrl+B opens background work; Esc×2 stops a turn.)"
                    .to_string(),
            ));
        }
        return Ok(Flow::Continue);
    }

    // Shift+Tab cycles Agent Mode (`Build` -> `Auto` -> `Plan`).
    if key.code == KeyCode::BackTab {
        apply_agent_mode(env, st, st.mode.cycle());
        return Ok(Flow::Continue);
    }

    // Ctrl+N opens a new session tab.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('n') {
        if let Err(e) = create_new_session(env, st).await {
            env.ui
                .set_transient_error(Some(format!("New session failed: {e}")));
        }
        return Ok(Flow::Continue);
    }

    // Ctrl+Shift+O folds/unfolds the live todo list strip. Must come
    // before plain Ctrl+O: on terminals without kitty enhancement both
    // collapse to Char('o')+CONTROL and this arm simply never fires.
    if is_ctrl_shift_o(&key) {
        env.ui.toggle_todo_collapsed();
        return Ok(Flow::Continue);
    }

    // Ctrl+O toggles thinking/tool expansion (or live tool output tail while running).
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('o') {
        // One key, both views: the process expansion is what decides whether the card that is
        // streaming right now is open, so a running turn toggled only the live tail before and
        // looked like Ctrl+O did nothing at all.
        let expand = !st.process_expanded;
        set_all_process_expanded(st, expand);
        if env.ui.has_live_activity() {
            env.ui.set_live_tool_output_expanded(expand);
        }
        return Ok(Flow::Continue);
    }

    // Ctrl+T toggles the team grid for the team owning this session (or the
    // first registered team). Todos are conversation cards now.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('t') {
        let teams = harness_core::team::list_registered_teams();
        let current = teams
            .iter()
            .find(|m| {
                m.members.iter().any(|mb| {
                    harness_core::team::member_session_id(&m.name, &mb.name) == *env.session_id
                })
            })
            .or_else(|| teams.first());
        match current {
            Some(manifest) => {
                super::super::actions::open_team_grid(env, st, manifest.clone()).await;
            }
            None => env.ui.set_transient_error(Some(
                "No teams registered yet. Create one with /team".to_string(),
            )),
        }
        return Ok(Flow::Continue);
    }

    // Ctrl+V, Ctrl+Shift+V, or Shift+Insert pastes clipboard image (if present) or clipboard text.
    let is_paste = (key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')))
        || (key.modifiers.contains(KeyModifiers::SHIFT) && key.code == KeyCode::Insert);
    if is_paste {
        st.voice_pending_autosend_at = None;
        handle_ctrl_v(env, st);
        return Ok(Flow::Continue);
    }

    // Slash autocomplete popup intercepts navigation & Tab/Enter/Esc.
    let slash_active = !st.slash_popup.dismissed
        && !st.slash_popup.matches.is_empty()
        && st.composer.text.starts_with('/')
        && !st.composer.text.contains('\n')
        && !st.composer.text[1..].contains(' ');

    if slash_active {
        match key.code {
            KeyCode::Up => {
                if st.slash_popup.selected > 0 {
                    st.slash_popup.selected -= 1;
                } else {
                    st.slash_popup.selected = st.slash_popup.matches.len().saturating_sub(1);
                }
                return Ok(Flow::Continue);
            }
            KeyCode::Down => {
                st.slash_popup.selected =
                    (st.slash_popup.selected + 1) % st.slash_popup.matches.len();
                return Ok(Flow::Continue);
            }
            KeyCode::Tab => {
                if let Some(entry) = st.slash_popup.matches.get(st.slash_popup.selected) {
                    if entry.name == "/automation" {
                        st.composer
                            .set_text(harness_scheduler::AUTOMATION_PREFILL.to_string());
                    } else if entry.name == "/plugin" {
                        st.composer
                            .set_text(harness_plugins::PLUGIN_PREFILL.to_string());
                    } else {
                        st.composer.set_text(format!("{} ", entry.name));
                    }
                    sync_slash_popup(env, st);
                }
                return Ok(Flow::Continue);
            }
            KeyCode::Esc => {
                st.slash_popup.dismissed = true;
                return Ok(Flow::Continue);
            }
            KeyCode::Enter
                if !key.modifiers.contains(KeyModifiers::SHIFT)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                if let Some(entry) = st.slash_popup.matches.get(st.slash_popup.selected).cloned() {
                    if entry.name == "/automation" {
                        st.composer
                            .set_text(harness_scheduler::AUTOMATION_PREFILL.to_string());
                        sync_slash_popup(env, st);
                        return Ok(Flow::Continue);
                    }
                    if entry.name == "/plugin" {
                        st.composer
                            .set_text(harness_plugins::PLUGIN_PREFILL.to_string());
                        sync_slash_popup(env, st);
                        return Ok(Flow::Continue);
                    }
                    let is_worker = entry.details.starts_with("Worker · ");
                    let needs_arg =
                        is_worker || matches!(entry.name.as_str(), "/name" | "/goal" | "/fork");
                    if needs_arg && (is_worker || st.composer.text != entry.name) {
                        st.composer.set_text(format!("{} ", entry.name));
                        sync_slash_popup(env, st);
                        return Ok(Flow::Continue);
                    }
                    st.composer.clear();
                    sync_slash_popup(env, st);
                    return run_slash_command(env, st, terminal, &entry.name, &entry.name).await;
                }
            }
            _ => {}
        }
    }

    // Plain Tab cycles the approval level (ask -> auto -> yolo). Modals own
    // Tab above, and the slash popup owns it while completing a command, so
    // this arm only fires in the free composer. Shift+Tab (BackTab, above)
    // still cycles the working mode.
    if key.code == KeyCode::Tab {
        // Silent on success: the approval token by the thinking level shows
        // the new level; only a refused switch surfaces (as a transient error).
        match cycle_approvals(env) {
            Ok(()) => sync_approval_level_remote(env, st),
            Err(e) => env.ui.set_transient_error(Some(e)),
        }
        return Ok(Flow::Continue);
    }

    // Escape clears a text selection first, then interrupts or clears the transient error.
    if key.code == KeyCode::Esc {
        st.voice_pending_autosend_at = None;
        if st.selection.is_some() || st.composer_selection.is_some() {
            clear_selection(st);
            return Ok(Flow::Continue);
        }
        if st.active_turn.is_some() || st.remote_turn_active {
            // A single Esc only arms the interrupt: a turn is expensive to lose, so the
            // second Esc within two seconds is the one that stops it.
            if st.esc_armed.is_some_and(|at| at.elapsed().as_secs() < 2) {
                st.esc_armed = None;
                interrupt_turn(env, st).await;
            } else {
                st.esc_armed = Some(std::time::Instant::now());
            }
        } else if env.ui.transient_error().is_some() {
            env.ui.clear_transient_error();
        } else {
            dismiss_command_output(st);
        }
        return Ok(Flow::Continue);
    }

    // Transcript scrolling keys
    match key.code {
        KeyCode::PageUp => {
            let step = (st.last_rendered_rect.1 as usize / 2).max(4);
            st.scroll_transcript_up(step);
            clear_selection(st);
            return Ok(Flow::Continue);
        }
        KeyCode::PageDown => {
            let step = (st.last_rendered_rect.1 as usize / 2).max(4);
            st.scroll_transcript_down(step);
            clear_selection(st);
            return Ok(Flow::Continue);
        }
        _ => {}
    }

    // Composer editing & submission
    match key.code {
        KeyCode::Enter => {
            st.voice_pending_autosend_at = None;
            if key.modifiers.contains(KeyModifiers::SHIFT)
                || key.modifiers.contains(KeyModifiers::ALT)
            {
                clear_composer_selection(st);
                st.composer.insert_char('\n');
                sync_slash_popup(env, st);
            } else {
                return submit_composer(env, st, terminal).await;
            }
        }
        KeyCode::Backspace => {
            st.voice_pending_autosend_at = None;
            clear_composer_selection(st);
            if key.modifiers.contains(KeyModifiers::CONTROL)
                || key.modifiers.contains(KeyModifiers::ALT)
            {
                st.composer.delete_word_back();
            } else {
                st.composer.backspace();
            }
            sync_slash_popup(env, st);
        }
        KeyCode::Delete => {
            st.voice_pending_autosend_at = None;
            clear_composer_selection(st);
            st.composer.delete();
            sync_slash_popup(env, st);
        }
        KeyCode::Left => {
            clear_composer_selection(st);
            st.composer.move_left()
        }
        KeyCode::Right => {
            clear_composer_selection(st);
            st.composer.move_right()
        }
        KeyCode::Home => {
            clear_composer_selection(st);
            st.composer.move_home()
        }
        KeyCode::End => {
            clear_composer_selection(st);
            st.composer.move_end()
        }
        KeyCode::Up => {
            clear_composer_selection(st);
            if st.composer.is_on_first_line() {
                st.composer.history_prev();
                sync_slash_popup(env, st);
            } else {
                st.composer.move_up_line();
            }
        }
        KeyCode::Down => {
            clear_composer_selection(st);
            if st.composer.is_on_last_line() {
                st.composer.history_next();
                sync_slash_popup(env, st);
            } else {
                st.composer.move_down_line();
            }
        }
        KeyCode::Char(c) => {
            st.voice_pending_autosend_at = None;
            clear_composer_selection(st);
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                match c {
                    'a' => st.composer.move_home(),
                    'e' => st.composer.move_end(),
                    'w' => {
                        st.composer.delete_word_back();
                        sync_slash_popup(env, st);
                    }
                    'u' => {
                        st.composer.clear();
                        sync_slash_popup(env, st);
                    }
                    _ => {}
                }
            } else if key.modifiers.contains(KeyModifiers::ALT) {
                match c {
                    'b' | 'B' => {
                        let target = word_left_cursor(&st.composer.text, st.composer.cursor);
                        st.composer.cursor = target;
                    }
                    'f' | 'F' => {
                        let target = word_right_cursor(&st.composer.text, st.composer.cursor);
                        st.composer.cursor = target;
                    }
                    _ => {}
                }
            } else {
                st.composer.insert_char(c);
                sync_slash_popup(env, st);
            }
        }
        _ => {}
    }

    Ok(Flow::Continue)
}

/// Byte index one word to the left of `cursor`, using the same boundary as
/// `ComposerState::delete_word_back`: skip trailing whitespace, then stop
/// just past the previous whitespace (or at start).
fn word_left_cursor(text: &str, cursor: usize) -> usize {
    let before = &text[..cursor];
    let trimmed_len = before.trim_end().len();
    before[..trimmed_len]
        .rfind(char::is_whitespace)
        .map(|i| i + 1)
        .unwrap_or(0)
}

/// Byte index one word to the right of `cursor`: skip leading whitespace, then move
/// to just past the next whitespace (or to end). Mirrors the left boundary in reverse.
fn word_right_cursor(text: &str, cursor: usize) -> usize {
    let after = &text[cursor..];
    let trimmed_start = after.len() - after.trim_start().len();
    match after[trimmed_start..].find(char::is_whitespace) {
        Some(off) => cursor + trimmed_start + off,
        None => text.len(),
    }
}

fn handle_ctrl_v(env: &Env<'_>, st: &mut TuiState) {
    clear_composer_selection(st);
    let screenshots_dir = crate::commands::clipboard_image::screenshot_dir(env.config);
    let img_err = match crate::commands::clipboard_image::read_clipboard_image(&screenshots_dir) {
        Ok(Some(img)) => {
            st.composer
                .attach_image(img.width, img.height, img.data_url());
            sync_slash_popup(env, st);
            return;
        }
        Ok(None) => None,
        Err(e) => Some(e),
    };
    if let Some(text) = crate::commands::clipboard_image::read_clipboard_text() {
        st.composer.paste_text(&text);
        sync_slash_popup(env, st);
        return;
    }
    if let Some(e) = img_err {
        env.ui
            .set_transient_error(Some(format!("Clipboard paste failed: {e}")));
    } else {
        env.ui.set_transient_error(Some(
            "Clipboard has no image or text to paste (copy a screenshot first; \
             in Windows Terminal use Ctrl+Alt+V — Ctrl+V is the terminal's own paste)."
                .to_string(),
        ));
    }
}

/// Whether `key` is Ctrl+Shift+O (either case for the letter, as terminals report it).
fn is_ctrl_shift_o(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && key.modifiers.contains(KeyModifiers::SHIFT)
        && matches!(key.code, KeyCode::Char('o') | KeyCode::Char('O'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn ctrl_shift_o_is_distinct_from_plain_ctrl_o() {
        let shift_ctrl = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        assert!(is_ctrl_shift_o(&key(KeyCode::Char('o'), shift_ctrl)));
        assert!(is_ctrl_shift_o(&key(KeyCode::Char('O'), shift_ctrl)));
        // Plain Ctrl+O (thinking/tool expansion) must never match: the
        // SHIFT bit is what separates the todo toggle from it.
        assert!(!is_ctrl_shift_o(&key(
            KeyCode::Char('o'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_ctrl_shift_o(&key(
            KeyCode::Char('O'),
            KeyModifiers::CONTROL
        )));
        // Shift alone types a capital O; Ctrl alone is the other binding.
        assert!(!is_ctrl_shift_o(&key(
            KeyCode::Char('O'),
            KeyModifiers::SHIFT
        )));
        assert!(!is_ctrl_shift_o(&key(
            KeyCode::Char('o'),
            KeyModifiers::NONE
        )));
        // Nearby letters with the same modifiers are not this key.
        assert!(!is_ctrl_shift_o(&key(KeyCode::Char('p'), shift_ctrl)));
        assert!(!is_ctrl_shift_o(&key(KeyCode::Char('t'), shift_ctrl)));
    }
}
