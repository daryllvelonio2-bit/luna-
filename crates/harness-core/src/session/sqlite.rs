//! The sqlite implementation of [`SessionStore`] — one file, WAL, no schema migration machinery.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rusqlite::{params, params_from_iter, types::Value, Connection, OptionalExtension};
use std::sync::Mutex;
use tracing::debug;

use super::{
    artifact_dedupe_key, clean_user_display_text, default_sessions_db, ArtifactRecord,
    ReplayOutcome, SessionRecord, SessionStore, StoredMessage,
};
use crate::approval::SessionApprovalPolicy;
use crate::error::HarnessError;
use crate::types::{Message, Role, TokenUsage, ToolCall, ToolResult};

/// Longest title kept from the first user line.
const TITLE_MAX_CHARS: usize = 80;

/// Longest user-assigned session name kept (`/name`).
const NAME_MAX_CHARS: usize = 64;

/// True for a delegated subagent's child session, minted as `sub_<ts>_<pid>_<seq>` by
/// `new_child_session_id` (`tools::delegate`) and persisted in this same store so the jobs
/// viewer can replay the child's transcript by id. It is not a user session, so the
/// user-facing history (`list`, `most_recent`) excludes it; `get`/`replay` by id still work.
fn is_subagent_session_id(id: &str) -> bool {
    id.starts_with("sub_")
}

/// Field separator inside the `sessions.model` column, which packs `provider` and `model` into
/// one string. U+001F is the unit-separator control character: it cannot appear in a provider id
/// or model id (model ids are URL-path segments and provider ids are catalog slugs), so it is an
/// unambiguous delimiter.
const MODEL_FIELD_SEPARATOR: char = '\u{1F}';

/// `sessions` + `messages`. `compacted_at` is what makes compaction non-destructive: folded rows
/// stay in the table and are simply excluded from replay.
const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA synchronous = NORMAL;
PRAGMA cache_size = -1024;
PRAGMA mmap_size = 0;

CREATE TABLE IF NOT EXISTS sessions (
    id                    TEXT PRIMARY KEY,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL,
    title                 TEXT NOT NULL DEFAULT '',
    name                  TEXT NOT NULL DEFAULT '',
    model                 TEXT NOT NULL DEFAULT '',
    compact_model         TEXT NOT NULL DEFAULT '',
    credential_priorities TEXT NOT NULL DEFAULT '',
    pinned_skills         TEXT NOT NULL DEFAULT '[]',
    approval_policy       TEXT NOT NULL DEFAULT 'inherited',
    reasoning_effort      TEXT NOT NULL DEFAULT '',
    working_mode          TEXT NOT NULL DEFAULT 'default',
    live_message_count    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS messages (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id       TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq              INTEGER NOT NULL,
    role             TEXT NOT NULL,
    content          TEXT,
    reasoning        TEXT,
    tool_calls_json  TEXT,
    tool_result_json TEXT,
    usage_json       TEXT,
    is_summary       INTEGER NOT NULL DEFAULT 0,
    compacted_at     TEXT,
    created_at       TEXT NOT NULL,
    UNIQUE (session_id, seq)
);

CREATE TABLE IF NOT EXISTS artifacts (
    id           TEXT PRIMARY KEY,
    session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    dedupe_key   TEXT NOT NULL,
    kind         TEXT NOT NULL,
    source       TEXT NOT NULL,
    label        TEXT NOT NULL DEFAULT '',
    path         TEXT,
    mime         TEXT NOT NULL DEFAULT 'image/png',
    width        INTEGER,
    height       INTEGER,
    size_bytes   INTEGER NOT NULL DEFAULT 0,
    tool_call_id TEXT,
    data_url     TEXT,
    created_at   TEXT NOT NULL,
    UNIQUE (session_id, dedupe_key)
);

CREATE INDEX IF NOT EXISTS artifacts_session_created ON artifacts (session_id, created_at);

-- One row per session whose pre-registry transcript has been backfilled, so deleting
-- every artifact of a legacy session does not resurrect them from its transcript.
CREATE TABLE IF NOT EXISTS artifact_meta (
    session_id     TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    backfilled_at  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS messages_session_seq ON messages (session_id, seq);
-- Covering index for the live/ordinary message counts: without `compacted_at` and
-- `is_summary` in the index, every count visits the heap row for each of a session's
-- messages, and `list()` (one count per session) becomes seconds of random I/O on a
-- large store at TUI startup.
CREATE INDEX IF NOT EXISTS messages_session_live ON messages (session_id, compacted_at, is_summary);
"#;

/// One row of `messages`, before the JSON columns are parsed.
struct RawRow {
    id: i64,
    seq: i64,
    role: String,
    content: Option<String>,
    reasoning: Option<String>,
    tool_calls_json: Option<String>,
    tool_result_json: Option<String>,
    usage_json: Option<String>,
    is_summary: bool,
    is_compacted: bool,
}

pub struct SqliteSessionStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSessionStore {
    /// Open (creating parent directories and the file as needed) and apply the schema.
    pub fn new(path: Option<PathBuf>) -> Result<Self, HarnessError> {
        let db_path = path.unwrap_or_else(default_sessions_db);
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    HarnessError::SessionError(format!(
                        "failed to create the sessions db directory '{}': {}",
                        parent.display(),
                        error
                    ))
                })?;
            }
        }

        let conn = Connection::open(&db_path).map_err(|error| {
            HarnessError::SessionError(format!(
                "failed to open the sessions db '{}': {}",
                db_path.display(),
                error
            ))
        })?;
        // The schema is applied to the owned connection before it is shared behind the mutex: the
        // constructors are reachable from async callers, and a tokio lock taken there would panic
        // inside the runtime (see the memory/notes engines for the same ordering).
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// A session store that lives only for the process — what the tests use.
    pub fn in_memory() -> Result<Self, HarnessError> {
        let conn = Connection::open_in_memory()
            .map_err(|error| HarnessError::SessionError(error.to_string()))?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn init_schema(conn: &Connection) -> Result<(), HarnessError> {
        conn.execute_batch(SCHEMA).map_err(|error| {
            HarnessError::SessionError(format!("sessions schema initialization failed: {}", error))
        })?;
        Self::migrate(conn)
    }

    /// Release SQLite's in-memory page cache and lookaside buffers back to the allocator.
    pub fn shrink_memory(&self) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute_batch("PRAGMA shrink_memory;");
        }
    }

    /// Databases written before `/name` existed lack the `name` column, and databases written
    /// before per-session model persistence existed lack `model`. `CREATE TABLE IF NOT EXISTS`
    /// cannot widen an existing table, so widen it here when a column is absent.
    fn migrate(conn: &Connection) -> Result<(), HarnessError> {
        const CURRENT_SCHEMA_VERSION: u32 = 5;
        let current_version: u32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or(0);

        if current_version >= CURRENT_SCHEMA_VERSION {
            return Ok(());
        }

        let columns: Vec<String> = conn
            .prepare("PRAGMA table_info(sessions)")
            .and_then(|mut stmt| {
                let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
                columns.collect::<Result<Vec<_>, _>>()
            })
            .map_err(|error| session_error("failed to inspect the sessions schema", error))?;

        let has_name = columns.iter().any(|column| column == "name");
        if !has_name {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN name TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(|error| session_error("failed to add the session name column", error))?;
        }

        let has_model = columns.iter().any(|column| column == "model");
        if !has_model {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN model TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(|error| session_error("failed to add the session model column", error))?;
        }

        let has_compact_model = columns.iter().any(|column| column == "compact_model");
        if !has_compact_model {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN compact_model TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(|error| {
                session_error("failed to add the session compact_model column", error)
            })?;
        }

        let has_credential_priorities = columns
            .iter()
            .any(|column| column == "credential_priorities");
        if !has_credential_priorities {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN credential_priorities TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(|error| {
                session_error(
                    "failed to add the session credential_priorities column",
                    error,
                )
            })?;
        }

        let has_approval_policy = columns.iter().any(|column| column == "approval_policy");
        if !has_approval_policy {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN approval_policy TEXT NOT NULL DEFAULT 'inherited'",
                [],
            )
            .map_err(|error| {
                session_error("failed to add the session approval_policy column", error)
            })?;
        }

        let has_reasoning_effort = columns.iter().any(|column| column == "reasoning_effort");
        if !has_reasoning_effort {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN reasoning_effort TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(|error| {
                session_error("failed to add the session reasoning_effort column", error)
            })?;
        }

        let has_working_mode = columns.iter().any(|column| column == "working_mode");
        if !has_working_mode {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN working_mode TEXT NOT NULL DEFAULT 'default'",
                [],
            )
            .map_err(|error| {
                session_error("failed to add the session working_mode column", error)
            })?;
        }

        let has_pinned_skills = columns.iter().any(|column| column == "pinned_skills");
        if !has_pinned_skills {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN pinned_skills TEXT NOT NULL DEFAULT '[]'",
                [],
            )
            .map_err(|error| {
                session_error("failed to add the session pinned_skills column", error)
            })?;
        }

        let has_live_message_count = columns.iter().any(|column| column == "live_message_count");
        if !has_live_message_count {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN live_message_count INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(|error| {
                session_error("failed to add the session live_message_count column", error)
            })?;
        }

        // Keep `sessions.live_message_count` exact across every insert, delete, compaction, and
        // rewind so `list()` reads one integer per session instead of scanning all messages.
        conn.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS messages_live_count_ai
             AFTER INSERT ON messages
             WHEN NEW.compacted_at IS NULL
             BEGIN
                 UPDATE sessions SET live_message_count = live_message_count + 1
                 WHERE id = NEW.session_id;
             END;
             CREATE TRIGGER IF NOT EXISTS messages_live_count_ad
             AFTER DELETE ON messages
             WHEN OLD.compacted_at IS NULL
             BEGIN
                 UPDATE sessions SET live_message_count = MAX(0, live_message_count - 1)
                 WHERE id = OLD.session_id;
             END;
             CREATE TRIGGER IF NOT EXISTS messages_live_count_au_compact
             AFTER UPDATE OF compacted_at ON messages
             WHEN OLD.compacted_at IS NULL AND NEW.compacted_at IS NOT NULL
             BEGIN
                 UPDATE sessions SET live_message_count = MAX(0, live_message_count - 1)
                 WHERE id = NEW.session_id;
             END;
             CREATE TRIGGER IF NOT EXISTS messages_live_count_au_uncompact
             AFTER UPDATE OF compacted_at ON messages
             WHEN OLD.compacted_at IS NOT NULL AND NEW.compacted_at IS NULL
             BEGIN
                 UPDATE sessions SET live_message_count = live_message_count + 1
                 WHERE id = NEW.session_id;
             END;
             UPDATE sessions SET live_message_count = (
                 SELECT COUNT(*) FROM messages m
                 WHERE m.session_id = sessions.id AND m.compacted_at IS NULL
             );",
        )
        .map_err(|error| session_error("failed to initialize session live_message_count", error))?;

        // Reasoning is part of the conversation: replaying a session without it hands the model
        // a transcript missing half of what it said. Widen `messages` the same way.
        let message_columns: Vec<String> = conn
            .prepare("PRAGMA table_info(messages)")
            .and_then(|mut stmt| {
                let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
                columns.collect::<Result<Vec<_>, _>>()
            })
            .map_err(|error| session_error("failed to inspect the messages schema", error))?;
        let has_reasoning = message_columns.iter().any(|column| column == "reasoning");
        if !has_reasoning {
            conn.execute("ALTER TABLE messages ADD COLUMN reasoning TEXT", [])
                .map_err(|error| session_error("failed to add the reasoning column", error))?;
        }

        conn.execute(
            &format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION}"),
            [],
        )
        .map_err(|error| session_error("failed to update schema user_version", error))?;

        Ok(())
    }

    async fn with_conn<F, T>(&self, f: F) -> Result<T, HarnessError>
    where
        F: FnOnce(&mut Connection) -> Result<T, HarnessError> + Send + 'static,
        T: Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|e| {
                HarnessError::SessionError(format!("poisoned sessions mutex: {}", e))
            })?;
            f(&mut guard)
        })
        .await
        .map_err(|e| {
            HarnessError::SessionError(format!("blocking session store task failed: {}", e))
        })?
    }
}

