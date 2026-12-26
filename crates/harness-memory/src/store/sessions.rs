//! Session miner: mine SQLite `sessions.db` transcripts into the `conversations` domain.
//!
//! Direct implementation of MEMORY_STORE.md §6.4:
//! - Connects to `sessions.db` (reads `sessions` and `messages` tables).
//! - Pairs user messages (`> user`) with assistant responses (`assistant`) into canonical exchanges.
//! - Files each exchange as a verbatim `Transcript`-category record extract, under the same
//!   capture gates as the background saver: greetings are not filed, identity/memory probes
//!   are filed inactive (cold provenance), and a normalized user question already mined from
//!   another session is not filed twice.
//! - Builds content indexes and compact summaries for each session.
//! - Reindexes store so mined conversations are immediately retrievable via hybrid search.

use std::collections::HashSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use harness_core::{HarnessError, MemoryCategory};

use super::ids;
use super::miner::{self, MineReport, TextChunk};
use super::{MemoryStore, Record};
use crate::saver::transcript::{classify_exchange_body, normalize_user_text, ExchangeKind};

/// One row of the `sessions` table: id, created_at, updated_at, title, name, model.
type SessionRow = (String, String, String, String, String, String);

/// One row of the `messages` table: seq, role, content, is_summary, created_at.
type MessageRow = (i64, String, Option<String>, bool, String);

/// One user/assistant turn: body, authored time, first seq, last seq.
type Exchange = (String, DateTime<Utc>, usize, usize);

/// Mine `sessions.db` transcripts into the store's `conversations` domain.
pub fn mine_sessions(
    store: &MemoryStore,
    sessions_db_path: &Path,
    domain_override: Option<&str>,
    topic_override: Option<&str>,
) -> Result<MineReport, HarnessError> {
    if !sessions_db_path.exists() {
        return Err(HarnessError::MemoryError(format!(
            "Sessions database does not exist: {}",
            sessions_db_path.display()
        )));
    }

    let conn = open_sessions_db(sessions_db_path)?;
    let sessions = load_sessions(&conn)?;

    let domain = domain_override.unwrap_or("conversations").to_string();
    let mut report = MineReport::default();
    // Normalized user questions already filed, across all sessions in this run: the same
    // question asked in ten sessions mints one cold record, not ten searchable echoes.
    let mut seen_questions: HashSet<String> = HashSet::new();

    for (session_id, _created_at_str, _updated_at_str, title, name, _model) in sessions {
        let topic_raw = session_topic(&session_id, &title, &name, topic_override);
        let topic = ids::slugify(&topic_raw);
        let source_file = format!("sessions.db::{}", session_id);

        let messages = load_messages(&conn, &session_id)?;
        if messages.is_empty() {
            report.skipped += 1;
            continue;
        }

        let exchanges = pair_exchanges(messages);
        if exchanges.is_empty() {
            report.skipped += 1;
            continue;
        }

        write_session(
            store,
            &mut report,
            &mut seen_questions,
            &domain,
            &topic,
            &topic_raw,
            &session_id,
            &source_file,
            exchanges,
        )?;
    }

    store.reindex()?;
    Ok(report)
}

fn open_sessions_db(path: &Path) -> Result<rusqlite::Connection, HarnessError> {
    rusqlite::Connection::open(path)
        .map_err(|e| HarnessError::MemoryError(format!("Failed to open sessions.db: {e}")))
}

fn load_sessions(conn: &rusqlite::Connection) -> Result<Vec<SessionRow>, HarnessError> {
    let mut session_stmt = conn
        .prepare(
            "SELECT id, created_at, updated_at, title, name, model FROM sessions ORDER BY created_at ASC",
        )
        .map_err(|e| HarnessError::MemoryError(format!("Failed to prepare sessions query: {e}")))?;

    let session_rows = session_stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(|e| HarnessError::MemoryError(format!("Failed to query sessions: {e}")))?;

    let mut sessions = Vec::new();
    for s in session_rows.flatten() {
        sessions.push(s);
    }
    Ok(sessions)
}

fn load_messages(
    conn: &rusqlite::Connection,
    session_id: &str,
) -> Result<Vec<MessageRow>, HarnessError> {
    let mut msg_stmt = conn
        .prepare(
            "SELECT seq, role, COALESCE(content, json_extract(tool_result_json, '$.content')), is_summary, created_at FROM messages WHERE session_id = ? ORDER BY seq ASC",
        )
        .map_err(|e| HarnessError::MemoryError(format!("Failed to prepare messages query: {e}")))?;

    let msg_rows = msg_stmt
        .query_map([session_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)? != 0,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| HarnessError::MemoryError(format!("Failed to query messages: {e}")))?;

    let mut messages = Vec::new();
    for m in msg_rows.flatten() {
        messages.push(m);
    }
    Ok(messages)
}

