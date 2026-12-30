//! Structured application event stream for headless, TUI, and desktop GUI consumers.

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use harness_core::tools::delegate::{SubagentActivity, SubagentStatus, SubagentTaskEvent};
use harness_core::{AgentEvent, ApprovalRequest, ClarifyRequest};

/// Unified event emitted by a running Luna session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AppEvent {
    TurnStarted {
        session_id: String,
        query: String,
    },
    TurnFinished {
        session_id: String,
        reply: String,
        duration_ms: u64,
        prompt_tokens: u32,
        completion_tokens: u32,
        /// Prompt tokens served from the provider cache (subset of
        /// `prompt_tokens`). Defaulted so older peers that predate the
        /// field still parse; `0` means "not reported", never a claim.
        #[serde(default)]
        cached_tokens: u32,
        /// Completed model calls in the turn (rounds). Defaulted for the
        /// same reason as `cached_tokens`; older daemons omit it.
        #[serde(default)]
        model_calls: u32,
        /// Model-call resends after retryable failures. Defaulted so older
        /// daemons that predate retry accounting still parse as zero.
        #[serde(default)]
        model_retries: u32,
        /// Orchestrator hand-off payload, when the turn ended by handing
        /// control to the preset's other model. Defaulted so older peers
        /// that predate the field still parse.
        #[serde(default)]
        handoff: Option<harness_core::TurnHandoff>,
        /// Messages replayed from the session store into this turn's context
        /// (`TurnOutcome::replayed`), so headless drivers can report it.
        #[serde(default)]
        replayed: Option<u64>,
    },
    TurnFailed {
        session_id: String,
        error: String,
    },
    ReasoningDelta {
        session_id: String,
        delta: String,
    },
    /// The model is thinking on an encrypted reasoning channel (no readable text);
    /// UIs show a thinking indicator from this.
    ThinkingEncrypted {
        session_id: String,
    },
    /// The turn loop is retrying a rate-limited opencode-free call (exact state).
    QuotaRetryNotice {
        session_id: String,
        attempt: u32,
        max_retries: u32,
        wait_secs: u64,
    },
    /// Zen's free route hit its per-IP limit on this session.
    QuotaLimitHit {
        session_id: String,
        segment_key: String,
        ip: Option<String>,
    },
    ContentDelta {
        session_id: String,
        delta: String,
    },
    ToolExecuting {
        session_id: String,
        name: String,
        arguments: serde_json::Value,
    },
    ToolOutput {
        session_id: String,
        name: String,
        chunk: String,
    },
    ToolExecuted {
        session_id: String,
        name: String,
        is_error: bool,
        output: String,
        /// Wall-clock seconds the call itself ran (see `AgentEvent::ToolExecuted`).
        ///
        /// Defaulted so a peer built before this field existed still parses: `luna web` can
        /// outlive the TUI that discovers it, and a missing key used to fail the whole event,
        /// which silently dropped every completed tool call from the live transcript.
        #[serde(default)]
        elapsed_secs: f32,
    },
    ContextTokensUpdated {
        session_id: String,
        tokens_used: u32,
        reset: bool,
    },
    CompactionStarted {
        session_id: String,
        forced: bool,
        #[serde(default)]
        background: bool,
    },
    CompactionFinished {
        session_id: String,
        turns: Option<usize>,
        messages: Option<usize>,
        summary: Option<String>,
        error: Option<String>,
        /// Mirrors `CompactionStarted::background`; defaults to `false` so an
        /// older daemon that omits it keeps its old visible behavior.
        #[serde(default)]
        background: bool,
    },
    MemorySaved {
        session_id: String,
        name: String,
        detail: Option<String>,
        status: String,
    },
    NoteSaved {
        session_id: String,
        name: String,
        detail: Option<String>,
        status: String,
    },
    MemoryPassStarted {
        session_id: String,
        model: String,
    },
    MemoryPassFinished {
        session_id: String,
        memories: usize,
        notes: usize,
    },
    Interrupted {
        session_id: String,
        text: String,
        reasoning: String,
        partial: String,
    },
    Steered {
        session_id: String,
        text: String,
    },
    /// Interim progress report from a persistent Work turn's `send_message`
    /// tool. The turn continues; this is not a final reply.
    PersistentMessage {
        session_id: String,
        text: String,
    },
    /// Harness notice that a persistent turn was kept open (plain answer
    /// intercepted) or yielded on a bound.
    PersistentHint {
        session_id: String,
        text: String,
    },
    SubagentStarted {
        session_id: String,
        id: String,
        goal: String,
    },
    SubagentProgress {
        session_id: String,
        id: String,
        activity: String,
    },
    SubagentFinished {
        session_id: String,
        id: String,
        success: bool,
        summary: String,
    },
    JobCompleted {
        session_id: String,
        job_id: String,
        command: String,
        status: String,
        elapsed_secs: u64,
    },
    ModelChanged {
        session_id: String,
        provider: String,
        model: String,
    },
    ApprovalRequested {
        request_id: String,
        session_id: String,
        request: ApprovalRequest,
    },
    ApprovalResolved {
        request_id: String,
        session_id: String,
    },
    ClarifyRequested {
        request_id: String,
        session_id: String,
        request: ClarifyRequest,
    },
    ClarifyResolved {
        request_id: String,
        session_id: String,
    },
    SudoRequested {
        request_id: String,
        session_id: String,
        command: String,
    },
    SudoResolved {
        request_id: String,
        session_id: String,
    },
    /// A screenshot or image was recorded for the session. `artifact` is the stored
    /// record's metadata (no inline bytes — clients fetch those from the content route).
    ArtifactRecorded {
        session_id: String,
        artifact: serde_json::Value,
    },
}

