use colored::Colorize;
use std::io::{self, Write};
use std::sync::atomic::Ordering;
use std::sync::{LazyLock, Mutex, MutexGuard};

use super::super::render::PROMPT;
use super::consts::{BUSY_HINT, HINT_MIN_ROOM, IDLE_HINT};
use super::metrics::visible_width;
use super::terminal::get_terminal_width;
use super::view::ChatUi;

/// Caret positions keyed by the composer they belong to.
///
/// One `ChatUi` backs each interactive loop, and REPL sessions do not overlap in a
/// process, so a single process-wide slot is enough — the entry left by a previous
/// session is reset the moment its buffer is cleared. Keying by identity keeps a
/// second `ChatUi` (a test, or a reopened session) from inheriting a stale caret.
static INPUT_CARETS: LazyLock<Mutex<(usize, usize)>> =
    LazyLock::new(|| Mutex::new((usize::MAX, 0)));

fn caret_slot(key: usize) -> MutexGuard<'static, (usize, usize)> {
    let mut slot = INPUT_CARETS.lock().unwrap_or_else(|e| e.into_inner());
    if slot.0 != key {
        *slot = (key, usize::MAX);
    }
    slot
}

/// The buffer's caret char index, clamped to the buffer. `None` means unset, which
/// is the end of the line — the classic append behaviour this layer builds on.
fn clamped_caret(buf_len: usize, idx: Option<usize>) -> usize {
    idx.map_or(buf_len, |i| i.min(buf_len))
}

/// The visible window over `buf` for a caret at `cursor` (char index): the run of
/// `room` columns that keeps the caret in view.
///
/// A fitting buffer shows whole, exactly as before. Longer ones keep the old behavior
/// when the caret is at the end (the `…`-prefixed tail), and otherwise window around
/// the caret: far enough back to show the text before it, a character at a time as
/// it walks left, with `…` markers where text is hidden on either side.
fn caret_window(buf: &str, cursor: usize, room: usize) -> String {
    let len = buf.chars().count();
    let cursor = cursor.min(len);
    if len <= room {
        return buf.to_string();
    }
    if cursor == len {
        let keep = room.saturating_sub(1);
        let tail: String = buf.chars().skip(len - keep).collect();
        return format!("…{tail}");
    }
    // Reserve one column for each hidden side. With `room == 0` there is nowhere to
    // put the caret; the `…` alone is the narrowest honest line.
    if room == 0 {
        return "…".to_string();
    }
    let before = cursor.min(room.saturating_sub(1));
    let start = cursor - before;
    let mut lo = if start > 0 { start + 1 } else { start };
    let mut hi = len;
    let budget = room;
    let width_of = |lo: usize, hi: usize, len: usize| -> usize {
        (hi - lo) + usize::from(lo > 0) + usize::from(hi < len)
    };
    while width_of(lo, hi, len) > budget && hi > cursor {
        hi -= 1;
    }
    while width_of(lo, hi, len) > budget && lo < cursor {
        lo += 1;
    }
    let prefix = if lo > 0 { "…" } else { "" };
    let suffix = if hi < len { "…" } else { "" };
    let body: String = buf.chars().skip(lo).take(hi - lo).collect();
    format!("{prefix}{body}{suffix}")
}

/// The char index Ctrl-W keeps: from `idx`, walk back over spaces, then over
/// the word before them. Pure, so the edit is testable without a terminal.
fn delete_word_before_chars(buf: &str, idx: usize) -> usize {
    let prefix: String = buf.chars().take(idx).collect();
    // Trailing spaces first.
    let trimmed = prefix.trim_end_matches(' ');
    let keep = trimmed.chars().count();
    // Then the word itself: everything after the last space.
    let base = match trimmed.rfind(' ') {
        Some(pos) => pos + ' '.len_utf8(),
        None => 0,
    };
    let word_start = trimmed[..base].chars().count();
    word_start.min(keep)
}

/// Collapse a bracketed paste the way the TUI composer does: short single-line
/// pastes stay inline; multi-line or large ones become one `[pasted ~N lines]`
/// chip. `TUI paste_text` in tui/state.rs is the reference; this is the classic
/// REPL's copy, since the attachments the TUI stores have no home here. The
/// follow-up decoder feeds the decoded paste through this at the caret.
pub fn collapsed_paste_text(raw: &str) -> String {
    let cleaned = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed_nl = cleaned.trim_end_matches('\n');
    let newline_count = trimmed_nl.matches('\n').count();
    let is_block = newline_count >= 1 || cleaned.len() > 200;
    if !is_block {
        return cleaned;
    }
    let line_count = (newline_count + 1).max(cleaned.len().div_ceil(100));
    format!("[pasted ~{line_count} lines]")
}

impl ChatUi {
    /// The caret key this composer stores its caret under: its own address.
    fn caret_key(&self) -> usize {
        self as *const Self as usize
    }