/// The topic a session is filed under, before slugification.
fn session_topic(
    session_id: &str,
    title: &str,
    name: &str,
    topic_override: Option<&str>,
) -> String {
    if let Some(top) = topic_override {
        top.to_string()
    } else if !name.trim().is_empty() {
        name.trim().to_string()
    } else if !title.trim().is_empty() {
        title.trim().to_string()
    } else {
        // `chars().take(8)`, not `&session_id[..8]`: byte 8 of a non-ASCII session id is
        // not a char boundary and the slice panics.
        let short_id: String = session_id.chars().take(8).collect();
        format!("session_{short_id}")
    }
}

/// Pair messages into user+assistant exchanges.
fn pair_exchanges(messages: Vec<MessageRow>) -> Vec<Exchange> {
    let mut exchanges: Vec<Exchange> = Vec::new();
    let mut current_user: Option<(String, DateTime<Utc>, usize)> = None;
    let mut current_assistant: Vec<(String, usize)> = Vec::new();

    for (seq, role, content_opt, is_summary, created_at_raw) in messages {
        if is_summary {
            continue;
        }
        let text = content_opt.unwrap_or_default().trim().to_string();
        if text.is_empty() {
            continue;
        }
        let ts = DateTime::parse_from_rfc3339(&created_at_raw)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());

        let role_lower = role.to_lowercase();
        if role_lower == "user" {
            close_exchange(current_user.take(), &mut current_assistant, &mut exchanges);
            current_user = Some((text, ts, seq as usize));
        } else if role_lower == "assistant" {
            current_assistant.push((text, seq as usize));
        }
    }

    // Emit final pending exchange
    close_exchange(current_user.take(), &mut current_assistant, &mut exchanges);
    exchanges
}

/// Finish the pending exchange, if any, appending it to `exchanges`.
fn close_exchange(
    current_user: Option<(String, DateTime<Utc>, usize)>,
    current_assistant: &mut Vec<(String, usize)>,
    exchanges: &mut Vec<Exchange>,
) {
    if let Some((user_text, user_ts, user_seq)) = current_user {
        let ai_text = current_assistant
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let end_seq = current_assistant
            .last()
            .map(|(_, s)| *s)
            .unwrap_or(user_seq);
        let body = if ai_text.is_empty() {
            format!("> {user_text}")
        } else {
            format!("> {user_text}\n\n{ai_text}")
        };
        exchanges.push((body, user_ts, user_seq, end_seq));
        current_assistant.clear();
    }
}