impl AppEvent {
    pub fn session_id(&self) -> &str {
        match self {
            Self::TurnStarted { session_id, .. }
            | Self::TurnFinished { session_id, .. }
            | Self::TurnFailed { session_id, .. }
            | Self::ReasoningDelta { session_id, .. }
            | Self::ThinkingEncrypted { session_id, .. }
            | Self::QuotaRetryNotice { session_id, .. }
            | Self::QuotaLimitHit { session_id, .. }
            | Self::ContentDelta { session_id, .. }
            | Self::ToolExecuting { session_id, .. }
            | Self::ToolOutput { session_id, .. }
            | Self::ToolExecuted { session_id, .. }
            | Self::ContextTokensUpdated { session_id, .. }
            | Self::CompactionStarted { session_id, .. }
            | Self::CompactionFinished { session_id, .. }
            | Self::MemorySaved { session_id, .. }
            | Self::NoteSaved { session_id, .. }
            | Self::MemoryPassStarted { session_id, .. }
            | Self::MemoryPassFinished { session_id, .. }
            | Self::Interrupted { session_id, .. }
            | Self::Steered { session_id, .. }
            | Self::PersistentMessage { session_id, .. }
            | Self::PersistentHint { session_id, .. }
            | Self::SubagentStarted { session_id, .. }
            | Self::SubagentProgress { session_id, .. }
            | Self::SubagentFinished { session_id, .. }
            | Self::JobCompleted { session_id, .. }
            | Self::ModelChanged { session_id, .. }
            | Self::ApprovalRequested { session_id, .. }
            | Self::ApprovalResolved { session_id, .. }
            | Self::ClarifyRequested { session_id, .. }
            | Self::ClarifyResolved { session_id, .. }
            | Self::SudoRequested { session_id, .. }
            | Self::SudoResolved { session_id, .. }
            | Self::ArtifactRecorded { session_id, .. } => session_id.as_str(),
        }
    }
}

pub type AppEventSender = broadcast::Sender<AppEvent>;

/// Convert a core [`AgentEvent`] into an [`AppEvent`] scoped to `session_id`.
pub fn from_agent_event(session_id: &str, event: AgentEvent) -> AppEvent {
    let sid = session_id.to_string();
    match event {
        AgentEvent::ReasoningDelta(delta) => AppEvent::ReasoningDelta {
            session_id: sid,
            delta,
        },
        AgentEvent::ThinkingEncrypted => AppEvent::ThinkingEncrypted { session_id: sid },
        AgentEvent::QuotaRetryNotice {
            attempt,
            max_retries,
            wait_secs,
        } => AppEvent::QuotaRetryNotice {
            session_id: sid,
            attempt,
            max_retries,
            wait_secs,
        },
        AgentEvent::QuotaLimitHit { segment_key, ip } => AppEvent::QuotaLimitHit {
            session_id: sid,
            segment_key,
            ip,
        },
        AgentEvent::ContentDelta(delta) => AppEvent::ContentDelta {
            session_id: sid,
            delta,
        },
        AgentEvent::ToolExecuting { name, arguments } => AppEvent::ToolExecuting {
            session_id: sid,
            name,
            arguments,
        },
        AgentEvent::ToolOutput { name, chunk } => AppEvent::ToolOutput {
            session_id: sid,
            name,
            chunk,
        },
        AgentEvent::ToolExecuted {
            name,
            is_error,
            output,
            elapsed_secs,
        } => AppEvent::ToolExecuted {
            session_id: sid,
            name,
            is_error,
            output,
            elapsed_secs,
        },
        AgentEvent::ContextTokensUpdated { tokens_used, reset } => AppEvent::ContextTokensUpdated {
            session_id: sid,
            tokens_used,
            reset,
        },
        AgentEvent::MemorySaved {
            name,
            detail,
            status,
        } => AppEvent::MemorySaved {
            session_id: sid,
            name,
            detail,
            status: status.as_str().to_string(),
        },
        AgentEvent::NoteSaved {
            name,
            detail,
            status,
        } => AppEvent::NoteSaved {
            session_id: sid,
            name,
            detail,
            status: status.as_str().to_string(),
        },
        AgentEvent::MemoryPassStarted { model } => AppEvent::MemoryPassStarted {
            session_id: sid,
            model,
        },
        AgentEvent::MemoryPassFinished { memories, notes } => AppEvent::MemoryPassFinished {
            session_id: sid,
            memories,
            notes,
        },
        AgentEvent::SubagentStarted { id, goal, .. } => AppEvent::SubagentStarted {
            session_id: sid,
            id,
            goal,
        },
        AgentEvent::SubagentProgress {
            id,
            activity,
            detail,
        } => {
            let label = match detail {
                Some(d) if !d.trim().is_empty() => format!("{activity} · {}", d.trim()),
                _ => activity,
            };
            AppEvent::SubagentProgress {
                session_id: sid,
                id,
                activity: label,
            }
        }
        AgentEvent::SubagentFinished { id, ok, summary } => AppEvent::SubagentFinished {
            session_id: sid,
            id,
            success: ok,
            summary,
        },
        AgentEvent::Interrupted {
            text,
            reasoning,
            partial,
        } => AppEvent::Interrupted {
            session_id: sid,
            text,
            reasoning,
            partial,
        },
        AgentEvent::Steered { text } => AppEvent::Steered {
            session_id: sid,
            text,
        },
        AgentEvent::PersistentMessage { text } => AppEvent::PersistentMessage {
            session_id: sid,
            text,
        },
        AgentEvent::PersistentHint { text } => AppEvent::PersistentHint {
            session_id: sid,
            text,
        },
        AgentEvent::CompactionStarted { forced, background } => AppEvent::CompactionStarted {
            session_id: sid,
            forced,
            background,
        },
        AgentEvent::CompactionFinished {
            folded,
            error,
            background,
        } => AppEvent::CompactionFinished {
            session_id: sid,
            turns: folded.as_ref().map(|f| f.turns),
            messages: folded.as_ref().map(|f| f.messages),
            summary: folded.and_then(|f| f.summary),
            error,
            background,
        },
        AgentEvent::ArtifactRecorded { artifact } => AppEvent::ArtifactRecorded {
            session_id: sid,
            // Metadata only: `data_url` is `#[serde(skip)]`, so inline bytes stay in the
            // store and are served by the content route on demand.
            artifact: serde_json::to_value(&artifact).unwrap_or(serde_json::Value::Null),
        },
    }
}