fn session_error(context: &str, error: impl std::fmt::Display) -> HarnessError {
    HarnessError::SessionError(format!("{}: {}", context, error))
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn parse_time(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn role_to_text(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn text_to_role(raw: &str) -> Result<Role, HarnessError> {
    match raw {
        "system" => Ok(Role::System),
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        "tool" => Ok(Role::Tool),
        other => Err(HarnessError::SessionError(format!(
            "unknown message role '{}' in the sessions db",
            other
        ))),
    }
}

fn raw_to_stored(raw: RawRow) -> Result<StoredMessage, HarnessError> {
    let tool_calls: Vec<ToolCall> = match &raw.tool_calls_json {
        Some(json) if !json.is_empty() => serde_json::from_str(json)
            .map_err(|error| session_error("failed to parse tool_calls_json", error))?,
        _ => Vec::new(),
    };
    let tool_result: Option<ToolResult> = match &raw.tool_result_json {
        Some(json) if !json.is_empty() => Some(
            serde_json::from_str(json)
                .map_err(|error| session_error("failed to parse tool_result_json", error))?,
        ),
        _ => None,
    };
    let usage: Option<TokenUsage> = match &raw.usage_json {
        Some(json) if !json.is_empty() => Some(
            serde_json::from_str(json)
                .map_err(|error| session_error("failed to parse usage_json", error))?,
        ),
        _ => None,
    };

    // Rows written before the provider layer learned to drop DeepSeek's DSML scaffolding still
    // carry it, so the filter runs on the way out too: a resumed session cannot replay noise the
    // live turn never showed, and the model does not get it back as history either.
    // Deduplicated tool rows store `content = NULL` and reconstruct it from `tool_result_json`.
    let role = text_to_role(&raw.role)?;
    let content = raw
        .content
        .or_else(|| {
            if role == Role::Tool {
                tool_result.as_ref().map(|r| r.content.clone())
            } else {
                None
            }
        })
        .map(|text| crate::text::strip_dsml_artifacts(&text))
        .filter(|text| !text.trim().is_empty());

    Ok(StoredMessage {
        id: raw.id,
        seq: raw.seq,
        is_summary: raw.is_summary,
        is_compacted: raw.is_compacted,
        message: Message {
            role,
            content,
            reasoning: raw.reasoning.filter(|r| !r.is_empty()),
            tool_calls,
            tool_result,
            usage,
        },
    })
}

/// Query the messages of a session that match `filter`, oldest first.
///
/// `min_seq` bounds the window from below; the caller decides where the window starts.
fn query_rows(
    conn: &Connection,
    session_id: &str,
    filter: &str,
    min_seq: Option<i64>,
) -> Result<Vec<StoredMessage>, HarnessError> {
    let mut sql = format!(
        "SELECT id, seq, role, content, reasoning, tool_calls_json, tool_result_json, usage_json, is_summary, compacted_at IS NOT NULL
         FROM messages
         WHERE session_id = ?1 AND {filter}"
    );
    if let Some(min_seq) = min_seq {
        sql.push_str(&format!(" AND seq >= {}", min_seq));
    }
    sql.push_str(" ORDER BY seq ASC");

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|error| session_error("failed to read session messages", error))?;
    let rows = stmt
        .query_map(params![session_id], |row| {
            Ok(RawRow {
                id: row.get(0)?,
                seq: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                reasoning: row.get(4)?,
                tool_calls_json: row.get(5)?,
                tool_result_json: row.get(6)?,
                usage_json: row.get(7)?,
                is_summary: row.get::<_, i64>(8)? != 0,
                is_compacted: row.get::<_, i64>(9)? != 0,
            })
        })
        .map_err(|error| session_error("failed to read session messages", error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| session_error("failed to read session messages", error))?;

    rows.into_iter().map(raw_to_stored).collect()
}

/// The synthetic summary rows: every one of them, whatever the bound is.
fn query_summary_rows(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<StoredMessage>, HarnessError> {
    query_rows(
        conn,
        session_id,
        "is_summary = 1 AND compacted_at IS NULL",
        None,
    )
}

/// The live transcript, bounded by `limit` rows.
///
/// The bound counts rows, but a row is not a turn: one long turn (a hundred tool calls) can fill
/// the whole window, and a window that holds no user row replays as nothing at all — the console
/// prints an empty transcript and the model is handed tool results whose calls are missing. A
/// window that would land inside a turn is therefore pulled back to the user message that anchors
/// that turn, so the turn comes in whole.
fn query_ordinary_rows(
    conn: &Connection,
    session_id: &str,
    limit: Option<usize>,
    include_compacted: bool,
) -> Result<Vec<StoredMessage>, HarnessError> {
    let Some(start) = ordinary_window_start(conn, session_id, limit, include_compacted)? else {
        return Ok(Vec::new());
    };
    let filter = if include_compacted {
        "is_summary = 0"
    } else {
        "is_summary = 0 AND compacted_at IS NULL"
    };
    query_rows(conn, session_id, filter, Some(start))
}

/// Where the bounded window starts: the seq of its oldest row, pulled back to the user message
/// that anchors the last turn when the bound would otherwise land inside one.
///
/// `None` means the session holds no live rows to replay.
fn ordinary_window_start(
    conn: &Connection,
    session_id: &str,
    limit: Option<usize>,
    include_compacted: bool,
) -> Result<Option<i64>, HarnessError> {
    let Some(limit) = limit else {
        return first_seq(conn, session_id, include_compacted);
    };
    if limit == 0 {
        return Ok(None);
    }
    if limit >= i64::MAX as usize {
        return first_seq(conn, session_id, include_compacted);
    }
    // The seq of the oldest row the bound allows: the window is the newest `limit` rows.
    let boundary_sql = if include_compacted {
        "SELECT seq FROM messages
         WHERE session_id = ?1 AND is_summary = 0
         ORDER BY seq DESC LIMIT 1 OFFSET ?2"
    } else {
        "SELECT seq FROM messages
         WHERE session_id = ?1 AND is_summary = 0 AND compacted_at IS NULL
         ORDER BY seq DESC LIMIT 1 OFFSET ?2"
    };
    let boundary: Option<i64> = conn
        .query_row(
            boundary_sql,
            params![session_id, (limit - 1) as i64],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| session_error("failed to read the session replay window", error))?;
    let Some(boundary) = boundary else {
        // Fewer live rows than the bound allows: the window is the whole transcript.
        return first_seq(conn, session_id, include_compacted);
    };
    // If the boundary row is already a user message, the window opens cleanly on a turn start.
    let is_user_sql = if include_compacted {
        "SELECT role = 'user' FROM messages
         WHERE session_id = ?1 AND is_summary = 0 AND seq = ?2"
    } else {
        "SELECT role = 'user' FROM messages
         WHERE session_id = ?1 AND is_summary = 0 AND compacted_at IS NULL AND seq = ?2"
    };
    let is_user: bool = conn
        .query_row(is_user_sql, params![session_id, boundary], |row| row.get(0))
        .unwrap_or(false);
    if is_user {
        return Ok(Some(boundary));
    }

    // The boundary lands inside a turn: pull it back to the user row that anchors that turn.
    let anchor_sql = if include_compacted {
        "SELECT MAX(seq) FROM messages
         WHERE session_id = ?1 AND is_summary = 0
           AND role = 'user' AND seq < ?2"
    } else {
        "SELECT MAX(seq) FROM messages
         WHERE session_id = ?1 AND is_summary = 0 AND compacted_at IS NULL
           AND role = 'user' AND seq < ?2"
    };
    let anchor: Option<i64> = conn
        .query_row(anchor_sql, params![session_id, boundary], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .map_err(|error| session_error("failed to read the replay window anchor", error))?;
    if let Some(anchor) = anchor {
        return Ok(Some(anchor));
    }

    // No preceding user message exists in the window scope; find the first user message forward.
    let forward_sql = if include_compacted {
        "SELECT MIN(seq) FROM messages
         WHERE session_id = ?1 AND is_summary = 0
           AND role = 'user' AND seq > ?2"
    } else {
        "SELECT MIN(seq) FROM messages
         WHERE session_id = ?1 AND is_summary = 0 AND compacted_at IS NULL
           AND role = 'user' AND seq > ?2"
    };
    let forward: Option<i64> = conn
        .query_row(forward_sql, params![session_id, boundary], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .optional()
        .map_err(|error| session_error("failed to read forward anchor", error))?
        .flatten();

    Ok(Some(forward.unwrap_or(boundary)))
}

/// The seq of the first row of a session, if it holds one.
fn first_seq(
    conn: &Connection,
    session_id: &str,
    include_compacted: bool,
) -> Result<Option<i64>, HarnessError> {
    let sql = if include_compacted {
        "SELECT MIN(seq) FROM messages
         WHERE session_id = ?1 AND is_summary = 0"
    } else {
        "SELECT MIN(seq) FROM messages
         WHERE session_id = ?1 AND is_summary = 0 AND compacted_at IS NULL"
    };
    conn.query_row(sql, params![session_id], |row| row.get::<_, Option<i64>>(0))
        .map_err(|error| session_error("failed to read the session replay window", error))
}

fn count_live(conn: &Connection, session_id: &str) -> Result<usize, HarnessError> {
    let count: Option<i64> = conn
        .query_row(
            "SELECT live_message_count FROM sessions WHERE id = ?1",
            params![session_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| session_error("failed to count session messages", error))?;
    Ok(count.unwrap_or(0).max(0) as usize)
}

fn count_ordinary(conn: &Connection, session_id: &str) -> Result<usize, HarnessError> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND is_summary = 0",
            params![session_id],
            |row| row.get(0),
        )
        .map_err(|error| session_error("failed to count session messages", error))?;
    Ok(count as usize)
}

/// Where a display window (all ordinary rows, any `is_summary`) starts for the page ending at
/// `before_seq` (`None` = newest page): the seq of the oldest row the `limit` bound allows,
/// pulled back to the user message anchoring that turn — the same rule `ordinary_window_start`
/// applies to the live transcript, so a page never opens mid-turn. A `limit` of 0 or
/// `usize::MAX` means "everything before the cursor". `None` = nothing in scope.
fn display_window_start(
    conn: &Connection,
    session_id: &str,
    limit: usize,
    before_seq: Option<i64>,
) -> Result<Option<i64>, HarnessError> {
    let upper = before_seq.filter(|s| *s > 0);
    let below = upper
        .map(|s| format!(" AND seq < {}", s))
        .unwrap_or_default();
    if limit == 0 || limit >= i64::MAX as usize {
        let sql = format!(
            "SELECT MIN(seq) FROM messages WHERE session_id = ?1 AND is_summary = 0{below}"
        );
        return conn
            .query_row(&sql, params![session_id], |row| {
                row.get::<_, Option<i64>>(0)
            })
            .map_err(|error| session_error("failed to read the display window", error));
    }
    let boundary_sql = format!(
        "SELECT seq FROM messages WHERE session_id = ?1 AND is_summary = 0{below} \
         ORDER BY seq DESC LIMIT 1 OFFSET ?2"
    );
    let boundary: Option<i64> = conn
        .query_row(
            &boundary_sql,
            params![session_id, (limit - 1) as i64],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| session_error("failed to read the display window", error))?;
    let Some(boundary) = boundary else {
        // Fewer ordinary rows than the bound allows: the page is everything in scope.
        let sql = format!(
            "SELECT MIN(seq) FROM messages WHERE session_id = ?1 AND is_summary = 0{below}"
        );
        return conn
            .query_row(&sql, params![session_id], |row| {
                row.get::<_, Option<i64>>(0)
            })
            .map_err(|error| session_error("failed to read the display window", error));
    };
    let is_user: bool = conn
        .query_row(
            "SELECT role = 'user' FROM messages WHERE session_id = ?1 AND is_summary = 0 AND seq = ?2",
            params![session_id, boundary],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if is_user {
        return Ok(Some(boundary));
    }
    // Mid-turn boundary: pull back to the anchoring user row, still inside the page scope.
    let anchor_sql = format!(
        "SELECT MAX(seq) FROM messages WHERE session_id = ?1 AND is_summary = 0 AND role = 'user' \
         AND seq < ?2{below}"
    );
    let anchor: Option<i64> = conn
        .query_row(&anchor_sql, params![session_id, boundary], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .map_err(|error| session_error("failed to read the display window anchor", error))?;
    if let Some(anchor) = anchor {
        return Ok(Some(anchor));
    }
    // No preceding user row in scope: open at the first user row forward, else the boundary.
    let forward: Option<i64> = conn
        .query_row(
            "SELECT MIN(seq) FROM messages WHERE session_id = ?1 AND is_summary = 0 \
             AND role = 'user' AND seq > ?2",
            params![session_id, boundary],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| session_error("failed to read the forward anchor", error))?
        .flatten();
    Ok(Some(forward.unwrap_or(boundary)))
}

fn read_session(conn: &Connection, id: &str) -> Result<SessionRecord, HarnessError> {
    let (
        created_at,
        updated_at,
        title,
        name,
        model,
        compact_model,
        credential_priorities,
        pinned_skills,
        approval_policy,
        reasoning_effort,
        working_mode,
    ): (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT created_at, updated_at, title, name, model, compact_model, credential_priorities, pinned_skills, approval_policy, reasoning_effort, working_mode FROM sessions WHERE id = ?1",
            params![id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(8)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(9)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(10)?.unwrap_or_default(),
                ))
            },
        )
        .map_err(|error| session_error(&format!("session '{}' not found", id), error))?;

    let message_count = count_live(conn, id)?;
    Ok(build_record(
        id,
        &created_at,
        &updated_at,
        title,
        name,
        &model,
        &compact_model,
        &credential_priorities,
        &pinned_skills,
        &approval_policy,
        &reasoning_effort,
        &working_mode,
        message_count,
    ))
}

/// Assemble a `SessionRecord` from its stored columns (shared by the single-row read and
/// the aggregated `list()` query so the two can never drift on parsing).
#[allow(clippy::too_many_arguments)]
fn build_record(
    id: &str,
    created_at: &str,
    updated_at: &str,
    title: String,
    name: String,
    model: &str,
    compact_model: &str,
    credential_priorities: &str,
    pinned_skills: &str,
    approval_policy: &str,
    reasoning_effort: &str,
    working_mode: &str,
    message_count: usize,
) -> SessionRecord {
    let mut parsed_priorities: std::collections::HashMap<String, String> =
        serde_json::from_str(credential_priorities).unwrap_or_default();
    if let Some(agy_val) = parsed_priorities.get("agy").cloned() {
        parsed_priorities
            .entry("antigravity".to_string())
            .or_insert(agy_val);
    } else if let Some(antigravity_val) = parsed_priorities.get("antigravity").cloned() {
        parsed_priorities
            .entry("agy".to_string())
            .or_insert(antigravity_val);
    }
    let parsed_pinned_skills: Vec<String> = serde_json::from_str(pinned_skills).unwrap_or_default();

    SessionRecord {
        id: id.to_string(),
        created_at: parse_time(created_at),
        updated_at: parse_time(updated_at),
        title,
        name,
        message_count,
        // The column stores `provider\x1Fmodel` when the session has a model of its own and an
        // empty string otherwise; a legacy or never-switched row resumes on the config default.
        model: model
            .split_once(MODEL_FIELD_SEPARATOR)
            .filter(|(provider, m)| !provider.is_empty() && !m.is_empty())
            .map(|(provider, m)| (provider.to_string(), m.to_string())),
        compact_model: compact_model
            .split_once(MODEL_FIELD_SEPARATOR)
            .filter(|(provider, m)| !provider.is_empty() && !m.is_empty())
            .map(|(provider, m)| (provider.to_string(), m.to_string())),
        credential_priorities: parsed_priorities,
        pinned_skills: parsed_pinned_skills,
        approval_policy: SessionApprovalPolicy::parse_stored(approval_policy),
        reasoning_effort: crate::types::ReasoningEffort::from_str_loose(reasoning_effort),
        working_mode: crate::work::WorkingMode::parse_stored(working_mode),
    }
}

const ARTIFACT_COLUMNS: &str = "id, session_id, kind, source, label, path, mime, width, height, \
     size_bytes, tool_call_id, created_at, data_url";

fn artifact_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArtifactRecord> {
    Ok(ArtifactRecord {
        id: row.get(0)?,
        session_id: row.get(1)?,
        kind: row.get(2)?,
        source: row.get(3)?,
        label: row.get(4)?,
        path: row.get(5)?,
        mime: row.get(6)?,
        width: row.get::<_, Option<i64>>(7)?.map(|w| w as u32),
        height: row.get::<_, Option<i64>>(8)?.map(|h| h as u32),
        size_bytes: row.get::<_, i64>(9)?.max(0) as u64,
        tool_call_id: row.get(10)?,
        created_at: parse_time(&row.get::<_, String>(11)?),
        data_url: row.get(12)?,
    })
}

#[async_trait]
impl SessionStore for SqliteSessionStore {
    async fn ensure_session(&self, id: &str) -> Result<SessionRecord, HarnessError> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let timestamp = now();
            conn.execute(
                "INSERT OR IGNORE INTO sessions (id, created_at, updated_at, title) VALUES (?1, ?2, ?2, '')",
                params![id, timestamp],
            )
            .map_err(|error| session_error("failed to create the session", error))?;
            read_session(conn, &id)
        })
        .await
    }

    async fn get(&self, id: &str) -> Result<SessionRecord, HarnessError> {
        let id = id.to_string();
        self.with_conn(move |conn| read_session(conn, &id)).await
    }

    async fn set_name(&self, id: &str, name: &str) -> Result<(), HarnessError> {
        let id = id.to_string();
        let name: String = name.trim().chars().take(NAME_MAX_CHARS).collect();
        self.with_conn(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE sessions SET name = ?1 WHERE id = ?2",
                    params![name, id],
                )
                .map_err(|error| session_error("failed to set the session name", error))?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn set_model(&self, id: &str, provider: &str, model: &str) -> Result<(), HarnessError> {
        let id = id.to_string();
        let packed = format!("{}{}{}", provider, MODEL_FIELD_SEPARATOR, model);
        self.with_conn(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE sessions SET model = ?1 WHERE id = ?2",
                    params![packed, id],
                )
                .map_err(|error| session_error("failed to set the session model", error))?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn clear_model(&self, id: &str) -> Result<(), HarnessError> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let updated = conn
                .execute("UPDATE sessions SET model = '' WHERE id = ?1", params![id])
                .map_err(|error| session_error("failed to clear the session model", error))?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn set_compact_model(
        &self,
        id: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), HarnessError> {
        let id = id.to_string();
        let packed = format!("{}{}{}", provider, MODEL_FIELD_SEPARATOR, model);
        self.with_conn(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE sessions SET compact_model = ?1 WHERE id = ?2",
                    params![packed, id],
                )
                .map_err(|error| session_error("failed to set the session compact model", error))?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn clear_compact_model(&self, id: &str) -> Result<(), HarnessError> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE sessions SET compact_model = '' WHERE id = ?1",
                    params![id],
                )
                .map_err(|error| {
                    session_error("failed to clear the session compact model", error)
                })?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn set_credential_priority(
        &self,
        id: &str,
        provider: &str,
        credential_id: &str,
    ) -> Result<(), HarnessError> {
        let id = id.to_string();
        let provider = provider.to_lowercase();
        let credential_id = credential_id.to_string();
        self.with_conn(move |conn| {
            let current_raw: Option<String> = conn
                .query_row(
                    "SELECT credential_priorities FROM sessions WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .map_err(|error| {
                    session_error("failed to query session credential priorities", error)
                })?;

            let mut map: std::collections::HashMap<String, String> = current_raw
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            if provider == "agy" || provider == "antigravity" {
                map.insert("agy".to_string(), credential_id.clone());
                map.insert("antigravity".to_string(), credential_id);
            } else {
                map.insert(provider, credential_id);
            }
            let serialized = serde_json::to_string(&map).unwrap_or_default();

            let updated = conn
                .execute(
                    "UPDATE sessions SET credential_priorities = ?1 WHERE id = ?2",
                    params![serialized, id],
                )
                .map_err(|error| {
                    session_error("failed to update session credential priorities", error)
                })?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn clear_credential_priority(
        &self,
        id: &str,
        provider: &str,
    ) -> Result<(), HarnessError> {
        let id = id.to_string();
        let provider = provider.to_lowercase();
        self.with_conn(move |conn| {
            let current_raw: Option<String> = conn
                .query_row(
                    "SELECT credential_priorities FROM sessions WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .map_err(|error| {
                    session_error("failed to query session credential priorities", error)
                })?;

            let mut map: std::collections::HashMap<String, String> = current_raw
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            if provider == "agy" || provider == "antigravity" {
                map.remove("agy");
                map.remove("antigravity");
            } else {
                map.remove(&provider);
            }
            let serialized = if map.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&map).unwrap_or_default()
            };

            let updated = conn
                .execute(
                    "UPDATE sessions SET credential_priorities = ?1 WHERE id = ?2",
                    params![serialized, id],
                )
                .map_err(|error| {
                    session_error("failed to clear session credential priority", error)
                })?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn set_pinned_skills(&self, id: &str, skills: &[String]) -> Result<(), HarnessError> {
        let id = id.to_string();
        let serialized = serde_json::to_string(skills).unwrap_or_else(|_| "[]".to_string());
        self.with_conn(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE sessions SET pinned_skills = ?1 WHERE id = ?2",
                    params![serialized, id],
                )
                .map_err(|error| session_error("failed to update session pinned skills", error))?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn get_pinned_skills(&self, id: &str) -> Result<Vec<String>, HarnessError> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT pinned_skills FROM sessions WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .map_err(|error| session_error("failed to query session pinned skills", error))?;
            let parsed: Vec<String> = raw
                .as_deref()
                .and_then(|r| serde_json::from_str(r).ok())
                .unwrap_or_default();
            Ok(parsed)
        })
        .await
    }

    async fn set_approval_policy(
        &self,
        id: &str,
        policy: SessionApprovalPolicy,
    ) -> Result<(), HarnessError> {
        let id = id.to_string();
        let serialized = policy.as_str().to_string();
        self.with_conn(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE sessions SET approval_policy = ?1 WHERE id = ?2",
                    params![serialized, id],
                )
                .map_err(|error| {
                    session_error("failed to update session approval policy", error)
                })?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn set_reasoning_effort(
        &self,
        id: &str,
        effort: Option<crate::types::ReasoningEffort>,
    ) -> Result<(), HarnessError> {
        let id = id.to_string();
        let stored = effort.map(|e| e.as_str()).unwrap_or("");
        self.with_conn(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE sessions SET reasoning_effort = ?1 WHERE id = ?2",
                    params![stored, id],
                )
                .map_err(|error| {
                    session_error("failed to update session reasoning effort", error)
                })?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn set_working_mode(
        &self,
        id: &str,
        mode: crate::work::WorkingMode,
    ) -> Result<(), HarnessError> {
        let id = id.to_string();
        let stored = mode.as_str().to_string();
        self.with_conn(move |conn| {
            let updated = conn
                .execute(
                    "UPDATE sessions SET working_mode = ?1 WHERE id = ?2",
                    params![stored, id],
                )
                .map_err(|error| session_error("failed to update session working mode", error))?;
            if updated == 0 {
                return Err(HarnessError::SessionError(format!(
                    "session '{}' not found",
                    id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn get_approval_policy(&self, id: &str) -> Result<SessionApprovalPolicy, HarnessError> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT approval_policy FROM sessions WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .map_err(|error| session_error("failed to query session approval policy", error))?;
            Ok(raw
                .as_deref()
                .map(SessionApprovalPolicy::parse_stored)
                .unwrap_or_default())
        })
        .await
    }

    async fn append(
        &self,
        session_id: &str,
        message: &Message,
        is_summary: bool,
    ) -> Result<i64, HarnessError> {
        let session_id = session_id.to_string();
        let message = message.clone();
        self.with_conn(move |conn| {
            let timestamp = now();
            let tx = conn
                .transaction()
                .map_err(|error| session_error("failed to begin append transaction", error))?;
            // Defensive: an append can only land against an existing session (the row is a foreign
            // key), and losing a whole turn to a missing session row would be a bad trade for one
            // statement.
            tx.execute(
                "INSERT OR IGNORE INTO sessions (id, created_at, updated_at, title) VALUES (?1, ?2, ?2, '')",
                params![session_id, timestamp],
            )
            .map_err(|error| session_error("failed to create the session", error))?;

            let seq: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .map_err(|error| session_error("failed to allocate a message sequence", error))?;

            let tool_calls_json = if message.tool_calls.is_empty() {
                None
            } else {
                Some(
                    serde_json::to_string(&message.tool_calls)
                        .map_err(|error| session_error("failed to serialize tool calls", error))?,
                )
            };
            let reasoning = message
                .reasoning
                .as_ref()
                .filter(|r| !r.is_empty())
                .cloned();
            let tool_result_json = match &message.tool_result {
                Some(result) => Some(
                    serde_json::to_string(result)
                        .map_err(|error| session_error("failed to serialize the tool result", error))?,
                ),
                None => None,
            };
            let usage_json = match &message.usage {
                Some(usage) => Some(
                    serde_json::to_string(usage)
                        .map_err(|error| session_error("failed to serialize token usage", error))?,
                ),
                None => None,
            };

            // Tool rows already serialize their text inside `tool_result_json`; store NULL in
            // `content` to avoid persisting every tool output twice.
            let content_to_store = if message.role == Role::Tool && tool_result_json.is_some() {
                None
            } else {
                message.content.as_deref()
            };

            tx.execute(
                "INSERT INTO messages
                    (session_id, seq, role, content, reasoning, tool_calls_json, tool_result_json,
                     usage_json, is_summary, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    session_id,
                    seq,
                    role_to_text(message.role),
                    content_to_store,
                    reasoning,
                    tool_calls_json,
                    tool_result_json,
                    usage_json,
                    if is_summary { 1 } else { 0 },
                    timestamp,
                ],
            )
            .map_err(|error| session_error("failed to append the message", error))?;

            // The first user line becomes the title `luna sessions list` shows.
            if message.role == Role::User {
                if let Some(content) = &message.content {
                    let cleaned = clean_user_display_text(content);
                    let title: String = cleaned.trim().chars().take(TITLE_MAX_CHARS).collect();
                    if !title.is_empty() {
                        tx.execute(
                            "UPDATE sessions SET title = ?1 WHERE id = ?2 AND title = ''",
                            params![title, session_id],
                        )
                        .map_err(|error| session_error("failed to set the session title", error))?;
                    }
                }
            }

            tx.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                params![timestamp, session_id],
            )
            .map_err(|error| session_error("failed to touch the session", error))?;

            let rowid = tx.last_insert_rowid();
            tx.commit()
                .map_err(|error| session_error("failed to commit the appended message", error))?;
            Ok(rowid)
        })
        .await
    }

    async fn replay(&self, session_id: &str, limit: usize) -> Result<ReplayOutcome, HarnessError> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let total = count_live(conn, &session_id)?;
            // Summaries are never dropped by the bound: they are the only trace of the turns they
            // replaced, and there is at most a handful of them.
            let mut history = query_summary_rows(conn, &session_id)?;
            history.extend(query_ordinary_rows(conn, &session_id, Some(limit), false)?);

            let replayed = history.len();
            if replayed >= 100 {
                let _ = conn.execute_batch("PRAGMA shrink_memory;");
            }
            Ok(ReplayOutcome {
                history,
                total,
                replayed,
            })
        })
        .await
    }

    async fn replay_transcript(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<ReplayOutcome, HarnessError> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let total = count_ordinary(conn, &session_id)?;
            let history = query_ordinary_rows(conn, &session_id, Some(limit), true)?;
            let replayed = history.len();
            if replayed >= 100 {
                let _ = conn.execute_batch("PRAGMA shrink_memory;");
            }
            Ok(ReplayOutcome {
                history,
                total,
                replayed,
            })
        })
        .await
    }

    async fn replay_display(
        &self,
        session_id: &str,
        limit: usize,
        before_seq: Option<i64>,
    ) -> Result<ReplayOutcome, HarnessError> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let total = count_ordinary(conn, &session_id)?;
            let Some(start) = display_window_start(conn, &session_id, limit, before_seq)? else {
                return Ok(ReplayOutcome {
                    history: Vec::new(),
                    total,
                    replayed: 0,
                });
            };
            // One merged pass in seq order (ordinary rows of any age + the summary rows
            // interleaved at their fold points) — the display transcript with its markers,
            // instead of two queries merged in memory. Summaries take no page slot: the
            // `limit` counts ordinary rows, exactly like `replay_transcript`.
            let mut sql = format!(
                "SELECT id, seq, role, content, reasoning, tool_calls_json, tool_result_json, usage_json, is_summary, compacted_at IS NOT NULL \
                 FROM messages WHERE session_id = ?1 AND seq >= {start}"
            );
            if let Some(before) = before_seq.filter(|s| *s > 0) {
                sql.push_str(&format!(" AND seq < {before}"));
            }
            sql.push_str(" ORDER BY seq ASC");
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|error| session_error("failed to read the display transcript", error))?;
            let rows = stmt
                .query_map(params![session_id], |row| {
                    Ok(RawRow {
                        id: row.get(0)?,
                        seq: row.get(1)?,
                        role: row.get(2)?,
                        content: row.get(3)?,
                        reasoning: row.get(4)?,
                        tool_calls_json: row.get(5)?,
                        tool_result_json: row.get(6)?,
                        usage_json: row.get(7)?,
                        is_summary: row.get::<_, i64>(8)? != 0,
                        is_compacted: row.get::<_, i64>(9)? != 0,
                    })
                })
                .map_err(|error| session_error("failed to read the display transcript", error))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| session_error("failed to read the display transcript", error))?;
            let history = rows
                .into_iter()
                .map(raw_to_stored)
                .collect::<Result<Vec<_>, _>>()?;
            let replayed = history.len();
            if replayed >= 100 {
                let _ = conn.execute_batch("PRAGMA shrink_memory;");
            }
            Ok(ReplayOutcome {
                history,
                total,
                replayed,
            })
        })
        .await
    }

    async fn record_compaction(
        &self,
        session_id: &str,
        folded: &[i64],
        summary: &str,
    ) -> Result<i64, HarnessError> {
        let session_id = session_id.to_string();
        let folded = folded.to_vec();
        let summary = summary.to_string();
        self.with_conn(move |conn| {
            let transaction = conn
                .transaction()
                .map_err(|error| session_error("failed to open a compaction transaction", error))?;

            let seq: i64 = transaction
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .map_err(|error| session_error("failed to allocate a summary sequence", error))?;

            let timestamp = now();
            transaction
                .execute(
                    "INSERT INTO messages
                        (session_id, seq, role, content, is_summary, created_at)
                     VALUES (?1, ?2, 'system', ?3, 1, ?4)",
                    params![session_id, seq, summary, timestamp],
                )
                .map_err(|error| session_error("failed to write the summary row", error))?;
            let _summary_id = transaction.last_insert_rowid();

            if !folded.is_empty() {
                let placeholders = vec!["?"; folded.len()].join(",");
                let sql = format!(
                    "UPDATE messages SET compacted_at = ? WHERE id IN ({}) AND compacted_at IS NULL",
                    placeholders
                );
                let mut values = vec![Value::Text(timestamp.clone())];
                values.extend(folded.iter().map(|id| Value::Integer(*id)));
                transaction
                    .execute(&sql, params_from_iter(values.iter()))
                    .map_err(|error| session_error("failed to mark the compacted rows", error))?;
            }

            // Every stored size report describes a request made against the transcript this fold just
            // replaced, so none of them may be believed again — see `clear_usage_reports`. Cleared in
            // the same transaction as the fold, so a crash cannot leave a fold the bar has not been
            // told about.
            transaction
                .execute(
                    "UPDATE messages SET usage_json = NULL WHERE session_id = ?1",
                    params![session_id],
                )
                .map_err(|error| session_error("failed to clear the retired size reports", error))?;

            transaction
                .execute(
                    "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                    params![timestamp, session_id],
                )
                .map_err(|error| session_error("failed to touch the session", error))?;
            transaction
                .commit()
                .map_err(|error| session_error("failed to commit the compaction", error))?;

            debug!(
                "Recorded a summary for session '{}' folding {} messages (seq {})",
                session_id,
                folded.len(),
                seq
            );
            Ok(seq)
        })
        .await
    }

    async fn clear_usage_reports(&self, session_id: &str) -> Result<(), HarnessError> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "UPDATE messages SET usage_json = NULL WHERE session_id = ?1",
                params![session_id],
            )
            .map_err(|error| session_error("failed to clear the retired size reports", error))?;
            Ok(())
        })
        .await
    }

    async fn list(&self) -> Result<Vec<SessionRecord>, HarnessError> {
        self.with_conn(|conn| {
            // Maintain `sessions.live_message_count` via triggers so `list()` reads one integer
            // per session instead of scanning every message row in the store.
            let mut stmt = conn
                .prepare(
                    "SELECT s.id, s.created_at, s.updated_at, s.title, s.name, s.model, \
                     s.compact_model, s.credential_priorities, s.pinned_skills, s.reasoning_effort, s.approval_policy, s.working_mode, s.live_message_count \
                     FROM sessions s \
                     ORDER BY s.updated_at DESC",
                )
                .map_err(|error| session_error("failed to list sessions", error))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                        row.get::<_, Option<String>>(8)?.unwrap_or_default(),
                        row.get::<_, Option<String>>(9)?.unwrap_or_default(),
                        row.get::<_, Option<String>>(10)?.unwrap_or_default(),
                        row.get::<_, Option<String>>(11)?.unwrap_or_default(),
                        row.get::<_, i64>(12)?,
                    ))
                })
                .map_err(|error| session_error("failed to list sessions", error))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| session_error("failed to list sessions", error))?;

            // Subagent child sessions live in this store only so their transcripts stay
            // replayable by id (the jobs viewer); they are not user sessions and must not
            // appear in anyone's session history — see `is_subagent_session_id`.
            Ok(rows
                .into_iter()
                .filter(|row| !is_subagent_session_id(&row.0))
                .map(
                    |(
                        id,
                        created_at,
                        updated_at,
                        title,
                        name,
                        model,
                        compact_model,
                        credential_priorities,
                        pinned_skills,
                        reasoning_effort,
                        approval_policy,
                        working_mode,
                        count,
                    )| {
                        build_record(
                            &id,
                            &created_at,
                            &updated_at,
                            title,
                            name,
                            &model,
                            &compact_model,
                            &credential_priorities,
                            &pinned_skills,
                            &approval_policy,
                            &reasoning_effort,
                            &working_mode,
                            count.max(0) as usize,
                        )
                    },
                )
                .collect())
        })
        .await
    }

    async fn most_recent(&self) -> Result<Option<String>, HarnessError> {
        self.with_conn(|conn| {
            conn.query_row(
                // `NOT GLOB 'sub_*'` is the SQL spelling of `is_subagent_session_id`: a
                // subagent child is usually the newest row, and `--continue` must resume the
                // conversation that spawned it, not the child.
                "SELECT id FROM sessions 
                 WHERE id NOT GLOB 'sub_*'
                   AND name NOT GLOB 'worker:*'
                   AND name NOT GLOB '⚡ *'
                   AND name NOT GLOB 'Summary of *'
                   AND EXISTS (SELECT 1 FROM messages WHERE messages.session_id = sessions.id)
                 ORDER BY updated_at DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .map(Some)
            .or_else(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(session_error(
                    "failed to read the most recent session",
                    other,
                )),
            })
        })
        .await
    }

    async fn delete_session(&self, id: &str) -> Result<bool, HarnessError> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            // `messages.session_id` is declared `REFERENCES sessions(id) ON DELETE CASCADE` and the
            // schema enables foreign keys, so removing the session row is enough to drop its history
            // without a second statement that could half-succeed.
            let removed = conn
                .execute("DELETE FROM sessions WHERE id = ?1", params![id])
                .map_err(|error| session_error("failed to delete the session", error))?;
            Ok(removed > 0)
        })
        .await
    }

    async fn delete_all_sessions(&self) -> Result<usize, HarnessError> {
        self.with_conn(|conn| {
            // One statement, one implicit transaction: the cascade drops every message row, so the
            // store cannot be left holding messages whose session is already gone.
            let removed = conn
                .execute("DELETE FROM sessions", [])
                .map_err(|error| session_error("failed to delete all sessions", error))?;
            Ok(removed)
        })
        .await
    }

    async fn prune_empty_sessions(&self, except_id: Option<&str>) -> Result<usize, HarnessError> {
        let except_id = except_id.map(str::to_string);
        self.with_conn(move |conn| {
            let removed = match except_id {
                Some(except) => conn.execute(
                    "DELETE FROM sessions 
                     WHERE id != ?1 
                       AND NOT EXISTS (SELECT 1 FROM messages WHERE messages.session_id = sessions.id)",
                    params![except],
                ),
                None => conn.execute(
                    "DELETE FROM sessions 
                     WHERE NOT EXISTS (SELECT 1 FROM messages WHERE messages.session_id = sessions.id)",
                    [],
                ),
            }
            .map_err(|error| session_error("failed to prune empty sessions", error))?;
            Ok(removed)
        })
        .await
    }

    async fn record_artifact(
        &self,
        artifact: &ArtifactRecord,
    ) -> Result<ArtifactRecord, HarnessError> {
        let artifact = artifact.clone();
        self.with_conn(move |conn| {
            let dedupe_key = artifact_dedupe_key(&artifact);
            // Deliberately no `artifact_meta` write here: the marker means "the transcript
            // has been scanned for pre-registry artifacts", and a session that was recorded
            // live right after the upgrade still holds older screenshots the scan must not
            // skip. The scan dedupes against these rows, so scanning after live records is
            // harmless; once it has run, the marker makes deletions stick.
            conn.execute(
                "INSERT OR IGNORE INTO artifacts
                 (id, session_id, dedupe_key, kind, source, label, path, mime, width, height,
                  size_bytes, tool_call_id, data_url, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    artifact.id,
                    artifact.session_id,
                    dedupe_key,
                    artifact.kind,
                    artifact.source,
                    artifact.label,
                    artifact.path,
                    artifact.mime,
                    artifact.width.map(|w| w as i64),
                    artifact.height.map(|h| h as i64),
                    artifact.size_bytes as i64,
                    artifact.tool_call_id,
                    artifact.data_url,
                    artifact.created_at.to_rfc3339(),
                ],
            )
            .map_err(|error| session_error("failed to record the artifact", error))?;
            conn.query_row(
                &format!(
                    "SELECT {ARTIFACT_COLUMNS} FROM artifacts
                     WHERE session_id = ?1 AND dedupe_key = ?2"
                ),
                params![artifact.session_id, dedupe_key],
                artifact_from_row,
            )
            .map_err(|error| session_error("failed to read the recorded artifact", error))
        })
        .await
    }

    async fn list_artifacts(&self, session_id: &str) -> Result<Vec<ArtifactRecord>, HarnessError> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {ARTIFACT_COLUMNS} FROM artifacts
                     WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC"
                ))
                .map_err(|error| session_error("failed to list artifacts", error))?;
            let rows = stmt
                .query_map(params![session_id], artifact_from_row)
                .map_err(|error| session_error("failed to list artifacts", error))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|error| session_error("failed to list artifacts", error))
        })
        .await
    }

    async fn get_artifact(
        &self,
        session_id: &str,
        artifact_id: &str,
    ) -> Result<Option<ArtifactRecord>, HarnessError> {
        let session_id = session_id.to_string();
        let artifact_id = artifact_id.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                &format!(
                    "SELECT {ARTIFACT_COLUMNS} FROM artifacts
                     WHERE session_id = ?1 AND id = ?2"
                ),
                params![session_id, artifact_id],
                artifact_from_row,
            )
            .optional()
            .map_err(|error| session_error("failed to read the artifact", error))
        })
        .await
    }

    async fn delete_artifact(
        &self,
        session_id: &str,
        artifact_id: &str,
    ) -> Result<bool, HarnessError> {
        let session_id = session_id.to_string();
        let artifact_id = artifact_id.to_string();
        self.with_conn(move |conn| {
            let removed = conn
                .execute(
                    "DELETE FROM artifacts WHERE session_id = ?1 AND id = ?2",
                    params![session_id, artifact_id],
                )
                .map_err(|error| session_error("failed to delete the artifact", error))?;
            Ok(removed > 0)
        })
        .await
    }

    async fn artifacts_backfilled(&self, session_id: &str) -> Result<bool, HarnessError> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            let seen: Option<String> = conn
                .query_row(
                    "SELECT backfilled_at FROM artifact_meta WHERE session_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| session_error("failed to read the artifact marker", error))?;
            // The marker is written only by the backfill scan itself (see `record_artifact`
            // for why live records must not write it).
            Ok(seen.is_some())
        })
        .await
    }

    async fn mark_artifacts_backfilled(&self, session_id: &str) -> Result<(), HarnessError> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT OR IGNORE INTO artifact_meta (session_id, backfilled_at) VALUES (?1, ?2)",
                params![session_id, now()],
            )
            .map_err(|error| session_error("failed to mark artifacts backfilled", error))?;
            Ok(())
        })
        .await
    }

    async fn fork_session(
        &self,
        source_id: &str,
        new_title: Option<&str>,
    ) -> Result<String, HarnessError> {
        let source_id = source_id.to_string();
        let new_title = new_title.map(str::to_string);
        self.with_conn(move |conn| {
            let (title, name, model, compact_model, credential_priorities, pinned_skills, approval_policy, reasoning_effort, working_mode) = conn
                .query_row(
                    "SELECT title, name, model, compact_model, credential_priorities, pinned_skills, approval_policy, reasoning_effort, working_mode FROM sessions WHERE id = ?1",
                    params![source_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                            row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                            row.get::<_, Option<String>>(6)?.unwrap_or_default(),
                            row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                            row.get::<_, Option<String>>(8)?.unwrap_or_default(),
                        ))
                    },
                )
                .map_err(|e| session_error(&format!("source session '{source_id}' not found"), e))?;

            let forked_title = new_title.unwrap_or_else(|| {
                if title.is_empty() {
                    format!("Fork of {}", source_id)
                } else {
                    format!("Fork of {}", title)
                }
            });

            let new_id = format!("s{:x}", uuid::Uuid::new_v4().as_fields().0);
            let now = chrono::Utc::now().to_rfc3339();

            // One transaction, so a fork is all of it or none of it. Two statements used to mean a
            // failure between them left a session row with no messages in it: a session that shows up in
            // `luna sessions list` and answers nothing, with no trace of how it got there.
            let transaction = conn
                .transaction()
                .map_err(|e| session_error("failed to open the fork transaction", e))?;

            transaction
                .execute(
                    "INSERT INTO sessions (id, created_at, updated_at, title, name, model, compact_model, credential_priorities, pinned_skills, approval_policy, reasoning_effort, working_mode)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![new_id, now, now, forked_title, name, model, compact_model, credential_priorities, pinned_skills, approval_policy, reasoning_effort, working_mode],
                )
                .map_err(|e| session_error("failed to create forked session record", e))?;

            transaction
                .execute(
                    "INSERT INTO messages (session_id, seq, role, content, tool_calls_json, tool_result_json, usage_json, is_summary, compacted_at, created_at)
                     SELECT ?1, seq, role, content, tool_calls_json, tool_result_json, usage_json, is_summary, compacted_at, created_at
                     FROM messages WHERE session_id = ?2
                     ORDER BY seq ASC",
                    params![new_id, source_id],
                )
                .map_err(|e| session_error("failed to copy messages for forked session", e))?;

            // Artifacts ride along with the messages (fresh ids: the PK is global, and the
            // dedupe key is per session, so the same picture in two sessions is two rows).
            transaction
                .execute(
                    "INSERT OR IGNORE INTO artifacts
                     (id, session_id, dedupe_key, kind, source, label, path, mime, width, height,
                      size_bytes, tool_call_id, data_url, created_at)
                     SELECT id || '_' || substr(hex(randomblob(8)), 1, 8), ?1, dedupe_key, kind,
                            source, label, path, mime, width, height, size_bytes, tool_call_id,
                            data_url, created_at
                     FROM artifacts WHERE session_id = ?2",
                    params![new_id, source_id],
                )
                .map_err(|e| session_error("failed to copy artifacts for forked session", e))?;

            transaction
                .execute(
                    "INSERT OR IGNORE INTO artifact_meta (session_id, backfilled_at)
                     SELECT ?1, backfilled_at FROM artifact_meta WHERE session_id = ?2",
                    params![new_id, source_id],
                )
                .map_err(|e| session_error("failed to copy artifact marker for forked session", e))?;

            transaction
                .commit()
                .map_err(|e| session_error("failed to commit the fork", e))?;

            Ok(new_id)
        })
        .await
    }
}

