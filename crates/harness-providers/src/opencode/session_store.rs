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
use harness_core::types::{CompletionOptions, Message};
use harness_core::HarnessError;
use reqwest::header::AUTHORIZATION;
use rusqlite::{params, Connection, OptionalExtension};

use super::prompt::{
    compute_completed_turn_tail_hash, compute_last_turn_tail_hash,
    format_opencode_continuation_prompt, format_opencode_prompt, split_opencode_turn_messages,
    OpencodePrompt,
};
use super::service::{base64_encode, OpencodeServiceInfo};

const OPENCODE_SESSIONS_FILENAME: &str = "opencode_sessions.db";
const BUSY_TIMEOUT_MS: u64 = 5_000;
const SESSION_PROBE_TIMEOUT_MS: u64 = 1_500;

/// Metadata needed to persist the `(luna_session_id, opencode_session_id, tail_hash)` mapping
/// once an OpenCode turn finishes cleanly.
#[derive(Clone, Debug)]
pub(super) struct PendingSessionSync {
    pub luna_session_id: String,
    pub current_turn: Vec<Message>,
}

pub(super) struct OpencodeSessionPlan {
    pub prompt: OpencodePrompt,
    pub resume_session_id: Option<String>,
    pub pending_sync: Option<PendingSessionSync>,
}

/// Mirrors `StreamAccumulator`'s content segmentation so both CLI and Native OpenCode streams
/// record the exact assistant reply text Luna saves into `sessions.db`.
#[derive(Default)]
pub(super) struct StreamReplyTracker {
    current_content: String,
    current_reasoning: String,
    segments: Vec<(String, String)>,
}

impl StreamReplyTracker {
    pub fn push_content(&mut self, delta: &str) {
        self.current_content.push_str(delta);
    }

    pub fn push_reasoning(&mut self, delta: &str) {
        self.current_reasoning.push_str(delta);
    }

    pub fn close_tool_segment(&mut self) {
        self.segments.push((
            std::mem::take(&mut self.current_content),
            std::mem::take(&mut self.current_reasoning),
        ));
    }

    pub fn final_content(&self) -> String {
        if !self.current_content.trim().is_empty() || !self.current_reasoning.trim().is_empty() {
            return self.current_content.clone();
        }
        self.segments
            .iter()
            .rev()
            .find(|(content, reasoning)| !content.trim().is_empty() || !reasoning.trim().is_empty())
            .map(|(content, _)| content.clone())
            .unwrap_or_default()
    }
}

pub(super) async fn session_exists_on_service(
    client: &reqwest::Client,
    service: &OpencodeServiceInfo,
    session_id: &str,
) -> bool {
    let url = format!(
        "{}/api/session/{}",
        service.url.trim_end_matches('/'),
        session_id
    );
    let mut req = client
        .get(&url)
        .timeout(std::time::Duration::from_millis(SESSION_PROBE_TIMEOUT_MS));
    if let Some(ref pwd) = service.password {
        let auth_str = format!(
            "Basic {}",
            base64_encode(format!("opencode:{}", pwd).as_bytes())
        );
        req = req.header(AUTHORIZATION, auth_str);
    }
    match req.send().await {
        Ok(resp) => resp.status() != reqwest::StatusCode::NOT_FOUND,
        Err(_) => true,
    }
}

pub(super) fn plan_opencode_session(
    messages: &[Message],
    options: &CompletionOptions,
    luna_session_id: Option<&str>,
    store: Option<&OpencodeSessionStore>,
    service_still_has_session: &dyn Fn(&str) -> bool,
) -> OpencodeSessionPlan {
    if !options.session_turn {
        return OpencodeSessionPlan {
            prompt: format_opencode_prompt(messages),
            resume_session_id: None,
            pending_sync: None,
        };
    }

    let session_key = options
        .turn_session_id
        .as_deref()
        .or(luna_session_id)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let Some(session_key) = session_key else {
        return OpencodeSessionPlan {
            prompt: format_opencode_prompt(messages),
            resume_session_id: None,
            pending_sync: None,
        };
    };

    let (prior_history, current_turn) = split_opencode_turn_messages(messages);
    if current_turn.is_empty() {
        return OpencodeSessionPlan {
            prompt: format_opencode_prompt(messages),
            resume_session_id: None,
            pending_sync: None,
        };
    }

    let pending_sync = Some(PendingSessionSync {
        luna_session_id: session_key.to_string(),
        current_turn: current_turn.to_vec(),
    });

    if let (Some(store), Some(prior_hash)) = (store, compute_last_turn_tail_hash(prior_history)) {
        match store.get(session_key) {
            Ok(Some(record))
                if record.synced_tail_hash == prior_hash
                    && service_still_has_session(&record.opencode_session_id) =>
            {
                return OpencodeSessionPlan {
                    prompt: format_opencode_continuation_prompt(
                        current_turn,
                        options.active_memories.as_deref(),
                    ),
                    resume_session_id: Some(record.opencode_session_id),
                    pending_sync,
                };
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(
                    session_id = session_key,
                    "Failed to query OpenCode session mapping: {}",
                    err
                );
            }
        }
    }

    OpencodeSessionPlan {
        prompt: format_opencode_prompt(messages),
        resume_session_id: None,
        pending_sync,
    }
}

pub(super) async fn plan_opencode_session_with_daemon(
    http_client: &reqwest::Client,
    service: Option<&OpencodeServiceInfo>,
    messages: &[Message],
    options: &CompletionOptions,
    luna_session_id: Option<&str>,
) -> OpencodeSessionPlan {
    let store = match OpencodeSessionStore::open_default() {
        Ok(s) => Some(s),
        Err(err) => {
            tracing::warn!(
                "OpenCode session store unavailable; falling back to one-shot: {}",
                err
            );
            None
        }
    };

    let mut plan =
        plan_opencode_session(messages, options, luna_session_id, store.as_ref(), &|_| {
            true
        });
    if let (Some(svc), Some(candidate_sid)) = (service, &plan.resume_session_id) {
        if !session_exists_on_service(http_client, svc, candidate_sid).await {
            tracing::debug!(
                opencode_session_id = %candidate_sid,
                "Stored OpenCode session no longer exists on daemon; re-seeding fresh session"
            );
            plan =
                plan_opencode_session(messages, options, luna_session_id, store.as_ref(), &|_| {
                    false
                });
        }
    }
    plan
}

pub(super) fn persist_opencode_session_sync(
    pending: Option<PendingSessionSync>,
    opencode_session_id: Option<&str>,
    reply_text: &str,
) {
    let (Some(sync), Some(oc_sid)) = (pending, opencode_session_id) else {
        return;
    };
    let normalized_reply = harness_core::text::strip_dsml_artifacts(reply_text);
    let Some(next_hash) = compute_completed_turn_tail_hash(&sync.current_turn, &normalized_reply)
    else {
        return;
    };
    match OpencodeSessionStore::open_default() {
        Ok(store) => {
            if let Err(err) = store.upsert(&sync.luna_session_id, oc_sid, &next_hash) {
                tracing::warn!(
                    luna_session_id = %sync.luna_session_id,
                    opencode_session_id = oc_sid,
                    "Failed to persist OpenCode session mapping: {}",
                    err
                );
            }
        }
        Err(err) => {
            tracing::warn!("Failed to open OpenCode session store: {}", err);
        }
    }
}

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