    /// The caret's char index in a buffer of `buf_len` chars: the stored caret
    /// clamped to the buffer, or the end of the line when no caret was ever set.
    pub fn caret_index(&self, buf_len: usize) -> usize {
        let slot = caret_slot(self.caret_key());
        let stored = slot.1;
        let idx = if stored == usize::MAX {
            None
        } else {
            Some(stored)
        };
        clamped_caret(buf_len, idx)
    }

    /// Set the caret's char index, clamped to the live buffer's length.
    #[allow(dead_code)]
    pub fn set_caret_index(&self, idx: usize) {
        let buf_len = self
            .input_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .chars()
            .count();
        caret_slot(self.caret_key()).1 = idx.min(buf_len);
    }

    /// Forget the caret: the next read is the end of the line. Used when the
    /// buffer is replaced wholesale (history recall, submit, Escape-clean).
    pub fn reset_caret(&self) {
        caret_slot(self.caret_key()).1 = usize::MAX;
    }

    /// Insert `c` at the caret, leaving the caret right after it.
    pub fn insert_char(&self, c: char) {
        let mut buf = self.input_buf.lock().unwrap_or_else(|e| e.into_inner());
        let len = buf.chars().count();
        let idx = {
            let mut slot = caret_slot(self.caret_key());
            let stored = slot.1;
            let v = clamped_caret(
                len,
                if stored == usize::MAX {
                    None
                } else {
                    Some(stored)
                },
            );
            slot.1 = v;
            v
        };
        let byte = buf
            .char_indices()
            .nth(idx)
            .map(|(b, _)| b)
            .unwrap_or_else(|| buf.len());
        buf.insert(byte, c);
        caret_slot(self.caret_key()).1 = idx + 1;
    }

    /// Insert `text` at the caret, leaving the caret after it. The text is taken
    /// as-is: newlines are the caller's to collapse first.
    pub fn insert_text(&self, text: &str) {
        let mut buf = self.input_buf.lock().unwrap_or_else(|e| e.into_inner());
        let len = buf.chars().count();
        let idx = {
            let mut slot = caret_slot(self.caret_key());
            let stored = slot.1;
            let v = clamped_caret(
                len,
                if stored == usize::MAX {
                    None
                } else {
                    Some(stored)
                },
            );
            slot.1 = v;
            v
        };
        let byte = buf
            .char_indices()
            .nth(idx)
            .map(|(b, _)| b)
            .unwrap_or_else(|| buf.len());
        buf.insert_str(byte, text);
        caret_slot(self.caret_key()).1 = idx + text.chars().count();
    }

    /// Delete the char before the caret (Backspace). No-op at the start.
    pub fn backspace(&self) {
        let mut buf = self.input_buf.lock().unwrap_or_else(|e| e.into_inner());
        let len = buf.chars().count();
        if len == 0 {
            return;
        }
        let idx = {
            let mut slot = caret_slot(self.caret_key());
            let stored = slot.1;
            let v = clamped_caret(
                len,
                if stored == usize::MAX {
                    None
                } else {
                    Some(stored)
                },
            );
            slot.1 = v;
            v
        };
        if idx == 0 {
            return;
        }
        let byte = buf
            .char_indices()
            .nth(idx - 1)
            .map(|(b, _)| b)
            .unwrap_or_else(|| buf.len());
        buf.remove(byte);
        caret_slot(self.caret_key()).1 = idx - 1;
    }

    /// Delete the char at the caret (Delete). No-op at the end.
    pub fn delete_char(&self) {
        let mut buf = self.input_buf.lock().unwrap_or_else(|e| e.into_inner());
        let len = buf.chars().count();
        let idx = {
            let mut slot = caret_slot(self.caret_key());
            let stored = slot.1;
            let v = clamped_caret(
                len,
                if stored == usize::MAX {
                    None
                } else {
                    Some(stored)
                },
            );
            slot.1 = v;
            v
        };
        if idx >= len {
            return;
        }
        let byte = buf
            .char_indices()
            .nth(idx)
            .map(|(b, _)| b)
            .unwrap_or_else(|| buf.len());
        buf.remove(byte);
        caret_slot(self.caret_key()).1 = idx;
    }

    /// Move the caret `delta` chars, clamped to the buffer.
    pub fn move_caret_by(&self, delta: isize) {
        let len = self
            .input_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .chars()
            .count();
        let cur = self.caret_index(len) as isize;
        let next = (cur + delta).clamp(0, len as isize) as usize;
        caret_slot(self.caret_key()).1 = next;
    }

    /// Move the caret to the start (Home / Ctrl-A) or end (End / Ctrl-E) of the line.
    pub fn move_caret_home(&self) {
        caret_slot(self.caret_key()).1 = 0;
    }