/// File one session's exchanges and its content index and summary.
#[allow(clippy::too_many_arguments)]
fn write_session(
    store: &MemoryStore,
    report: &mut MineReport,
    seen_questions: &mut HashSet<String>,
    domain: &str,
    topic: &str,
    topic_raw: &str,
    session_id: &str,
    source_file: &str,
    exchanges: Vec<Exchange>,
) -> Result<(), HarnessError> {
    let mut chunks = Vec::new();
    let mut new_ids = HashSet::new();
    let mut all_text = String::new();
    let mut batch: Vec<Record> = Vec::new();

    for (exchange_idx, (exchange_body, authored_at, line_start, line_end)) in
        exchanges.into_iter().enumerate()
    {
        // Capture gates, mirroring the background saver: greetings carry no durable
        // content and are not filed; a normalized user question already mined from an
        // earlier session is not filed twice.
        let kind = classify_exchange_body(&exchange_body);
        if kind == ExchangeKind::Greeting {
            report.skipped += 1;
            continue;
        }
        let user_chunk = exchange_body.split("\n\n").next().unwrap_or(&exchange_body);
        let user_text = user_chunk.trim_start_matches('>').trim();
        if !seen_questions.insert(normalize_user_text(user_text)) {
            report.skipped += 1;
            continue;
        }

        let id = ids::record_id_from_chunk(domain, topic, source_file, exchange_idx);
        new_ids.insert(id.clone());

        let entities = miner::extract_entities(&exchange_body);
        let first = miner::first_line(&exchange_body, source_file);

        let record = Record {
            id: id.clone(),
            domain: domain.to_string(),
            topic: topic.to_string(),
            source_file: Some(source_file.to_string()),
            chunk_index: exchange_idx,
            line_start,
            line_end,
            filed_at: Utc::now(),
            entities,
            tags: vec![
                "session".to_string(),
                "conversation".to_string(),
                topic.to_string(),
            ],
            body_hash: ids::body_hash(&exchange_body),
            subject: format!("session.{}", session_id),
            predicate: format!("exchange.{}", exchange_idx),
            object: first,
            name: Some(format!("{} [exchange {}]", topic_raw, exchange_idx)),
            path: Some(source_file.to_string()),
            raw_content: exchange_body.clone(),
            // Transcripts, like saver-captured exchanges: searchable evidence, kept out
            // of the always-loaded prompt cards. Probes are cold (inactive) provenance.
            category: MemoryCategory::Transcript,
            confidence: 1.0,
            created_at: authored_at,
            updated_at: authored_at,
            is_active: kind != ExchangeKind::Probe,
            superseded_by: None,
            body: exchange_body.clone(),
        };

        batch.push(record);

        if !all_text.is_empty() {
            all_text.push_str("\n\n");
        }
        all_text.push_str(&exchange_body);

        chunks.push(TextChunk {
            content: exchange_body,
            chunk_index: exchange_idx,
            line_start,
            line_end,
        });
    }

    let written = batch.len();
    store.write_records_batch(batch)?;
    report.records += written;
    miner::write_content_index(store, domain, topic, source_file, &chunks, &new_ids)?;
    miner::write_summary(store, domain, topic, source_file, &all_text, &chunks)?;
    report.files += 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::super::{MemoryStore, StoreConfig};
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "luna-sessions-mine-{tag}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ))
    }

    fn seed_sessions_db(path: &Path) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT, created_at TEXT, updated_at TEXT, title TEXT, name TEXT, model TEXT);
             CREATE TABLE messages (seq INTEGER, session_id TEXT, role TEXT, content TEXT, tool_result_json TEXT, is_summary INTEGER, created_at TEXT);",
        )
        .unwrap();
        let ts = "2026-12-13T00:00:00+00:00";
        for (id, title) in [("s1", "First"), ("s2", "Second")] {
            conn.execute(
                "INSERT INTO sessions VALUES (?1, ?2, ?2, ?3, '', 'test-model')",
                rusqlite::params![id, ts, title],
            )
            .unwrap();
        }
        let rows: [(&str, &str, &str, i64); 8] = [
            ("s1", "user", "hi", 1),
            ("s1", "assistant", "Hello.", 2),
            ("s1", "user", "what is my name", 3),
            ("s1", "assistant", "Daryll.", 4),
            ("s1", "user", "I build this repo with cargo test", 5),
            ("s1", "assistant", "Noted.", 6),
            ("s2", "user", "I build this repo with cargo test", 1),
            ("s2", "assistant", "Again.", 2),
        ];
        for (session, role, content, seq) in rows {
            conn.execute(
                "INSERT INTO messages VALUES (?1, ?2, ?3, ?4, NULL, 0, ?5)",
                rusqlite::params![seq, session, role, content, ts],
            )
            .unwrap();
        }
    }

    #[test]
    fn mining_files_transcripts_behind_capture_gates() {
        let root = temp_root("gates");
        let store = MemoryStore::open(StoreConfig::new(root.clone())).unwrap();
        let db_path = root.join("sessions.db");
        seed_sessions_db(&db_path);

        let report = mine_sessions(&store, &db_path, None, None).unwrap();
        // Probe (inactive) + the one normal exchange are filed; the greeting and the
        // cross-session duplicate question are skipped.
        assert_eq!(report.records, 2, "{report:?}");
        assert_eq!(report.skipped, 2, "{report:?}");

        let records: Vec<Record> = store
            .all_records()
            .unwrap()
            .into_iter()
            .filter(|record| record.domain == "conversations")
            .collect();
        assert_eq!(records.len(), 2, "{records:?}");
        assert!(records
            .iter()
            .all(|r| r.category == MemoryCategory::Transcript));
        let probe = records
            .iter()
            .find(|r| r.body.contains("what is my name"))
            .expect("probe filed cold");
        assert!(!probe.is_active, "probe must be inactive provenance");
        let normal = records
            .iter()
            .find(|r| r.body.contains("cargo test"))
            .expect("normal exchange filed");
        assert!(normal.is_active, "normal exchange stays searchable");
        assert!(
            !records.iter().any(|r| r.body.starts_with("> hi")),
            "greeting must not be filed: {records:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
