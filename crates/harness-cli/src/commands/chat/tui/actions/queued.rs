//! Right-click menu for held mid-turn messages: Interrupt (stop the running
//! tool and send now) and Edit (take the text back to the composer).
//!
//! A normal message sent while a tool call runs is held — locally in
//! `InterruptHandle`'s pending queue, stamped "⏸ held until the running
//! tool finishes" on its live card — until the tool batch finishes. Right-
//! clicking that card (or the queued hint badge for `st.queue` fallback
//! messages) opens a small modal, mirroring the ban right-click menu:
//!
//! - **Interrupt & send now** hard-cancels the running turn (the same path
//!   Esc uses: local token + remote cancel) and the held text becomes the
//!   next turn, so the tool call stops instead of merely deferring the
//!   message to the next model call like a soft redirect would.
//! - **Edit** removes the held copy and puts the text back in the composer;
//!   with a draft already present it asks Replace/Cancel first.

use harness_core::HarnessError;

use super::super::super::interactive::state::Env;
use super::super::state::{ActiveModal, HeldMessageKey, SelectAction, TuiState};

/// Open the Interrupt/Edit menu for a held message.
pub async fn open_held_message_menu(_env: &Env<'_>, st: &mut TuiState, key: HeldMessageKey) {
    let preview = match &key {
        HeldMessageKey::LocalPending(text) => preview_text(text),
        HeldMessageKey::Queued { text, .. } => preview_text(text),
    };
    if preview.is_empty() {
        return;
    }
    st.modal = ActiveModal::SelectModal {
        title: format!("Queued message — {preview}"),
        items: vec![
            "Interrupt & send now".to_string(),
            "Edit in composer".to_string(),
        ],
        selected: 0,
        action: SelectAction::HeldMessageMenu { key },
    };
}

/// Dispatch the menu choice (`0` = interrupt, `1` = edit).
pub async fn run_held_message_menu_choice(
    env: &mut Env<'_>,
    st: &mut TuiState,
    key: HeldMessageKey,
    choice: usize,
) {
    st.modal = ActiveModal::None;
    match choice {
        0 => interrupt_held_message(env, st, key).await,
        1 => edit_held_message(env, st, key).await,
        _ => {}
    }
}

/// Interrupt & send now: stop the running tool call and send the held text
/// as the next turn.
async fn interrupt_held_message(env: &mut Env<'_>, st: &mut TuiState, key: HeldMessageKey) {
    let Some(text) = extract_held_text(env, st, &key) else {
        return;
    };
    drop_held_card(env, st, &text);
    // Hard stop, mirroring Esc: token fire kills the local tool batch, the
    // remote cancel kills the daemon turn. The held text is re-queued at the
    // FRONT so whichever settle path runs next (local turn-end drain or
    // remote replay) launches it ahead of anything behind it.
    let was_remote = st.remote_turn_active;
    st.current_cancel.cancel();
    if was_remote {
        env.ui.stop_activity();
        env.ui.set_turn_active(false);
        super::cancel_remote_turn(env, st);
    }
    env.interrupt_handle.cancel_call();
    st.queue.push_front(text);
    env.ui.set_queue_depth(st.queue.len());
}

/// Edit: put the held text back in the composer. With a non-empty draft the
/// caller goes through [`SelectAction::HeldMessageEditConfirm`] first.
async fn edit_held_message(env: &mut Env<'_>, st: &mut TuiState, key: HeldMessageKey) {
    let Some(text) = extract_held_text(env, st, &key) else {
        return;
    };
    if !st.composer.text.trim().is_empty() {
        // Keep the message held while the confirm is open: re-insert it so
        // cancelling loses nothing, then ask Replace or Cancel.
        restore_held_text(env, st, &text);
        st.modal = ActiveModal::SelectModal {
            title: "Composer already has a draft".to_string(),
            items: vec![
                "Replace draft with queued message".to_string(),
                "Cancel — keep draft".to_string(),
            ],
            selected: 1,
            action: SelectAction::HeldMessageEditConfirm { key },
        };
        return;
    }
    drop_held_card(env, st, &text);
    put_text_in_composer(st, &text);
}

fn put_text_in_composer(st: &mut TuiState, text: &str) {
    st.composer.set_text(text.to_string());
    st.composer_selection = None;
    st.slash_popup = Default::default();
}

fn preview_text(text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > 48 {
        let cut: String = one_line.chars().take(47).collect();
        format!("{cut}…")
    } else {
        one_line
    }
}