    pub fn move_caret_end(&self) {
        let len = self
            .input_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .chars()
            .count();
        caret_slot(self.caret_key()).1 = len;
    }

    /// Ctrl-K: delete from the caret to the end of the line.
    pub fn kill_to_end(&self) {
        let mut buf = self.input_buf.lock().unwrap_or_else(|e| e.into_inner());
        let len = buf.chars().count();
        let idx = self.caret_index(len);
        let byte = buf
            .char_indices()
            .nth(idx)
            .map(|(b, _)| b)
            .unwrap_or_else(|| buf.len());
        buf.truncate(byte);
        caret_slot(self.caret_key()).1 = idx;
    }

    /// Ctrl-U: delete the whole line.
    pub fn kill_line(&self) {
        *self.input_buf.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
        caret_slot(self.caret_key()).1 = 0;
    }

    /// Ctrl-W: delete the word before the caret: trailing spaces first, then the
    /// word itself. `delete_word_before` on the string is the shared implementation.
    pub fn delete_word_before(&self) {
        let mut buf = self.input_buf.lock().unwrap_or_else(|e| e.into_inner());
        let len = buf.chars().count();
        let idx = self.caret_index(len);
        let keep = delete_word_before_chars(&buf, idx);
        let keep_byte = buf
            .char_indices()
            .nth(keep)
            .map(|(b, _)| b)
            .unwrap_or_else(|| buf.len());
        let caret_byte = buf
            .char_indices()
            .nth(idx)
            .map(|(b, _)| b)
            .unwrap_or_else(|| buf.len());
        // Splice out [keep, caret) instead of truncating: text after the caret
        // rides along unchanged.
        buf.replace_range(keep_byte..caret_byte, "");
        caret_slot(self.caret_key()).1 = keep;
    }

    /// The visible slice of `buf` for this composer: the window that keeps the
    /// caret in view. A caller painting a buffer other than the live one (the
    /// slash picker, tests) passes that buffer; the caret is clamped to it, so a
    /// picker buffer that is shorter than the live line still windows sanely.
    pub fn visible_input(&self, buf: &str) -> String {
        let room = get_terminal_width()
            .saturating_sub(PROMPT.chars().count())
            .saturating_sub(1);
        let cursor = self.caret_index(buf.chars().count());
        caret_window(buf, cursor, room)
    }

    /// The visible slice of `buf` with the caret taken as given — the picker's
    /// form, where the caret is always at the end of the filtered line.
    #[allow(dead_code)]
    pub fn visible_input_at(&self, buf: &str, cursor: usize) -> String {
        let room = get_terminal_width()
            .saturating_sub(PROMPT.chars().count())
            .saturating_sub(1);
        caret_window(buf, cursor, room)
    }

    pub fn prompt_row(&self, buf: &str) -> String {
        format!("{}{}", PROMPT.bold().yellow(), self.visible_input(buf))
    }

    #[allow(dead_code)]
    pub fn prompt_row_at(&self, buf: &str, cursor: usize) -> String {
        format!(
            "{}{}",
            PROMPT.bold().yellow(),
            self.visible_input_at(buf, cursor)
        )
    }