#[cfg(test)]
mod artifact_tests {
    use super::*;
    use crate::session::extract_user_artifacts;

    #[tokio::test]
    async fn reasoning_effort_round_trips_and_clears() {
        let store = SqliteSessionStore::in_memory().expect("store");
        store.ensure_session("s1").await.expect("session");

        assert_eq!(
            store.get("s1").await.expect("get").reasoning_effort,
            None,
            "unset until the user picks a level"
        );
        store
            .set_reasoning_effort("s1", Some(crate::types::ReasoningEffort::High))
            .await
            .expect("set");
        assert_eq!(
            store.get("s1").await.expect("get").reasoning_effort,
            Some(crate::types::ReasoningEffort::High),
            "reopen restores the last level, not off"
        );
        let listed = store.list().await.expect("list");
        assert_eq!(
            listed
                .iter()
                .find(|r| r.id == "s1")
                .expect("listed")
                .reasoning_effort,
            Some(crate::types::ReasoningEffort::High)
        );
        store.set_reasoning_effort("s1", None).await.expect("clear");
        assert_eq!(store.get("s1").await.expect("get").reasoning_effort, None);
    }

    #[tokio::test]
    async fn working_mode_and_approval_policy_round_trip_and_fork() {
        let store = SqliteSessionStore::in_memory().expect("store");
        store.ensure_session("s1").await.expect("session");

        assert_eq!(
            store.get("s1").await.expect("get").working_mode,
            crate::work::WorkingMode::Default
        );
        assert_eq!(
            store.get("s1").await.expect("get").approval_policy,
            SessionApprovalPolicy::Inherited
        );

        store
            .set_working_mode("s1", crate::work::WorkingMode::Work)
            .await
            .expect("set work");
        store
            .set_approval_policy("s1", SessionApprovalPolicy::Yolo)
            .await
            .expect("set yolo");

        let rec = store.get("s1").await.expect("get after update");
        assert_eq!(rec.working_mode, crate::work::WorkingMode::Work);
        assert_eq!(rec.approval_policy, SessionApprovalPolicy::Yolo);

        let listed = store.list().await.expect("list");
        let item = listed.iter().find(|r| r.id == "s1").expect("listed");
        assert_eq!(item.working_mode, crate::work::WorkingMode::Work);
        assert_eq!(item.approval_policy, SessionApprovalPolicy::Yolo);

        let forked_id = store.fork_session("s1", None).await.expect("fork");
        let forked = store.get(&forked_id).await.expect("get forked");
        assert_eq!(forked.working_mode, crate::work::WorkingMode::Work);
        assert_eq!(forked.approval_policy, SessionApprovalPolicy::Yolo);

        store
            .set_working_mode("s1", crate::work::WorkingMode::Plan)
            .await
            .expect("set plan");
        store
            .set_approval_policy("s1", SessionApprovalPolicy::Auto)
            .await
            .expect("set auto");
        let rec2 = store.get("s1").await.expect("get plan/auto");
        assert_eq!(rec2.working_mode, crate::work::WorkingMode::Plan);
        assert_eq!(rec2.approval_policy, SessionApprovalPolicy::Auto);
    }

