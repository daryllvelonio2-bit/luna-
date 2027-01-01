//! Reassemble bracketed-paste markers from Windows console key events.
//!
//! Crossterm's Windows event source never produces `Event::Paste`: ConPTY feeds the
//! terminal's `ESC[200~ … ESC[201~` markers to the console one character at a time as
//! synthetic key events. Without reassembly a pasted multi-line block arrives as typed
//! characters plus Enter presses, so every pasted line submits the composer as a turn.
//!
//! This state machine consumes that key stream and emits one `Event::Paste` for the body,
//! while releasing ordinary keys unchanged. A lone Escape waits only briefly in case it is
//! the start of a marker; callers flush [`WindowsPasteAssembler::flush_expired`] when its
//! deadline passes.

#![cfg_attr(not(windows), allow(dead_code))]

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

const START_MARKER: &[u8] = b"\x1b[200~";
const END_MARKER: &[u8] = b"\x1b[201~";

/// Short grace window for the remaining bytes of a bracketed marker.
pub(crate) const MARKER_TIMEOUT: Duration = Duration::from_millis(50);

#[derive(Default)]
pub(crate) struct WindowsPasteAssembler {
    state: State,
    since: Option<Instant>,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    StartPrefix {
        buffered: Vec<Event>,
        matched: usize,
    },
    Body {
        text: String,
        end_buffered: Vec<Event>,
        end_matched: usize,
    },
}

impl WindowsPasteAssembler {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Deadline by which an incomplete marker should be treated as ordinary keys.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::StartPrefix { .. } => self.since.map(|t| t + MARKER_TIMEOUT),
            State::Body { end_matched, .. } if end_matched > 0 => {
                self.since.map(|t| t + MARKER_TIMEOUT)
            }
            _ => None,
        }
    }

    /// Consume one crossterm event and return the events ready to dispatch.
    pub(crate) fn feed(&mut self, event: Event) -> Vec<Event> {
        let now = Instant::now();
        let mut out = Vec::new();
        let mut current = Some(event);

        while let Some(ev) = current.take() {
            match std::mem::take(&mut self.state) {
                State::Idle => {
                    if marker_byte(&ev) == Some(0x1b) {
                        self.state = State::StartPrefix {
                            buffered: vec![ev],
                            matched: 1,
                        };
                        self.since = Some(now);
                    } else {
                        out.push(ev);
                    }
                }
                State::StartPrefix {
                    mut buffered,
                    matched,
                } => {
                    if marker_byte(&ev) == Some(START_MARKER[matched]) {
                        buffered.push(ev);
                        if matched + 1 == START_MARKER.len() {
                            self.state = State::Body {
                                text: String::new(),
                                end_buffered: Vec::new(),
                                end_matched: 0,
                            };
                            self.since = None;
                        } else {
                            self.state = State::StartPrefix {
                                buffered,
                                matched: matched + 1,
                            };
                            self.since = Some(now);
                        }
                    } else {
                        out.append(&mut buffered);
                        current = Some(ev);
                    }
                }
                State::Body {
                    mut text,
                    mut end_buffered,
                    mut end_matched,
                } => {
                    if end_matched > 0 && marker_byte(&ev) == Some(END_MARKER[end_matched]) {
                        end_buffered.push(ev);
                        end_matched += 1;
                        if end_matched == END_MARKER.len() {
                            out.push(Event::Paste(text));
                            self.since = None;
                        } else {
                            self.state = State::Body {
                                text,
                                end_buffered,
                                end_matched,
                            };
                            self.since = Some(now);
                        }
                    } else if marker_byte(&ev) == Some(0x1b) {
                        if end_matched > 0 {
                            append_buffered_text(&mut text, &end_buffered);
                            end_buffered.clear();
                        }
                        end_buffered.push(ev);
                        end_matched = 1;
                        self.state = State::Body {
                            text,
                            end_buffered,
                            end_matched,
                        };
                        self.since = Some(now);
                    } else if let Some(ch) = key_text_char(&ev) {
                        if end_matched > 0 {
                            append_buffered_text(&mut text, &end_buffered);
                            end_buffered.clear();
                            end_matched = 0;
                        }
                        text.push(ch);
                        self.since = None;
                        self.state = State::Body {
                            text,
                            end_buffered,
                            end_matched,
                        };
                    } else {
                        if end_matched > 0 {
                            append_buffered_text(&mut text, &end_buffered);
                        }
                        if !text.is_empty() {
                            out.push(Event::Paste(text));
                        }
                        self.since = None;
                        current = Some(ev);
                    }
                }
            }
        }
        out
    }

    /// Release keys held past [`MARKER_TIMEOUT`], or finish a paste whose end marker stalled.
    pub(crate) fn flush_expired(&mut self, now: Instant) -> Vec<Event> {
        let Some(since) = self.since else {
            return Vec::new();
        };
        if now < since + MARKER_TIMEOUT {
            return Vec::new();
        }
        match std::mem::take(&mut self.state) {
            State::Idle => Vec::new(),
            State::StartPrefix { buffered, .. } => {
                self.since = None;
                buffered
            }
            State::Body {
                mut text,
                end_buffered,
                ..
            } => {
                append_buffered_text(&mut text, &end_buffered);
                self.since = None;
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![Event::Paste(text)]
                }
            }
        }
    }
}

