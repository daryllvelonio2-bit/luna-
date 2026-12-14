//! Exclusive per-session lock for Terminal TUI instances.
//!
//! Ensures at most one terminal TUI can open a given `session_id` at a time,
//! while allowing `luna web` and mobile/browser clients to view and interact
//! with that same session simultaneously.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use harness_core::HarnessError;

/// Advisory OS file lock guarding one session in a terminal TUI.
///
/// Automatically released by the kernel if the process exits or crashes.
pub(crate) struct TuiSessionLock {
    file: File,
    session_id: String,
}

impl std::fmt::Debug for TuiSessionLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TuiSessionLock")
            .field("session_id", &self.session_id)
            .finish()
    }
}

fn lock_file_path(runtime_dir: &Path, session_id: &str) -> PathBuf {
    let safe: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    runtime_dir.join("locks").join(format!("tui-{safe}.lock"))
}

impl TuiSessionLock {
    /// Acquire an exclusive non-blocking lock for `session_id` under `runtime_dir`.
    ///
    /// Returns a clear [`HarnessError::Validation`] if another terminal TUI
    /// currently holds the lock for this session.
    pub fn acquire(runtime_dir: &Path, session_id: &str) -> Result<Self, HarnessError> {
        let path = lock_file_path(runtime_dir, session_id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                HarnessError::Io(format!(
                    "failed to create TUI lock directory {}: {e}",
                    parent.display()
                ))
            })?;
        }

        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| {
                HarnessError::Io(format!(
                    "failed to open TUI session lock {}: {e}",
                    path.display()
                ))
            })?;

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EWOULDBLOCK)
                    || err.raw_os_error() == Some(libc::EAGAIN)
                {
                    let mut pid_str = String::new();
                    let _ = file.seek(SeekFrom::Start(0));
                    let _ = file.read_to_string(&mut pid_str);
                    let pid_trim = pid_str.trim();
                    let pid_hint = if pid_trim.is_empty() {
                        String::new()
                    } else {
                        format!(" (pid {pid_trim})")
                    };
                    return Err(HarnessError::SessionError(format!(
                        "Session '{session_id}' is already open in another terminal TUI{pid_hint}. Only one terminal TUI can open a session at a time (you can still open it in the Luna app simultaneously)."
                    )));
                }
                return Err(HarnessError::Io(format!(
                    "failed to lock TUI session {}: {err}",
                    path.display()
                )));
            }
        }

        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();

        Ok(Self {
            file,
            session_id: session_id.to_string(),
        })
    }

    #[cfg(test)]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

impl Drop for TuiSessionLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_lock_blocks_second_acquire_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let first = TuiSessionLock::acquire(dir.path(), "sess-abc").expect("first lock succeeds");
        assert_eq!(first.session_id(), "sess-abc");

        let second = TuiSessionLock::acquire(dir.path(), "sess-abc");
        assert!(second.is_err(), "second TUI lock on same session must fail");
        let msg = second.unwrap_err().to_string();
        assert!(
            msg.contains("already open in another terminal TUI"),
            "{msg}"
        );

        // Different session can still be locked concurrently.
        let other = TuiSessionLock::acquire(dir.path(), "sess-xyz")
            .expect("different session lock succeeds");
        drop(other);

        // Dropping the first lock allows re-acquiring.
        drop(first);
        let reacquired = TuiSessionLock::acquire(dir.path(), "sess-abc")
            .expect("re-acquiring after drop succeeds");
        drop(reacquired);
    }
}
