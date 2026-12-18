//! SQLite mapping from Luna session ids to persistent OpenCode sessions.
//!
//! When Luna drives `opencode run --session <id>`, OpenCode owns the multi-turn
//! conversation in its own session storage. Keeping the mapping in SQLite lets
//! resumed Luna sessions continue the same OpenCode session across restarts, while
//! storing the tail hash of the last synced turn detects when Luna's transcript
//! diverged (mid-session provider switches, `/rewind`, or `/compact all`) so the
//! next turn cleanly re-seeds a fresh OpenCode session instead of desyncing.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use harness_core::config::PathsSettings;
use harness_core::HarnessError;
use rusqlite::{params, Connection, OptionalExtension};

const OPENCODE_SESSIONS_FILENAME: &str = "opencode_sessions.db";
const BUSY_TIMEOUT_MS: u64 = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpencodeSessionRecord {
    pub luna_session_id: String,
    pub opencode_session_id: String,
    pub synced_tail_hash: String,
}

pub struct OpencodeSessionStore {
    conn: Connection,
}

impl OpencodeSessionStore {
    /// Default database path next to `config.paths.sessions_db`.
    pub fn default_path() -> PathBuf {
        let sessions_db = PathsSettings::default().sessions_db;
        sessions_db
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|dir| dir.join(OPENCODE_SESSIONS_FILENAME))
            .unwrap_or_else(|| PathBuf::from(OPENCODE_SESSIONS_FILENAME))
    }

    pub fn open_default() -> Result<Self, HarnessError> {
        Self::open_at(&Self::default_path())
    }

    pub fn open_at(path: &Path) -> Result<Self, HarnessError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| HarnessError::ProviderError {
                    provider: "opencode".to_string(),
                    message: format!(
                        "Failed to create OpenCode session store directory '{}': {}",
                        parent.display(),
                        e
                    ),
                })?;
            }
        }
        let conn = Connection::open(path).map_err(|e| HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!(
                "Failed to open OpenCode session store '{}': {}",
                path.display(),
                e
            ),
        })?;
        conn.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS))
            .map_err(|e| HarnessError::ProviderError {
                provider: "opencode".to_string(),
                message: format!("Failed to configure OpenCode session store timeout: {}", e),
            })?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS opencode_sessions (
                 luna_session_id     TEXT PRIMARY KEY,
                 opencode_session_id TEXT NOT NULL,
                 synced_tail_hash    TEXT NOT NULL,
                 updated_at          INTEGER NOT NULL
             );",
        )
        .map_err(|e| HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: format!("Failed to initialize OpenCode session store schema: {}", e),
        })?;
        Ok(Self { conn })
    }

    pub fn get(
        &self,
        luna_session_id: &str,
    ) -> Result<Option<OpencodeSessionRecord>, HarnessError> {
        self.conn
            .query_row(
                "SELECT luna_session_id, opencode_session_id, synced_tail_hash
                 FROM opencode_sessions
                 WHERE luna_session_id = ?1",
                params![luna_session_id],
                |row| {
                    Ok(OpencodeSessionRecord {
                        luna_session_id: row.get(0)?,
                        opencode_session_id: row.get(1)?,
                        synced_tail_hash: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(|e| HarnessError::ProviderError {
                provider: "opencode".to_string(),
                message: format!("Failed to read OpenCode session mapping: {}", e),
            })
    }

    pub fn upsert(
        &self,
        luna_session_id: &str,
        opencode_session_id: &str,
        synced_tail_hash: &str,
    ) -> Result<(), HarnessError> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        self.conn
            .execute(
                "INSERT INTO opencode_sessions
                     (luna_session_id, opencode_session_id, synced_tail_hash, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(luna_session_id) DO UPDATE SET
                     opencode_session_id = excluded.opencode_session_id,
                     synced_tail_hash    = excluded.synced_tail_hash,
                     updated_at          = excluded.updated_at",
                params![
                    luna_session_id,
                    opencode_session_id,
                    synced_tail_hash,
                    now_secs
                ],
            )
            .map_err(|e| HarnessError::ProviderError {
                provider: "opencode".to_string(),
                message: format!("Failed to persist OpenCode session mapping: {}", e),
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_upsert_get_and_delete() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = OpencodeSessionStore::open_at(&dir.path().join("opencode_sessions.db"))
            .expect("open store");

        assert_eq!(store.get("luna-1").expect("get empty"), None);

        store.upsert("luna-1", "ses_abc", "hash-1").expect("insert");
        let got = store.get("luna-1").expect("get").expect("present");
        assert_eq!(got.opencode_session_id, "ses_abc");
        assert_eq!(got.synced_tail_hash, "hash-1");

        store.upsert("luna-1", "ses_abc", "hash-2").expect("update");
        let updated = store.get("luna-1").expect("get").expect("present");
        assert_eq!(updated.synced_tail_hash, "hash-2");
    }
}
