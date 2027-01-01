//! Keyboard, mouse, and paste event handling for the TUI.

#[cfg(windows)]
use std::collections::VecDeque;
use std::io;

use crossterm::event::{Event, EventStream, KeyEventKind};
use futures_util::StreamExt;
use harness_core::HarnessError;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use super::super::interactive::state::{Env, Flow};
use super::actions::sync_slash_popup;
use super::state::{ActiveModal, TuiState};

pub mod keys;
pub mod modals;
pub mod mouse;

#[cfg(test)]
mod tests;

pub use keys::handle_key;
#[allow(unused_imports)]
pub use modals::{close_modal_with_cancel, handle_modal_key};
#[allow(unused_imports)]
pub use mouse::{clear_selection, handle_mouse};

/// Terminal event reader shared by the TUI loop.
///
/// On Windows, crossterm delivers ConPTY bracketed-paste markers as individual key
/// events, so this reassembles them into one `Event::Paste`. Other platforms receive
/// the ready-made event and pass it straight through.
pub struct EventReader {
    events: EventStream,
    #[cfg(windows)]
    pending: VecDeque<Event>,
    #[cfg(windows)]
    paste: crate::commands::chat::windows_paste::WindowsPasteAssembler,
}

impl EventReader {
    pub fn new(events: EventStream) -> Self {
        Self {
            events,
            #[cfg(windows)]
            pending: VecDeque::new(),
            #[cfg(windows)]
            paste: crate::commands::chat::windows_paste::WindowsPasteAssembler::new(),
        }
    }

    pub async fn next(&mut self) -> Option<io::Result<Event>> {
        #[cfg(not(windows))]
        {
            self.events.next().await
        }
        #[cfg(windows)]
        {
            loop {
                if let Some(event) = self.pending.pop_front() {
                    return Some(Ok(event));
                }
                let deadline = self.paste.deadline();
                let next = if let Some(deadline) = deadline {
                    tokio::select! {
                        event = self.events.next() => event,
                        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                            let flushed = self.paste.flush_expired(std::time::Instant::now());
                            self.pending.extend(flushed);
                            continue;
                        }
                    }
                } else {
                    self.events.next().await
                };
                match next {
                    Some(Ok(event)) => {
                        let produced = self.paste.feed(event);
                        self.pending.extend(produced);
                    }
                    other => return other,
                }
            }
        }
    }
}

/// Dispatch one terminal event (`Key`, `Mouse`, `Paste`, `Resize`).
pub async fn handle_event(
    env: &mut Env<'_>,
    st: &mut TuiState,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    event: Event,
) -> Result<Flow, HarnessError> {
    match event {
        Event::Key(key) => {
            // Ignore key-release events on terminals with enhanced keyboard reporting.
            if key.kind == KeyEventKind::Release {
                return Ok(Flow::Continue);
            }
            handle_key(env, st, terminal, key).await
        }
        Event::Mouse(mouse) => {
            // While a session switch loads, tab clicks and transcript
            // clicks must not fire into the session being replaced.
            // Resize still flows (ratatui autoresizes on draw).
            if st.session_switching.is_some() {
                return Ok(Flow::Continue);
            }
            handle_mouse(env, st, mouse).await
        }
        Event::Paste(_) if st.session_switching.is_some() => Ok(Flow::Continue),
        Event::Paste(text) => {
            handle_paste(env, st, &text);
            Ok(Flow::Continue)
        }
        Event::Resize(_, _) => {
            // Ratatui autoresizes on draw. Ensure buffer geometry matches the new window
            // size without emitting an ANSI clear sequence that causes screen flicker.
            let _ = terminal.autoresize();
            Ok(Flow::Continue)
        }
        Event::FocusGained | Event::FocusLost => Ok(Flow::Continue),
    }
}

pub fn handle_paste(env: &Env<'_>, st: &mut TuiState, text: &str) {
    let cleaned = text.replace("\r\n", "\n").replace('\r', "\n");
    match &mut st.modal {
        ActiveModal::None => {
            st.composer_selection = None;
            if cleaned.is_empty() {
                let screenshots_dir = crate::commands::clipboard_image::screenshot_dir(env.config);
                match crate::commands::clipboard_image::read_clipboard_image(&screenshots_dir) {
                    Ok(Some(img)) => {
                        st.composer
                            .attach_image(img.width, img.height, img.data_url());
                        sync_slash_popup(env, st);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        env.ui
                            .set_transient_error(Some(format!("Clipboard paste failed: {e}")));
                    }
                }
                return;
            }
            st.composer.paste_text(&cleaned);
            sync_slash_popup(env, st);
        }
        ActiveModal::Onboarding(onboarding) => {
            if onboarding.editing {
                onboarding
                    .input
                    .push_str(cleaned.trim_end_matches(|c| c == '\r' || c == '\n'));
            }
        }
        ActiveModal::CommandPalette { query, selected } => {
            query.push_str(cleaned.trim());
            *selected = 0;
        }
        ActiveModal::SessionPicker {
            query, selected, ..
        } => {
            query.push_str(cleaned.trim());
            *selected = 0;
        }
        ActiveModal::ProviderPicker {
            query, selected, ..
        } => {
            query.push_str(cleaned.trim());
            *selected = 0;
        }
        ActiveModal::ModelPicker {
            query, selected, ..
        } => {
            query.push_str(cleaned.trim());
            *selected = 0;
        }
        ActiveModal::Approval {
            request_id,
            input,
            editing_input,
            ..
        } if *editing_input => {
            input.push_str(cleaned.trim());
            env.approval_activity.notify_one();
        }
        ActiveModal::Clarify {
            request_id,
            custom,
            editing_custom,
            follow_selection,
            ..
        } if *editing_custom => {
            custom.push_str(cleaned.trim());
            *follow_selection = true;
        }
        ActiveModal::Sudo { input, .. } => {
            input.push_str(cleaned.trim());
        }
        ActiveModal::InputModal { value, .. } => {
            value.push_str(cleaned.trim());
        }
        _ => {}
    }
}