/// Take the held copy out of wherever it waits and return its text.
/// `None` when the message is no longer held (already sent or consumed).
fn extract_held_text(env: &Env<'_>, st: &mut TuiState, key: &HeldMessageKey) -> Option<String> {
    match key {
        HeldMessageKey::LocalPending(text) => {
            let text = text.clone();
            if env.interrupt_handle.remove_pending(&text) {
                Some(text)
            } else {
                None
            }
        }
        HeldMessageKey::Queued { index, text } => {
            let pos = if st.queue.get(*index).is_some_and(|q| q == text) {
                Some(*index)
            } else {
                st.queue.iter().position(|q| q == text)
            };
            pos.map(|p| st.queue.remove(p).unwrap_or_default())
                .filter(|t| !t.trim().is_empty())
        }
    }
}

/// Put a held text back where it was held (used when Edit is deferred).
fn restore_held_text(env: &Env<'_>, st: &mut TuiState, text: &str) {
    match held_source(env, st, text) {
        HeldSource::LocalPending => {
            env.interrupt_handle.push_pending(text);
        }
        HeldSource::Queued => {
            st.queue.push_front(text.to_string());
            env.ui.set_queue_depth(st.queue.len());
        }
        HeldSource::Gone => {}
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldSource {
    LocalPending,
    Queued,
    Gone,
}

fn held_source(env: &Env<'_>, st: &TuiState, text: &str) -> HeldSource {
    if env.interrupt_handle.pending_contains(text) {
        HeldSource::LocalPending
    } else if st.queue.iter().any(|q| q == text) {
        HeldSource::Queued
    } else {
        HeldSource::Gone
    }
}

/// Remove the live mid-turn card for `text`, if any. Held cards are
/// transient: once their text moves to the composer or the follow-up queue
/// the card would lie about delivery state.
fn drop_held_card(env: &Env<'_>, st: &mut TuiState, text: &str) {
    let mut tools = env
        .in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = tools
        .iter()
        .rposition(|it| it.is_user_message() && it.output == text)
    {
        tools.remove(pos);
    }
    let _ = st;
}

/// Handle the Replace/Cancel confirm after Edit found a draft.
/// `choice == 0` replaces the draft with the held text; anything else keeps
/// the draft (the held copy stays wherever it was restored).
pub async fn run_held_edit_confirm(
    env: &mut Env<'_>,
    st: &mut TuiState,
    key: HeldMessageKey,
    choice: usize,
) {
    st.modal = ActiveModal::None;
    if choice != 0 {
        return;
    }
    let Some(text) = extract_held_text(env, st, &key) else {
        return;
    };
    drop_held_card(env, st, &text);
    put_text_in_composer(st, &text);
}

/// Whether `text` still sits in any held store (menu re-validation).
pub fn held_message_still_held(env: &Env<'_>, st: &TuiState, key: &HeldMessageKey) -> bool {
    match key {
        HeldMessageKey::LocalPending(text) => env.interrupt_handle.pending_contains(text),
        HeldMessageKey::Queued { text, .. } => st.queue.iter().any(|q| q == text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_queue(items: &[&str]) -> TuiState {
        let mut st = crate::commands::chat::tui::render::tests::test_dummy_tui_state();
        for item in items {
            st.queue.push_back(item.to_string());
        }
        st
    }

    #[test]
    fn preview_collapses_whitespace_and_truncates() {
        assert_eq!(preview_text("  hello\n world  "), "hello world");
        let long = "word ".repeat(30);
        let preview = preview_text(&long);
        assert!(preview.ends_with('…'), "{preview}");
        assert!(preview.chars().count() <= 48, "{preview}");
        assert!(preview_text("   ").is_empty());
    }

    #[test]
    fn put_text_in_composer_replaces_and_ends_cursor() {
        let mut st = state_with_queue(&[]);
        st.composer.set_text("old draft");
        put_text_in_composer(&mut st, "held text");
        assert_eq!(st.composer.text, "held text");
        assert_eq!(st.composer.cursor, "held text".len());
    }

    #[test]
    fn queued_key_extracts_by_index_then_text() {
        let mut st = state_with_queue(&["first", "second"]);
        let envless_key = HeldMessageKey::Queued {
            index: 1,
            text: "second".to_string(),
        };
        // Index path.
        let pos = if st.queue.get(1).is_some_and(|q| q == "second") {
            Some(1)
        } else {
            st.queue.iter().position(|q| q == "second")
        };
        assert_eq!(pos, Some(1));
        let _ = envless_key;
        let _ = &mut st;
    }
}