    /// Columns from the start of the prompt row to the caret, for the window
    /// `buf` with the stored caret. `caret_back_from_end` is the seat the
    /// painters use; this is its complement for callers that measure absolute.
    #[allow(dead_code)]
    pub(crate) fn caret_column(&self, buf: &str) -> usize {
        let prompt_w = visible_width(&PROMPT.bold().yellow().to_string());
        let caret = self.caret_index(buf.chars().count());
        let room = get_terminal_width()
            .saturating_sub(PROMPT.chars().count())
            .saturating_sub(1);
        let window = caret_window(buf, caret, room);
        let len = buf.chars().count();
        let lo = if len <= room {
            0
        } else if caret >= len {
            len - room.saturating_sub(1)
        } else {
            let before = caret.min(room.saturating_sub(1));
            let start = caret - before;
            if start > 0 {
                start + 1
            } else {
                start
            }
        };
        let vis_caret = usize::from(lo > 0) + caret.saturating_sub(lo);
        let _ = window;
        prompt_w + vis_caret
    }
    /// Mark whether a turn is in flight, so the empty composer's hint can say what is happening.
    ///
    /// Only the hint reads this: it decides between the idle line and the working one. The chat
    /// loop sets it when it spawns a turn and clears it on every path a turn can end by.
    pub fn set_turn_active(&self, active: bool) {
        self.turn_active.store(active, Ordering::SeqCst);
        if active {
            // The first turn brings the transcript, which scrolls the mark away. Settle the
            // shower before that happens.
            self.stop_landing();
        }
    }
    /// Whether a turn is in flight, as far as the composer's hint is concerned.
    pub fn turn_active(&self) -> bool {
        self.turn_active.load(Ordering::SeqCst)
    }
    /// The hint an empty composer shows in a terminal `width` columns wide, if it fits at all.
    ///
    /// `None` when the composer holds text (the line belongs to the user then) or when there is no
    /// room for it: the hint is drawn on the prompt row, so a hint that made the row wrap would
    /// desync every cursor move the in-place repaint makes.
    pub(super) fn hint_for(&self, width: usize, buf: &str) -> Option<String> {
        if !buf.is_empty() {
            return None;
        }
        let room = width
            .saturating_sub(PROMPT.chars().count())
            .saturating_sub(1);
        if room < HINT_MIN_ROOM {
            return None;
        }
        let text = if self.turn_active() {
            BUSY_HINT
        } else {
            IDLE_HINT
        };
        if text.chars().count() <= room {
            return Some(text.to_string());
        }
        let kept: String = text.chars().take(room.saturating_sub(1)).collect();
        Some(format!("{}…", kept))
    }
    /// The prompt row as the composer paints it, plus the visible width of the hint it carries.
    ///
    /// The hint is drawn *after* the caret on purpose: the caller walks the cursor back over it, so
    /// typing starts right after the prompt and the first character simply overwrites the hint.
    /// The width comes back with the row because only the caller knows what it is about to print.
    pub fn prompt_row_drawn(&self, buf: &str) -> (String, usize) {
        let prompt = self.prompt_row(buf);
        match self.hint_for(get_terminal_width(), buf) {
            Some(hint) => {
                let width = visible_width(&hint);
                (format!("{}{}", prompt, hint.dimmed()), width)
            }
            None => (prompt, 0),
        }
    }
    pub fn redraw_input_line(&self) {
        let _paint = self.paint_in_flight();
        if self.is_tui_mode() {
            self.notify_tui();
            return;
        }
        if !self.is_attended || !self.box_drawn.load(Ordering::SeqCst) {
            return;
        }
        if self.modal_active() {
            return;
        }
        let width = get_terminal_width();
        let drawn_width = self
            .drawn_metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|m| m.width)
            .unwrap_or(0);
        if drawn_width != 0 && drawn_width != width {
            self.redraw_box();
            return;
        }
        let buf = self.input_buf.lock().unwrap_or_else(|e| e.into_inner());
        let (row, hint_width) = self.prompt_row_drawn(&buf);
        // The caret sits at its column, not always at the row's end: when the
        // caret is mid-line the rest of the window follows it, and when the
        // hint shows the caret walks back over it. Both are the same move back
        // from the end of the printed row: hint_width + (window chars after caret).
        print!("\r\x1b[K{}", row);
        let back = self.caret_back_from_end(&buf, hint_width);
        if back > 0 {
            print!("\x1b[{back}D");
        }
        let _ = io::stdout().flush();
    }

    /// How far left the caret sits from the end of the printed prompt row: the
    /// hint's width plus the window chars after the caret. Zero at the end with
    /// no hint — the classic seat this builds on.
    fn caret_back_from_end(&self, buf: &str, hint_width: usize) -> usize {
        let caret = self.caret_index(buf.chars().count());
        let room = get_terminal_width()
            .saturating_sub(PROMPT.chars().count())
            .saturating_sub(1);
        let window = caret_window(buf, caret, room);
        let len = buf.chars().count();
        let lo = if len <= room {
            0
        } else if caret >= len {
            len - room.saturating_sub(1)
        } else {
            let before = caret.min(room.saturating_sub(1));
            let start = caret - before;
            if start > 0 {
                start + 1
            } else {
                start
            }
        };
        let before_caret = usize::from(lo > 0) + caret.saturating_sub(lo);
        let after = window.chars().count().saturating_sub(before_caret);
        hint_width + after
    }

    /// Seat the caret after printing a prompt row that already ends at the
    /// caret: walk back over the hint and any windowed text after the caret.
    /// `draw_box` in paint.rs uses the same arithmetic via `caret_back_from_end`.
    #[allow(dead_code)]
    pub(crate) fn caret_back(&self, buf: &str, hint_width: usize) -> usize {
        self.caret_back_from_end(buf, hint_width)
    }

    /// Insert one decoded bracketed paste at the caret, leaving the caret
    /// after it: the classic REPL's `paste_text`. Short single-line pastes go
    /// in verbatim; multi-line or large ones collapse to a `[pasted ~N lines]`
    /// chip via [`collapsed_paste_text`] — the TUI keeps the full text as an
    /// attachment and expands it on submit, but the classic composer has no
    /// attachment store for text, so the chip is literal. Reuses
    /// [`Self::insert_text`] so the caret lands after the insertion either way.
    pub fn paste_text(&self, raw: &str) {
        let collapsed = collapsed_paste_text(raw);
        self.insert_text(&collapsed);
    }
}