/// Convert a [`SubagentTaskEvent`] into an [`AppEvent`].
pub fn from_subagent_event(session_id: &str, event: SubagentTaskEvent) -> AppEvent {
    let sid = session_id.to_string();
    match event {
        SubagentTaskEvent::Started { id, goal, session } => AppEvent::SubagentStarted {
            session_id: session.unwrap_or_else(|| sid.clone()),
            id,
            goal,
        },
        SubagentTaskEvent::Progress {
            id,
            activity,
            session,
            ..
        } => {
            let label = match activity {
                SubagentActivity::ModelStreaming => "streaming".to_string(),
                SubagentActivity::ToolStarted { name, .. } => format!("{name} running"),
                SubagentActivity::ToolFinished { name, is_error, .. } => {
                    format!("{name} {}", if is_error { "failed" } else { "done" })
                }
                SubagentActivity::ToolOutput { name, chunk } => {
                    let newest = chunk
                        .lines()
                        .rev()
                        .find(|line| !line.trim().is_empty())
                        .map(str::trim);
                    match newest {
                        Some(line) if !line.is_empty() => {
                            let short: String = line.chars().take(60).collect();
                            format!("{name} · {short}")
                        }
                        _ => format!("{name} running"),
                    }
                }
            };
            AppEvent::SubagentProgress {
                session_id: session.unwrap_or_else(|| sid.clone()),
                id,
                activity: label,
            }
        }
        SubagentTaskEvent::Finished { record } => {
            // Carry the full (bounded) result so the transcript card can
            // preview its first 4–5 lines; the log keeps the rest.
            let (success, summary) = match &record.status {
                SubagentStatus::Completed { reply, .. } => {
                    (true, reply.chars().take(4_000).collect::<String>())
                }
                SubagentStatus::Failed { error, .. } => (false, error.clone()),
                SubagentStatus::Paused { .. } => (true, "paused".to_string()),
                SubagentStatus::Running => (true, "finished".to_string()),
            };
            AppEvent::SubagentFinished {
                session_id: record.parent_session.clone().unwrap_or(sid),
                id: record.id,
                success,
                summary,
            }
        }
    }
}

#[cfg(test)]
mod compaction_finished_tests {
    use super::*;

    #[test]
    fn compaction_finished_carries_the_background_flag() {
        let evt = AppEvent::CompactionFinished {
            session_id: "s1".to_string(),
            turns: Some(1),
            messages: Some(2),
            summary: Some("sum".to_string()),
            error: None,
            background: true,
        };
        let json = serde_json::to_string(&evt).unwrap();
        match serde_json::from_str::<AppEvent>(&json).unwrap() {
            AppEvent::CompactionFinished { background, .. } => assert!(background),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn missing_background_defaults_to_visible_for_older_daemons() {
        let json = r#"{"kind":"compaction_finished","session_id":"s1","turns":null,"messages":null,"summary":"sum","error":null}"#;
        match serde_json::from_str::<AppEvent>(json).unwrap() {
            AppEvent::CompactionFinished { background, .. } => assert!(!background),
            _ => panic!("wrong variant"),
        }
    }
}
