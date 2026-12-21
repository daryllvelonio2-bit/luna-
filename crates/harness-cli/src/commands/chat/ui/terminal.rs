use dialoguer::console::Term;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Ask the terminal to bracket pastes (`ESC[200~ … ESC[201~`) instead of delivering
/// them line by line, so a paste's newlines insert text instead of submitting
/// each line. Written on raw-mode acquire and taken back on drop, beside the
/// termios itself — a session that ends without acquiring never asks. A terminal
/// that does not know the sequence ignores it, which costs nothing: pastes then
/// arrive the classic way.
fn write_bracketed_paste(on: bool) {
    let sequence: &[u8] = if on { b"\x1b[?2004h" } else { b"\x1b[?2004l" };
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(sequence);
    let _ = stdout.flush();
}

/// Holds the terminal in raw mode for the whole interactive session, restoring the original
/// settings when dropped.
#[cfg(unix)]
pub struct RawTerminal {
    fd: libc::c_int,
    original: libc::termios,
}

/// Holds the terminal in raw mode for the whole interactive session, restoring the original
/// settings when dropped. The Windows console has no termios; crossterm's console API owns it.
#[cfg(windows)]
pub struct RawTerminal;

#[cfg(unix)]
impl RawTerminal {
    /// Returns `None` when stdin is not a terminal, or when termios is unavailable.
    pub fn acquire() -> Option<Self> {
        if !std::io::stdin().is_terminal() {
            return None;
        }
        let fd = libc::STDIN_FILENO;
        let mut current = std::mem::MaybeUninit::<libc::termios>::uninit();
        if unsafe { libc::tcgetattr(fd, current.as_mut_ptr()) } != 0 {
            return None;
        }
        let original = unsafe { current.assume_init() };
        let mut raw = original;
        unsafe { libc::cfmakeraw(&mut raw) };
        // Keep output post-processing so `\n` still returns the carriage, and keep ISIG so
        // Ctrl-C stays a signal — the CLI routes it into the key channel itself.
        raw.c_oflag = original.c_oflag;
        raw.c_lflag |= libc::ISIG;
        if unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, &raw) } != 0 {
            return None;
        }
        // The raw mode is set; bracket pastes beside it, so a multi-line paste
        // arrives as one `ESC[200~ … ESC[201~` instead of a submitted line per
        // newline. The decoder in `chat/keys.rs` recognises the markers — until
        // it does, they are consumed as an unknown sequence and the paste rides
        // the classic line-by-line path below.
        write_bracketed_paste(true);
        Some(Self { fd, original })
    }
}

#[cfg(windows)]
impl RawTerminal {
    /// Returns `None` when stdin is not a terminal, or when the console cannot enter raw mode.
    pub fn acquire() -> Option<Self> {
        if !std::io::stdin().is_terminal() {
            return None;
        }
        crossterm::terminal::enable_raw_mode().ok().map(|_| {
            write_bracketed_paste(true);
            Self
        })
    }
}

#[cfg(unix)]
impl Drop for RawTerminal {
    fn drop(&mut self) {
        write_bracketed_paste(false);
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSADRAIN, &self.original);
        }
    }
}

#[cfg(windows)]
impl Drop for RawTerminal {
    fn drop(&mut self) {
        write_bracketed_paste(false);
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// Decode the body of a bracketed paste: `ESC[200~` … `ESC[201~`.
///
/// The decoder in `chat/keys.rs` owns the byte stream; this is the pure half it
/// needs once the markers are recognised — strip the terminator, keep the body
/// verbatim (newlines included; collapsing is `collapsed_paste_text`'s job).
/// Returns the pasted text and the byte count consumed from `buf`, or `None`
/// when the terminator has not arrived yet and more bytes are needed.
pub fn decode_bracketed_paste(buf: &[u8]) -> Option<(String, usize)> {
    const START: &[u8] = b"\x1b[200~";
    const END: &[u8] = b"\x1b[201~";
    if !buf.starts_with(START) {
        return None;
    }
    let body = &buf[START.len()..];
    let pos = body.windows(END.len()).position(|w| w == END)?;
    let text = String::from_utf8_lossy(&body[..pos]).into_owned();
    Some((text, START.len() + pos + END.len()))
}

pub fn get_terminal_width() -> usize {
    Term::stdout()
        .size_checked()
        .map(|(_, w)| w as usize)
        .filter(|&w| w > 0)
        .unwrap_or(80)
}

pub fn get_terminal_height() -> usize {
    Term::stdout()
        .size_checked()
        .map(|(h, _)| h as usize)
        .filter(|&h| h > 0)
        .unwrap_or(24)
}

/// Counts one paint as running until it is dropped.
pub(super) struct PaintInFlight(pub(super) Arc<AtomicUsize>);

impl Drop for PaintInFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::decode_bracketed_paste;

    #[test]
    fn bracketed_paste_keeps_newlines_and_reports_consumed() {
        let (text, consumed) = decode_bracketed_paste(b"\x1b[200~one\ntwo\x1b[201~").unwrap();
        assert_eq!(text, "one\ntwo");
        assert_eq!(consumed, "\x1b[200~one\ntwo\x1b[201~".len());
    }

    #[test]
    fn bracketed_paste_waits_for_the_terminator() {
        assert!(decode_bracketed_paste(b"\x1b[200~one\ntwo").is_none());
        assert!(decode_bracketed_paste(b"\x1b[200~one\x1b[20").is_none());
        assert!(decode_bracketed_paste(b"plain text").is_none());
    }
}