    #[tokio::test]
    async fn artifacts_dedupe_list_and_delete() {
        let store = SqliteSessionStore::in_memory().expect("store");
        store.ensure_session("s1").await.expect("session");

        // 150-char payload clears the prose floor for data URLs.
        let payload = "A".repeat(200);
        let url = format!("data:image/png;base64,{payload}");
        let records = extract_user_artifacts("s1", &url);
        assert_eq!(records.len(), 1);

        let first = store.record_artifact(&records[0]).await.expect("record");
        let again = store
            .record_artifact(&records[0])
            .await
            .expect("record again");
        assert_eq!(first.id, again.id, "re-recording is idempotent");

        let listed = store.list_artifacts("s1").await.expect("list");
        assert_eq!(listed.len(), 1, "one row, not two");
        assert_eq!(listed[0].data_url.as_deref(), Some(url.as_str()));
        assert!(
            !store.artifacts_backfilled("s1").await.expect("seen"),
            "a live record does not mark the transcript scanned: pre-registry \
             artifacts in the same session must still be backfilled once"
        );
        store
            .mark_artifacts_backfilled("s1")
            .await
            .expect("mark backfilled");
        assert!(store.artifacts_backfilled("s1").await.expect("seen"));

        let fetched = store
            .get_artifact("s1", &first.id)
            .await
            .expect("get")
            .expect("present");
        assert_eq!(fetched.id, first.id);

        assert!(store
            .delete_artifact("s1", &first.id)
            .await
            .expect("delete"));
        assert!(store.list_artifacts("s1").await.expect("list").is_empty());
        assert!(
            !store
                .delete_artifact("s1", &first.id)
                .await
                .expect("delete again"),
            "a second delete reports nothing removed"
        );
    }