fn marker_byte(event: &Event) -> Option<u8> {
    let Event::Key(key) = event else {
        return None;
    };
    key_text_char(event)?;
    if key.kind == KeyEventKind::Release
        || key.modifiers.contains(KeyModifiers::CONTROL)
        || key.modifiers.contains(KeyModifiers::ALT)
    {
        return None;
    }
    match key.code {
        KeyCode::Esc => Some(0x1b),
        KeyCode::Char(c) if c.is_ascii() => Some(c as u8),
        _ => None,
    }
}

fn key_text_char(event: &Event) -> Option<char> {
    let Event::Key(key) = event else {
        return None;
    };
    if key.kind == KeyEventKind::Release
        || key.modifiers.contains(KeyModifiers::CONTROL)
        || key.modifiers.contains(KeyModifiers::ALT)
    {
        return None;
    }
    match key.code {
        KeyCode::Esc => Some('\x1b'),
        KeyCode::Char(c) => Some(if c == '\r' { '\n' } else { c }),
        KeyCode::Enter => Some('\n'),
        KeyCode::Tab | KeyCode::BackTab => Some('\t'),
        _ => None,
    }
}

fn append_buffered_text(text: &mut String, buffered: &[Event]) {
    for event in buffered {
        if let Some(ch) = key_text_char(event) {
            text.push(ch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn marker(bytes: &[u8]) -> Vec<Event> {
        bytes
            .iter()
            .map(|&b| {
                if b == 0x1b {
                    key(KeyCode::Esc)
                } else {
                    key(KeyCode::Char(b as char))
                }
            })
            .collect()
    }

    fn type_text(text: &str) -> Vec<Event> {
        text.chars()
            .map(|c| {
                if c == '\n' {
                    key(KeyCode::Enter)
                } else {
                    key(KeyCode::Char(c))
                }
            })
            .collect()
    }

    fn feed_all(assembler: &mut WindowsPasteAssembler, events: Vec<Event>) -> Vec<Event> {
        let mut out = Vec::new();
        for event in events {
            out.extend(assembler.feed(event));
        }
        out
    }

    #[test]
    fn markers_and_body_collapse_into_one_paste() {
        let mut assembler = WindowsPasteAssembler::new();
        let mut input = marker(START_MARKER);
        input.extend(type_text("one\ntwo"));
        input.extend(marker(END_MARKER));
        let out = feed_all(&mut assembler, input);
        assert_eq!(out, vec![Event::Paste("one\ntwo".to_string())]);
        assert!(assembler.deadline().is_none());
    }

    #[test]
    fn ordinary_typing_passes_through_unchanged() {
        let mut assembler = WindowsPasteAssembler::new();
        let input = type_text("abc");
        let out = feed_all(&mut assembler, input.clone());
        assert_eq!(out, input);
    }

    #[test]
    fn lone_escape_flushes_after_timeout_not_immediately() {
        let mut assembler = WindowsPasteAssembler::new();
        let escape = key(KeyCode::Esc);
        assert!(assembler.feed(escape.clone()).is_empty());
        assert!(assembler.deadline().is_some());
        assert!(assembler.flush_expired(Instant::now()).is_empty());
        let flushed =
            assembler.flush_expired(Instant::now() + MARKER_TIMEOUT + Duration::from_millis(1));
        assert_eq!(flushed, vec![escape]);
    }

    #[test]
    fn mismatched_marker_prefix_releases_buffered_keys_in_order() {
        let mut assembler = WindowsPasteAssembler::new();
        let input = vec![
            key(KeyCode::Esc),
            key(KeyCode::Char('[')),
            key(KeyCode::Char('2')),
            key(KeyCode::Char('x')),
        ];
        let out = feed_all(&mut assembler, input.clone());
        assert_eq!(out, input);
    }
}