    #[tokio::test]
    async fn fork_copies_artifacts_under_fresh_ids() {
        let store = SqliteSessionStore::in_memory().expect("store");
        store.ensure_session("src").await.expect("session");
        let payload = "B".repeat(200);
        let url = format!("data:image/png;base64,{payload}");
        let record = extract_user_artifacts("src", &url)[0].clone();
        let stored = store.record_artifact(&record).await.expect("record");

        let forked = store.fork_session("src", None).await.expect("fork");
        let copied = store.list_artifacts(&forked).await.expect("list fork");
        assert_eq!(copied.len(), 1);
        assert_ne!(
            copied[0].id, stored.id,
            "the fork gets its own artifact ids"
        );
        assert_eq!(copied[0].label, stored.label);
    }

    #[tokio::test]
    async fn deleting_a_session_cascades_to_its_artifacts() {
        let store = SqliteSessionStore::in_memory().expect("store");
        store.ensure_session("gone").await.expect("session");
        let payload = "C".repeat(200);
        let record =
            extract_user_artifacts("gone", &format!("data:image/png;base64,{payload}"))[0].clone();
        store.record_artifact(&record).await.expect("record");

        assert!(store.delete_session("gone").await.expect("delete"));
        assert!(store.list_artifacts("gone").await.expect("list").is_empty());
    }
}
