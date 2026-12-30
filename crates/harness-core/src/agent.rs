//! The agent loop: types and wiring live here, the turn/fold/gate/prompt/session mechanics in the
//! topical submodules below.

mod dispatch;
mod doom_loop;
mod fold;
mod gate;
mod interrupt;
mod prompt;
mod session_ops;
mod turn;

pub use dispatch::TOOL_READ_IMAGE_MARKER;
pub use interrupt::{InterruptHandle, InterruptOutcome};

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::approval::{ApprovalSettings, Approver, DenyAll};
use crate::checkpoint::CheckpointController;
use crate::error::HarnessError;
use crate::hooks::HookRunner;
use crate::permission::PermissionEngine;
use crate::saver::{BackgroundSaver, MemorySaveStatus, SaveStatus, SaverHook};
use crate::session::{CompactionOutcome, SessionStore};
use crate::traits::*;
use crate::types::*;

/// Fraction of a model's context window a fold may fill before it fires.
///
/// The remaining 30% is headroom, not waste: the summary call itself replays part of the folded
/// transcript plus the provider's system prompt, and the turn that crosses the bar still has to
/// finish with a reply and another tool round. A threshold at 100% is not a bound — it is a
/// request that fails.
pub const FOLD_CONTEXT_FRACTION_NUMERATOR: usize = 7;
pub const FOLD_CONTEXT_FRACTION_DENOMINATOR: usize = 10;

/// The threshold a fold actually fires at: `configured`, tightened when the model's window is
/// known.
///
/// A bar above the window is not a bound — it fires only after the provider has refused the
/// request — so the window wins whenever it is lower.
pub fn fold_threshold(configured: usize, context_window: Option<usize>) -> usize {
    match context_window {
        Some(window) if window > 0 => configured.min(
            window.saturating_mul(FOLD_CONTEXT_FRACTION_NUMERATOR)
                / FOLD_CONTEXT_FRACTION_DENOMINATOR,
        ),
        _ => configured,
    }
}

/// Fraction of the model window above which a fold may no longer wait until the next turn.
///
/// The ordinary bar is deliberately soft: a fold that lands just after the request it was meant
/// to bound is still useful, and making every crossing wait for the summariser put a whole model
/// call between the user's prompt and its answer. This bar is the hard one. A transcript past it
/// may be refused outright, so the fold runs before the first model call even though it delays
/// that turn.
pub const FOLD_URGENT_FRACTION_NUMERATOR: usize = 9;
pub const FOLD_URGENT_FRACTION_DENOMINATOR: usize = 10;

/// The hard ceiling for the model window, or `None` when the host did not report one.
pub fn urgent_fold_threshold(context_window: Option<usize>) -> Option<usize> {
    match context_window {
        Some(window) if window > 0 => Some(
            window.saturating_mul(FOLD_URGENT_FRACTION_NUMERATOR)
                / FOLD_URGENT_FRACTION_DENOMINATOR,
        ),
        _ => None,
    }
}

/// Fraction of the model window replayed from the session store before the fold even runs.
///
/// `session.resume_max_messages` bounds rows, not tokens: a 200-row agentic window measured about
/// 365k heuristic tokens, which can exceed a 256k model's whole window. Replaying at three fifths
/// of the window leaves room for the system prompt, the new user line, a reply and the next tool
/// round — and stays below the 70% fold bar, so a normal resume does not immediately fold.
pub const REPLAY_CONTEXT_FRACTION_NUMERATOR: usize = 3;
pub const REPLAY_CONTEXT_FRACTION_DENOMINATOR: usize = 5;

/// The token budget for replayed history, or `None` when the window is unknown.
pub fn replay_token_budget(context_window: Option<usize>) -> Option<usize> {
    match context_window {
        Some(window) if window > 0 => Some(
            window.saturating_mul(REPLAY_CONTEXT_FRACTION_NUMERATOR)
                / REPLAY_CONTEXT_FRACTION_DENOMINATOR,
        ),
        _ => None,
    }
}

/// Agent-loop tunables. Deserialized from the `agent:` section of `~/.luna/config.yaml`
/// (see `crate::config`), which is why the defaults below are the single source of truth for the
/// config file's `agent.*` defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    pub max_consecutive_failures: usize,
    pub require_hitl_for_mutation: bool,
    pub system_prompt_prefix: Option<String>,
    /// When specified, completely replaces the default system prompt template (used for specialized subagents).
    pub system_prompt_override: Option<String>,
    /// Runtime-only persona text from the active profile. Never read from the config file: the
    /// profile loader sets it after resolution, so a profile cannot be edited through `config set`.
    #[serde(skip)]
    pub profile_persona: Option<String>,
    /// Runtime-only behavior text from the active profile. See [`Self::profile_persona`].
    #[serde(skip)]
    pub profile_behavior: Option<String>,
    /// Runtime-only: this session is rendered by the full-screen TUI, which understands Markdown
    /// tables and a small ANSI SGR palette. Never read from the config file.
    #[serde(skip)]
    pub tui_output: bool,
    /// Runtime-only: voice mode is active, requiring conversational, voice-compatible output summaries suitable for text-to-speech.
    #[serde(skip)]
    pub voice_mode: bool,
    /// Runtime-only orchestrator role & subagent-pool instructions; `None` for non-orchestrators.
    /// Set for the planner phase: substituted into the orchestrator prompt template.
    #[serde(skip)]
    pub orchestrator_prompt: Option<String>,
    /// Runtime-only block appended to the *ordinary* system prompt for the executor phase:
    /// the model that takes over after `implement` gets the plain coding prompt plus only
    /// the hand-back instruction, never the orchestrator template or an executor identity.
    /// Mutually exclusive with `orchestrator_prompt` (see `Agent::set_orchestrator_prompt`
    /// and `Agent::set_orchestrator_plain_prompt`).
    #[serde(skip)]
    pub orchestrator_plain_prompt: Option<String>,
    /// Estimated transcript size at which the oldest turns are summarised.
    pub compact_at_tokens: usize,
    /// Trailing user turns kept verbatim when compacting.
    pub keep_recent_turns: usize,
    /// Model that writes the summary; `None` means the session's model.
    pub compaction_model: Option<String>,
    /// Provider that serves the compaction call; `None` means the session's provider.
    pub compaction_provider: Option<String>,
    /// Model used by the background engineer agent; `None` means the session's model.
    pub engineer_model: Option<String>,
    /// Provider used by the background engineer agent; `None` means the session's provider.
    pub engineer_provider: Option<String>,
    /// Whether saved-memory tools, retrieval, and the background saver are active this session.
    #[serde(default = "default_true")]
    pub memory_enabled: bool,
    /// Whether note tools and the note protocol are active this session.
    #[serde(default = "default_true")]
    pub notes_enabled: bool,
    /// Whether skill tools and skill commands are active this session.
    #[serde(default = "default_true")]
    pub skills_enabled: bool,
    /// Whether `mcp__*` tools and the MCP prompt block are active this session.
    #[serde(default = "default_true")]
    pub mcp_enabled: bool,
    /// Root directory of the workspace. Injected into system prompt so the model knows its working directory.
    #[serde(default)]
    pub workspace_root: Option<PathBuf>,
    /// Mode for memory and note persistence: Session writer vs Background saver.
    #[serde(default)]
    pub memory_mode: crate::config::MemoryMode,
    /// Optional project scope filter for active memories in this session.
    /// `None` means all memories are passed (the default).
    #[serde(default)]
    pub memory_project_filter: Option<String>,
    /// Maximum number of memory cards passed to the model in the per-turn
    /// "Active Memories" block. Clamped to 1 by callers; validated to 1..=50.
    #[serde(default = "default_cards_per_turn")]
    pub memory_cards_per_turn: usize,
    /// Whether automatic compaction is enabled when transcript crosses threshold.
    #[serde(default = "default_auto_compact_enabled")]
    pub auto_compact_enabled: bool,
    /// Token threshold at which automatic compaction triggers (100k - 1M).
    #[serde(default = "default_auto_compact_threshold")]
    pub auto_compact_threshold: usize,
    /// Turns kept verbatim when automatic compaction triggers.
    ///
    /// This is a *retained* count, like [`Self::keep_recent_turns`], not a count of turns to
    /// Percentage of transcript context to compact into a summary (1% - 90%).
    /// When set (or default), auto-compaction targets this percentage of context tokens.
    #[serde(default = "default_auto_compact_percent")]
    pub auto_compact_percent: Option<usize>,
    /// Number of newest turns each auto-compaction fold keeps verbatim.
    #[serde(default = "default_auto_compact_turns")]
    pub auto_compact_turns: usize,
    /// List of skill names pinned globally across sessions.
    #[serde(default)]
    pub pinned_skills: Vec<String>,
    /// Runtime resolved instructions for pinned skills: `(name, instructions)`.
    #[serde(skip)]
    pub pinned_skill_instructions: Vec<(String, String)>,
    /// Active user-defined priority instructions (`/instructions`) included in every system prompt.
    #[serde(skip)]
    pub priority_instructions: Vec<String>,
    /// The active model's context window in tokens, when the caller knows it.
    ///
    /// Compaction is a bound on the model's context, so one fixed token bar cannot be right for
    /// every model: 300k folds late on a 256k window and early on a 1M one. When set, the fold
    /// threshold is clamped to [`FOLD_CONTEXT_FRACTION_NUMERATOR`] /
    /// [`FOLD_CONTEXT_FRACTION_DENOMINATOR`] of this, leaving room for the summary request, the
    /// reply, and the next tool round. `None` keeps the configured thresholds as they are — the
    /// host may not know the window (tests, embedded callers, a new provider).
    #[serde(default)]
    pub context_window: Option<usize>,
    /// How many read-only calls may run in parallel (default 4).
    #[serde(default = "default_max_parallel_tool_calls")]
    pub max_parallel_tool_calls: usize,
    /// When true, this agent is a specialist team member (NOT the orchestrator) and is
    /// strictly forbidden from calling `delegate_task` or orchestrator-only `team_*` controls.
    #[serde(skip)]
    pub is_team_worker: bool,
    /// Runtime-only teammate roster & communication block injected into every team member's
    /// system prompt so teammates know each other's jobs and messaging tools.
    #[serde(skip)]
    pub team_context: Option<String>,
}

fn default_max_parallel_tool_calls() -> usize {
    4
}

fn default_cards_per_turn() -> usize {
    12
}

fn default_auto_compact_percent() -> Option<usize> {
    Some(50)
}

fn default_auto_compact_enabled() -> bool {
    true
}

fn default_true() -> bool {
    true
}

/// The wait between automatic retries of one model call: exactly 5 seconds, every time.
///
/// One fixed wait for every retryable error, whatever `Retry-After` the provider stated:
/// a stated window can be hours long (Zen's free-limit reset is ~9–16h out), and honoring
/// it parks the turn — and the user — past the point where anything can change. Five
/// seconds is long enough for a network reset on the user's side (data toggle → fresh IP →
/// fresh per-IP rate bucket, or the built-in bypass toggle) to land the next retry on its
/// own, and the attempt limit (`MODEL_RETRY_LIMIT` in `agent::turn`) is what bounds the
/// hammering when nothing changes — never the wait growing.
pub const RETRY_WAIT_SECS: u64 = 5;

/// How long to wait before retrying a failed model request: exactly
/// [`RETRY_WAIT_SECS`], regardless of attempt or stated `Retry-After`.
pub fn retry_delay_secs(_error: &HarnessError, _attempt: u32) -> u64 {
    RETRY_WAIT_SECS
}

/// Jitter is a quarter of the base delay, bounded so a short backoff still spreads out and a long
/// one does not turn into minutes of extra wait.
const RETRY_JITTER_PER_SEC_MS: u64 = 250;
const RETRY_JITTER_MIN_MS: u64 = 100;
const RETRY_JITTER_MAX_MS: u64 = 1_500;

/// How long to wait before retrying a failed model request, with jittered exponential backoff
/// to avoid thundering herd contention on 429/503 responses.
pub fn retry_delay_with_jitter(error: &HarnessError, attempt: u32) -> std::time::Duration {
    let base_secs = retry_delay_secs(error, attempt);
    let max_jitter_ms =
        (base_secs * RETRY_JITTER_PER_SEC_MS).clamp(RETRY_JITTER_MIN_MS, RETRY_JITTER_MAX_MS);
    let jitter_ms = rand::random::<u64>() % max_jitter_ms;
    std::time::Duration::from_millis(base_secs * 1000 + jitter_ms)
}

fn default_auto_compact_threshold() -> usize {
    crate::config::AUTO_COMPACT_DEFAULT_THRESHOLD
}

fn default_auto_compact_turns() -> usize {
    20
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_consecutive_failures: 5,
            require_hitl_for_mutation: true,
            system_prompt_prefix: None,
            system_prompt_override: None,
            profile_persona: None,
            profile_behavior: None,
            tui_output: false,
            voice_mode: false,
            orchestrator_prompt: None,
            orchestrator_plain_prompt: None,
            // Same 1M default as the auto-compact bar: this caps the auto bar
            // (`auto_compact_threshold.min(compact_at_tokens)`) and is the
            // non-auto fold bar, so a 500k value here would fold a 1M-default
            // model at 500k no matter what the auto threshold says. Fold
            // time still clamps to 70% of the model's known window.
            compact_at_tokens: 1_000_000,
            keep_recent_turns: 8,
            compaction_model: None,
            compaction_provider: None,
            engineer_model: None,
            engineer_provider: None,
            memory_enabled: true,
            notes_enabled: true,
            skills_enabled: true,
            mcp_enabled: true,
            workspace_root: None,
            memory_mode: crate::config::MemoryMode::Session,
            memory_project_filter: None,
            memory_cards_per_turn: 12,
            auto_compact_enabled: true,
            auto_compact_threshold: crate::config::AUTO_COMPACT_DEFAULT_THRESHOLD,
            auto_compact_percent: None,
            auto_compact_turns: 20,
            pinned_skills: Vec::new(),
            pinned_skill_instructions: Vec::new(),
            priority_instructions: Vec::new(),
            context_window: None,
            max_parallel_tool_calls: 4,
            is_team_worker: false,
            team_context: None,
        }
    }
}

impl AgentConfig {
    /// Skill names that can unlock a tool when Skills are enabled.
    ///
    /// Returns an empty slice for always-available core tools.
    pub fn required_skills_for_tool(name: &str) -> &'static [&'static str] {
        if name.starts_with("desktop_") {
            &["agent-desktop"]
        } else if name.starts_with("profile_") {
            &["profile", "automation"]
        } else {
            &[]
        }
    }

    /// Whether a tool may run under the session's runtime feature toggles.
    ///
    /// This is the single place that maps a tool name to the feature that owns it, so the turn
    /// loop's tool list and the dispatcher's rejection check can never disagree about what
    /// `/memory off`, `/notes off`, `/skills off`, or `/mcp off` actually disabled.
    pub fn tool_enabled(&self, name: &str) -> bool {
        if self.is_team_worker
            && matches!(
                name,
                "delegate_task" | "team_spawn" | "team_pause" | "team_kill"
            )
        {
            return false;
        }
        if name.starts_with("mcp__") {
            return self.mcp_enabled;
        }
        if !Self::required_skills_for_tool(name).is_empty() {
            return self.skills_enabled;
        }
        match name {
            "save_memory" | "update_memory" | "forget_memory" => {
                self.memory_enabled && !self.memory_mode.is_background()
            }
            "memory_search" => self.memory_enabled,
            "save_note" | "update_note" | "delete_note" => {
                self.notes_enabled && !self.memory_mode.is_background()
            }
            "read_note" | "search_notes" | "list_notes" => self.notes_enabled,
            "skill_view" | "skills_list" => self.skills_enabled,
            _ => true,
        }
    }
}

/// What the fold targets (percentage of tokens, count of turns, a token budget, or everything).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldTarget {
    Percent(usize),
    Turns(usize),
    Tokens(usize),
    /// Fold the whole live transcript; nothing stays verbatim. Explicit `/compact` only.
    All,
}

/// Target total context size (in tokens) that an explicit `/compact` aims to land at,
/// accounting for the static system prompt, the summary checkpoint, and the kept tail.
pub const EXPLICIT_COMPACT_TARGET_TOKENS: usize = 30_000;

/// Estimated token budget reserved for the summary checkpoint written by `/compact`.
const EXPLICIT_COMPACT_SUMMARY_OVERHEAD_TOKENS: usize = 1_500;

/// When the transcript gets folded, and how much of it stays verbatim afterwards.
///
/// There is one fold in this harness, so there is one policy for it: the auto-compact settings
/// when that feature is on, the long-standing `compact_at_tokens` / `keep_recent_turns` pair when
/// it is not — plus the explicit `/compact` policy ([`Agent::explicit_fold_policy`]), which
/// folds everything and ignores both. Auto-compact moves the bar and the kept tail — nothing
/// else. Everything a fold does (summarising, writing the summary back, bounding the sent
/// vector, announcing the new size) comes
/// from [`Agent::compact_now`] either way. On OpenCode's agent routes the automatic policy is
/// disabled (`usize::MAX` bar, no ceiling); only the explicit policy folds there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FoldPolicy {
    /// Fold once the transcript estimate crosses this many tokens.
    threshold: usize,
    /// Above this many tokens a fold runs before the request instead of behind it. `None` when
    /// the host did not report the model's window.
    ceiling: Option<usize>,
    /// Target percentage or count of turns.
    target: FoldTarget,
}

/// The provider and model that write summaries. A separate provider is what makes a failing
/// compaction reachable (point `agent.compaction_provider` at a provider with no credentials).
#[derive(Clone)]
pub struct CompactionSetup {
    pub provider: Arc<dyn ModelProvider>,
    pub model: String,
}

/// The session a run appends to and replays from.
pub struct SessionBinding {
    pub store: Arc<dyn SessionStore>,
    pub session_id: String,
    /// Messages replayed at most, from `session.resume_max_messages`.
    pub resume_max_messages: usize,
}

/// What a replay did, for the caller to report.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayNotice {
    pub session_id: String,
    pub replayed: usize,
    pub total: usize,
}

/// What this turn's compaction did, for the caller to report.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionNotice {
    pub session_id: String,
    /// User turns folded into the summary.
    pub turns: usize,
    /// Messages folded into the summary. A fold that took no whole turn is still a fold.
    pub messages: usize,
    /// The generated summary text, if available.
    pub summary: Option<String>,
}

/// Tool execution info recorded during a turn.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnToolCall {
    pub name: String,
    pub arguments: serde_json::Value,
    pub output: String,
    pub is_error: bool,
    /// Refused by the gate or a permission rule rather than attempted and failing. A caller that
    /// reports status (a headless run, CI) needs the difference: a denial means the work did not
    /// happen on purpose, not that the tool misbehaved.
    pub denied: bool,
}

/// Events emitted during agent execution loop for live observing.
///
/// TTFT instrumentation boundary: core stamps no first-token time on these
/// events today. A future TTFT probe must observe the first
/// [`AgentEvent::ContentDelta`]/[`AgentEvent::ToolExecuting`] here in the
/// agent loop and carry that stamp into `TurnOutcome`; the provider
/// streaming boundary (`StreamAccumulator` in `agent::turn`) is where the
/// first delta is forwarded, not rendered into a footer value. Until a
/// `first_token_ms` field exists, TTFT stays unmeasured rather than `0ms`.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// One increment of the model's reasoning, emitted as it arrives so the UI can show thinking
    /// while it is still being produced. Concatenating every delta yields the turn's reasoning.
    ReasoningDelta(String),
    /// The model is thinking on an encrypted reasoning channel (Zen/OpenRouter
    /// `reasoning.encrypted`): no readable reasoning text exists. UIs show a thinking
    /// indicator from this instead of leaving the turn apparently idle.
    ThinkingEncrypted,
    /// One increment of the model's visible reply text, emitted as it arrives so a TUI can
    /// stream the response live. Concatenating every delta yields the turn's final reply.
    ContentDelta(String),
    ToolExecuting {
        name: String,
        arguments: serde_json::Value,
    },
    /// A chunk of a running tool's output, emitted as it arrives.
    ///
    /// Only tools that override [`crate::traits::Tool::execute_with_progress`] produce this; the
    /// chunk boundaries are the reader's, not the tool's, so a consumer should buffer text rather
    /// than assume lines. The complete output still arrives with `ToolExecuted`.
    ToolOutput { name: String, chunk: String },
    ToolExecuted {
        name: String,
        output: String,
        is_error: bool,
        /// Wall-clock seconds the call itself ran, measured where it executed (per call, so a
        /// parallel batch stamps each call with its own time, not the batch's last reset).
        elapsed_secs: f32,
    },
    /// A message arrived while a model call was streaming: the call was cut short, `text` is the
    /// user's message that continues the same turn, and `reasoning`/`partial` are what the model
    /// had produced before the cut. The partial reply is kept in the transcript, marked, so a
    /// resume shows what was said instead of pretending the call never happened.
    Interrupted {
        text: String,
        reasoning: String,
        partial: String,
    },
    /// A steering message arrived and was injected mid-turn into conversation context.
    Steered { text: String },
    /// A fold of the oldest turns is underway: the summary call is in flight and the transcript
    /// will be rewritten when it lands. Emitted for both the automatic pass at the top of a turn
    /// and an explicit `/compact`, which is why it carries `forced`.
    ///
    /// A UI needs this to animate: the fold can take seconds, and without a start event the only
    /// evidence of it is the summary that appears afterwards.
    CompactionStarted {
        forced: bool,
        /// True for the silent background pass: the fold runs behind the turn,
        /// so observers must not surface the spinner or the summary — only
        /// keep the `compacting` queueing flag live.
        background: bool,
    },
    /// The fold finished, whatever came of it: `folded` is the summary that replaced the oldest
    /// turns, `error` is why a fold the user asked for did not happen. Both `None` means there was
    /// nothing to fold (or an automatic fold failed and the turn continued on the full transcript).
    CompactionFinished {
        folded: Option<CompactionNotice>,
        error: Option<String>,
        /// Mirrors [`Self::CompactionStarted::background`]: a background fold
        /// stays silent, so a UI that only learns of the fold from events
        /// must key its display on this flag, never on transient spinner state.
        background: bool,
    },
    /// The transcript's own estimate changed. `reset` is true only when a fold retired history and
    /// the figure describes the transcript that will be sent next — an explicit `/compact` between
    /// turns, or an automatic fold the running turn has just adopted. Those are the reasons the
    /// number may *fall*: an ordinary update can recompute a smaller figure at a turn boundary (the
    /// provider counts a prompt more tightly than the character heuristic, or the newest stored
    /// report does not cover the tail), and a gauge that fell there read as a reset rather than as
    /// a measurement. A UI that holds a high-water mark must still take a `reset` value even when
    /// it is lower.
    ContextTokensUpdated { tokens_used: u32, reset: bool },
    /// The background saver wrote one memory record.
    ///
    /// The pass runs detached after the reply, so this arrives while the session is idle. `name`
    /// is the model's friendly name when it gave one, otherwise the record's `subject.predicate`
    /// id; `status` says whether the write created a record or replaced an active one.
    MemorySaved {
        name: String,
        detail: Option<String>,
        status: MemorySaveStatus,
    },
    /// The background saver wrote, updated, archived, or merged one note.
    ///
    /// Like [`AgentEvent::MemorySaved`] this arrives after the reply, while the session is idle.
    /// `name` is the note's title (the human name), not its slug.
    NoteSaved {
        name: String,
        detail: Option<String>,
        status: SaveStatus,
    },
    /// A screenshot or image was recorded for the session (a tool produced it, or the
    /// user attached it). Carries the stored record so a UI can surface it live — in the
    /// producing tool's drawer and in the session's artifact list — instead of only
    /// discovering it from a later re-read of the store.
    ArtifactRecorded {
        artifact: crate::session::ArtifactRecord,
    },
    /// A background memory distillation pass has begun.
    MemoryPassStarted { model: String },
    /// A background memory distillation pass has completed.
    MemoryPassFinished { memories: usize, notes: usize },
    /// A provider-native subagent session started.
    SubagentStarted {
        id: String,
        goal: String,
        agent_session: Option<String>,
    },
    /// Progress update from a running provider-native subagent session.
    SubagentProgress {
        id: String,
        activity: String,
        detail: Option<String>,
    },
    /// A provider-native subagent session finished.
    SubagentFinished {
        id: String,
        ok: bool,
        summary: String,
    },
    /// The model sent an interim message with the `send_message` tool while
    /// a persistent Work run is armed. Unlike a final reply this does not
    /// end the turn; the UI shows it as progress and keeps the turn open.
    PersistentMessage { text: String },
    /// A persistent Work turn tried to end on a plain answer while authorized
    /// work remained, so the harness kept it open with a hint instead. The
    /// UI can show why the turn is still running.
    PersistentHint { text: String },
    /// The turn loop is about to retry a rate-limited Zen free-route call: exact state
    /// for the dedicated opencode-free notice (attempt k of n, wait s). Emitted instead
    /// of the generic "Model busy/overloaded" reasoning line for this provider only.
    QuotaRetryNotice {
        attempt: u32,
        max_retries: u32,
        wait_secs: u64,
    },
    /// Zen's free route answered its free-limit shape for this turn's segment.
    /// Emitted by the provider client (via a registered quota callback) at the moment
    /// the limit is hit, so the recovery loop can toggle data and continue the turn.
    QuotaLimitHit {
        /// sha256 hex of the public IP at hit time (the segment key).
        segment_key: String,
        /// The public IP at hit time, when detection had one.
        ip: Option<String>,
    },
}

pub type AgentObserver = Arc<dyn Fn(AgentEvent) + Send + Sync>;

/// Who takes the next turn, when a turn ends by handing control to the other model.
///
/// An orchestrator preset runs two models over one conversation: the planner reads and plans, the
/// executor edits and verifies. The hand-off is a turn boundary, not a new session — the
/// transcript, the approvals and the checkpoints stay the caller's.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TurnHandoff {
    /// The planner handed a finished plan to the executor model.
    Executor { plan: String },
    /// The executor handed control back. `done: false` means friction (a verification step failed
    /// twice, behaviour diverged from the plan, or the plan left a design choice unsettled), which
    /// sends the turn back to the planner for a repaired plan rather than a wrap-up.
    Planner { report: String, done: bool },
}

/// Everything a turn produced: the reply, plus what the console should say about persistence.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutcome {
    pub reply: String,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<TurnToolCall>,
    /// `Some` whenever the run is bound to a session.
    pub replayed: Option<ReplayNotice>,
    // No `compaction` field: a turn no longer waits for a fold, so it has no fold result to report.
    // A fold is announced by `AgentEvent::CompactionStarted` / `CompactionFinished`, which arrive
    // while the turn runs and long after it returns.
    /// Provider-reported tokens summed over every model call in this turn, when the provider
    /// reported any. `None` is "unknown", never "zero".
    pub usage: Option<TokenUsage>,
    /// Wall-clock time the turn took, including tool execution and retries.
    pub duration_ms: u64,
    // No TTFT/first-token field yet: TTFT is stamped at the provider-to-agent
    // streaming boundary (first ContentDelta/ToolExecuting forwarded by
    // StreamAccumulator in agent::turn), not derivable from duration_ms here.
    // A v2 slice adds an optional first_token_ms at that boundary; until then
    // leave it absent rather than a fabricated 0.
    /// Completed model calls in this turn (rounds that produced a response).
    ///
    /// Retries of one call count once: this is the number of assistant
    /// messages the turn stored, which is what "avg per round" divides by.
    /// `0` for hand-built outcomes that predate the counter.
    pub model_calls: u32,
    /// Model-call resends after retryable failures in this turn. A retry that
    /// eventually succeeds is counted once per resend; `0` is also the legacy
    /// default for hand-built outcomes and older daemon events.
    pub model_retries: u32,
    /// `Some` when the turn ended by handing control to the other model of an orchestrator
    /// preset. The caller continues the same session on that model; `None` means the turn ended
    /// on its own.
    pub handoff: Option<TurnHandoff>,
}

pub struct Agent<P, M, N, R>
where
    P: ModelProvider + 'static,
    M: MemoryEngine + 'static,
    N: NotesEngine + 'static,
    R: ToolRegistry + 'static,
{
    provider: Arc<P>,
    memory: Arc<M>,
    notes: Arc<N>,
    registry: Arc<R>,
    config: AgentConfig,
    approver: Arc<dyn Approver>,
    permissions: PermissionEngine,
    approval: ApprovalSettings,
    compaction: Option<CompactionSetup>,
    session: Option<SessionBinding>,
    hooks: Option<Arc<HookRunner>>,
    checkpoints: Option<Arc<CheckpointController>>,
    observer: Option<AgentObserver>,
    reasoning_effort: Option<ReasoningEffort>,
    steer_queue: Arc<Mutex<VecDeque<String>>>,
    /// The soft-interrupt channel: stops one model call without ending the turn.
    interrupt: Arc<InterruptHandle>,
    /// The independent memory writer, when `memory.mode` is `background`.
    saver: Option<SaverHook>,
    /// Completed turns in this agent's lifetime; the saver's interval counts turns, not wall time.
    turns_completed: AtomicUsize,
    /// Fingerprint of the transcript the last successful automatic pass read.
    ///
    /// The interval pass and the idle pass see overlapping windows of the same conversation, so
    /// without this an unchanged tail is sent to the saver model twice. `/remember` ignores it:
    /// an explicit request always runs.
    saver_fingerprint: Arc<Mutex<Option<u64>>>,
    /// Sticky project focus inferred automatically after Turn 1 when no manual
    /// `memory_project_filter` is pinned. Keeps Turn 1 broad/global, then focuses memory
    /// retrieval on the active project (plus linked context & universal user rules).
    auto_project_focus: Arc<Mutex<Option<String>>>,
    /// Legacy one-shot host-respawn flag, kept for hosts that still consume it.
    ///
    /// The free-route IP-reset path no longer sets this: `stream_completion`
    /// resends the same round inside the turn, so no host (daemon, classic, or
    /// subagent) needs to respawn a `/continue` turn. Retained so existing
    /// consumers keep compiling; new code must not arm it.
    resume_after_stop: Arc<AtomicBool>,
    /// Armed immediately after an IP-reset `/continue` handoff so this specific
    /// agent/session (main or subagent) watches for real model output within
    /// `quota_recovery::post_reset_timeout_secs()`. Cleared on the first real
    /// text/reasoning/thinking/tool event; on timeout, stops and retries `/continue`.
    post_reset_watch_pending: Arc<AtomicBool>,
    /// `true` while an automatic fold is in flight.
    ///
    /// The fold runs off the turn's path, so a later turn can arrive while the summary call is
    /// still going. This is what stops that turn from starting a second fold over the same
    /// transcript: one fold at a time, and the next turn reaps the result.
    fold_in_flight: Arc<AtomicBool>,
    /// Set when compaction in the active turn produces no fold or fails, preventing repeated retries.
    fold_disabled_this_turn: Arc<AtomicBool>,
    /// Cross-turn circuit breaker for automatic folds: the transcript estimate at which the
    /// last automatic fold failed or found nothing to fold.
    ///
    /// `fold_disabled_this_turn` only covers one turn and is reset at the start of the next, so
    /// a summariser that keeps failing (or a transcript the policy cannot shrink) re-spawned a
    /// fold — and its animation — on every turn indefinitely. While latched, automatic folds
    /// stay off until the transcript has roughly doubled past the failing size, a fold has
    /// succeeded since, or the user asks for `/compact` by hand (which never reads the latch).
    fold_failure_latch: Arc<Mutex<Option<usize>>>,
    /// Completed fold outcome delivered asynchronously from background compaction task.
    completed_fold: Arc<Mutex<Option<CompactionOutcome>>>,
    /// The session's todo scope, set by the host alongside the registered
    /// `todo_list` tool. The agent re-reads it before every model call and
    /// injects any unfinished tasks, so a task survives turns, tool rounds and
    /// compaction without the model having to remember (or re-ask for) it.
    /// `None` (tests, embedded callers that never wired a scope) disables only
    /// the injection — the tool itself works from its own scope as before.
    todo_scope: Option<crate::tools::TodoScope>,
    /// Persistent Work controls for this agent's session, when a Work run is
    /// armed here. Shared with the turn loop, the `send_message` tool, and
    /// forks, so an in-turn sleeper and the loop that decides whether a plain
    /// answer may end the turn read the same counters. `None` = no persistent
    /// run (ordinary turns end on the first tool-free reply, as always).
    persistent: Option<crate::work::PersistentControls>,
}

/// Closes the turn's checkpoint on every exit path, including `?` and panics.
pub(super) struct CheckpointGuard<'a> {
    controller: Option<&'a CheckpointController>,
}

/// Clears [`Agent::fold_in_flight`] however the fold ends — including a panic inside the spawned
/// task. A flag left set by a fold that never finished would silently disable folding for the rest
/// of the session, which is the one failure mode worse than a fold that ran twice.
pub(super) struct FoldInFlight(pub(super) Arc<AtomicBool>);

impl Drop for FoldInFlight {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Clears in-flight fold outcome when a turn finishes so subsequent turns replay fresh from store.
pub(super) struct FoldReaperGuard<'a>(&'a Mutex<Option<CompactionOutcome>>);

impl Drop for FoldReaperGuard<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

impl Drop for CheckpointGuard<'_> {
    fn drop(&mut self) {
        if let Some(controller) = self.controller {
            controller.finish();
        }
    }
}

impl<P, M, N, R> Agent<P, M, N, R>
where
    P: ModelProvider + 'static,
    M: MemoryEngine + 'static,
    N: NotesEngine + 'static,
    R: ToolRegistry + 'static,
{
    pub fn new(
        provider: Arc<P>,
        memory: Arc<M>,
        notes: Arc<N>,
        registry: Arc<R>,
        config: AgentConfig,
    ) -> Self {
        Self {
            provider,
            memory,
            notes,
            registry,
            config,
            // Fail closed: an agent that was never given an approver denies mutating calls rather
            // than running them ungated. The CLI injects the real one from `tools.approval`.
            approver: Arc::new(DenyAll),
            permissions: PermissionEngine::default(),
            approval: ApprovalSettings::default(),
            compaction: None,
            session: None,
            hooks: None,
            checkpoints: None,
            observer: None,
            reasoning_effort: None,
            steer_queue: Arc::new(Mutex::new(VecDeque::new())),
            interrupt: Arc::new(InterruptHandle::new()),
            saver: None,
            turns_completed: AtomicUsize::new(0),
            saver_fingerprint: Arc::new(Mutex::new(None)),
            auto_project_focus: Arc::new(Mutex::new(None)),
            resume_after_stop: Arc::new(AtomicBool::new(false)),
            post_reset_watch_pending: Arc::new(AtomicBool::new(false)),
            fold_in_flight: Arc::new(AtomicBool::new(false)),
            fold_disabled_this_turn: Arc::new(AtomicBool::new(false)),
            fold_failure_latch: Arc::new(Mutex::new(None)),
            completed_fold: Arc::new(Mutex::new(None)),
            todo_scope: None,
            persistent: None,
        }
    }

    /// Attach an independent memory saver (see [`crate::saver`]).
    ///
    /// With one attached, a session configured as `memory.mode: background` still writes memory
    /// through the same tools — just from a separate pass over the finished turn instead of from
    /// the turn's own tool calls.
    pub fn with_background_saver(mut self, saver: Arc<dyn BackgroundSaver>) -> Self {
        self.saver = Some(SaverHook::from_saver(saver));
        self
    }

    /// Replace (or clear) the memory saver at runtime.
    pub fn set_background_saver(&mut self, saver: Option<Arc<dyn BackgroundSaver>>) {
        if saver.is_some() {
            self.config.memory_mode = crate::config::MemoryMode::Background;
        } else {
            self.config.memory_mode = crate::config::MemoryMode::Session;
        }
        self.saver = saver.map(SaverHook::from_saver);
        // A new saver has not seen any of the transcript, so the next automatic pass must run.
        self.saver_fingerprint
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// Update the memory mode at runtime.
    pub fn set_memory_mode(&mut self, mode: crate::config::MemoryMode) {
        self.config.memory_mode = mode;
    }

    /// Update whether auto-compaction is enabled at runtime.
    pub fn set_auto_compact_enabled(&mut self, enabled: bool) {
        self.config.auto_compact_enabled = enabled;
    }

    /// Update the auto-compaction token threshold at runtime.
    pub fn set_auto_compact_threshold(&mut self, threshold: usize) {
        self.config.auto_compact_threshold = threshold;
    }

    /// Update the percentage of transcript to compact at runtime.
    pub fn set_auto_compact_percent(&mut self, percent: usize) {
        self.config.auto_compact_percent = Some(percent.clamp(
            crate::config::AUTO_COMPACT_MIN_PERCENT,
            crate::config::AUTO_COMPACT_MAX_PERCENT,
        ));
    }

    /// Current auto-compaction settings (enabled, threshold, percent).
    pub fn auto_compact_settings(&self) -> (bool, usize, usize) {
        (
            self.config.auto_compact_enabled,
            self.config.auto_compact_threshold,
            self.config
                .auto_compact_percent
                .unwrap_or(crate::config::AUTO_COMPACT_DEFAULT_PERCENT),
        )
    }

    /// The largest transcript the fold may wait for: the configured bar, tightened to
    /// [`FOLD_CONTEXT_FRACTION_NUMERATOR`]/[`FOLD_CONTEXT_FRACTION_DENOMINATOR`] of the model's
    /// context window when the host reported one.
    ///
    /// A configured bar can be above the window — one live config asks for 300k on a model with a
    /// 256k window — and a fold that waits for a request the model cannot accept is not a bound.
    fn bounded_threshold(&self, configured: usize) -> usize {
        fold_threshold(configured, self.config.context_window)
    }

    /// Which threshold and kept-tail the fold uses this turn.
    ///
    /// Auto-compact is not a second mechanism, only a lower bar: with it on, the fold fires at the
    /// *smaller* of the two thresholds, so switching it on can fold earlier than the default but
    /// can never let a conversation grow past what the harness already allowed.
    ///
    /// OpenCode's agent routes (`opencode` native, `opencode-cli`) are excluded from automatic
    /// folding altogether: OpenCode owns that session's context, so a Luna fold behind it would
    /// rewrite a transcript the route is not replaying. The bar is unreachable and there is no
    /// urgent ceiling, which disables every automatic path (turn-start, mid-turn, preflight and
    /// end-of-turn all read this policy). An explicit `/compact` never reads this policy — see
    /// [`Self::explicit_fold_policy`] — so it still runs when the user asks for it by hand.
    pub(super) fn fold_policy(&self) -> FoldPolicy {
        if is_opencode_agent_route_id(self.provider.provider_id()) {
            return FoldPolicy {
                threshold: usize::MAX,
                ceiling: None,
                target: FoldTarget::Turns(self.config.keep_recent_turns),
            };
        }
        if self.config.auto_compact_enabled {
            let target = match self.config.auto_compact_percent {
                Some(pct) => FoldTarget::Percent(pct),
                None => FoldTarget::Turns(self.config.auto_compact_turns),
            };
            FoldPolicy {
                threshold: self.bounded_threshold(
                    self.config
                        .auto_compact_threshold
                        .min(self.config.compact_at_tokens),
                ),
                ceiling: urgent_fold_threshold(self.config.context_window),
                target,
            }
        } else {
            FoldPolicy {
                threshold: self.bounded_threshold(self.config.compact_at_tokens),
                ceiling: urgent_fold_threshold(self.config.context_window),
                target: FoldTarget::Turns(self.config.keep_recent_turns),
            }
        }
    }

    /// The policy a fold the user asked for by hand runs under: the threshold is irrelevant
    /// (`force` skips the check), and the target keeps enough recent context so the resulting
    /// request (system prompt + summary checkpoint + kept tail) lands right around
    /// [`EXPLICIT_COMPACT_TARGET_TOKENS`] (30k tokens).
    pub(super) fn explicit_fold_policy(&self, system_tokens: usize) -> FoldPolicy {
        let keep_budget = EXPLICIT_COMPACT_TARGET_TOKENS
            .saturating_sub(system_tokens)
            .saturating_sub(EXPLICIT_COMPACT_SUMMARY_OVERHEAD_TOKENS)
            .max(1_000);
        FoldPolicy {
            threshold: self.bounded_threshold(self.config.compact_at_tokens),
            ceiling: urgent_fold_threshold(self.config.context_window),
            target: FoldTarget::Tokens(keep_budget),
        }
    }

    /// The attached saver, if any (used by the CLI to report the mode).
    pub fn background_saver(&self) -> Option<&SaverHook> {
        self.saver.as_ref()
    }

    /// Queue guidance to steer the active turn mid-run without cancelling or restarting.
    pub fn steer(&self, text: &str) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.steer_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(trimmed.to_string());
        true
    }

    /// Obtain a clone of the steering queue handle for mid-run submission without locking the outer Agent.
    pub fn steer_handle(&self) -> Arc<Mutex<VecDeque<String>>> {
        self.steer_queue.clone()
    }

    /// Replace the steering queue (used by delegated-child control planes that need to
    /// inject guidance into a child agent from outside its spawn task).
    pub fn set_steer_queue(&mut self, queue: Arc<Mutex<VecDeque<String>>>) {
        self.steer_queue = queue;
    }

    /// Replace the soft-interrupt handle (see [`Self::set_steer_queue`]).
    pub fn set_interrupt_handle(&mut self, handle: Arc<InterruptHandle>) {
        self.interrupt = handle;
    }

    /// The soft-interrupt handle: a message handed to it stops the model call in flight and
    /// continues the same turn, keeping whatever the model had already produced.
    pub fn interrupt_handle(&self) -> Arc<InterruptHandle> {
        self.interrupt.clone()
    }

    /// Arm the legacy host respawn (see the `resume_after_stop` field).
    /// Unused by the free-route path since the in-loop resend; retained for
    /// API compatibility with any host still consuming the flag.
    pub fn request_resume_after_stop(&self) {
        self.resume_after_stop
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Consume the resume-after-stop request (one-shot).
    pub fn take_resume_after_stop(&self) -> bool {
        self.resume_after_stop
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Arm the post-reset response watchdog for this agent's next send.
    pub fn arm_post_reset_watch(&self) {
        self.post_reset_watch_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Clear the post-reset response watchdog (real output arrived or user interrupted).
    pub fn clear_post_reset_watch(&self) {
        self.post_reset_watch_pending
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the post-reset response watchdog is currently armed for this agent.
    pub fn is_post_reset_watch_armed(&self) -> bool {
        self.post_reset_watch_pending
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Update the active model provider dynamically during a session.
    pub fn set_provider(&mut self, provider: Arc<P>) {
        self.provider = provider;
    }

    /// Update the reasoning effort setting dynamically during a session.
    pub fn set_reasoning_effort(&mut self, effort: Option<ReasoningEffort>) {
        self.reasoning_effort = effort;
    }

    /// Set or clear the runtime-only orchestrator prompt block for this session (the planner
    /// phase). Setting it clears any plain executor-phase block: the two prompts are
    /// mutually exclusive, so a phase switch can never leave the stale one in place.
    pub fn set_orchestrator_prompt(&mut self, prompt: Option<String>) {
        self.config.orchestrator_prompt = prompt;
        self.config.orchestrator_plain_prompt = None;
    }

    /// Set the runtime-only block appended to the ordinary system prompt for the executor
    /// phase, clearing the planner-phase orchestrator prompt. The executor model keeps the
    /// plain coding prompt and learns only the hand-back instruction in this block — nothing
    /// about being an executor.
    pub fn set_orchestrator_plain_prompt(&mut self, prompt: Option<String>) {
        self.config.orchestrator_plain_prompt = prompt;
        self.config.orchestrator_prompt = None;
    }

    /// Tell the system prompt that this session is rendered by the full-screen TUI.
    ///
    /// Only the TUI sets this: the inline CLI, piped runs and headless execs have no rich renderer,
    /// so they must not be invited to emit tables or ANSI color.
    pub fn set_tui_output(&mut self, enabled: bool) {
        self.config.tui_output = enabled;
    }

    /// Set whether voice mode is active.
    ///
    /// When true, the system prompt instructs the agent to produce a conversational,
    /// voice-compatible summary suitable for spoken text-to-speech output.
    pub fn set_voice_mode(&mut self, enabled: bool) {
        self.config.voice_mode = enabled;
    }

    /// Whether voice mode is currently active on this agent.
    pub fn voice_mode(&self) -> bool {
        self.config.voice_mode
    }

    /// Update the context window bound when the model changes mid-session.
    ///
    /// The fold threshold is clamped to this, so a switch from a 1M-token model to a 256k one must
    /// carry the new number with it; otherwise the next turn folds against the old model's room.
    pub fn set_context_window(&mut self, context_window: Option<usize>) {
        self.config.context_window = context_window;
    }

    /// Current reasoning effort setting.
    pub fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.reasoning_effort
    }

    /// Attach an event observer for live thinking and tool-call rendering.
    pub fn with_observer(mut self, observer: Arc<dyn Fn(AgentEvent) + Send + Sync>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// Replace the observer after construction (the headless command picks its renderer once it
    /// knows whether it is writing JSON or plain text).
    pub fn set_observer(&mut self, observer: AgentObserver) {
        self.observer = Some(observer);
    }

    /// Who answers the approval prompt, and the gate's timeout / override list.
    pub fn with_approval(
        mut self,
        approver: Arc<dyn Approver>,
        approval: ApprovalSettings,
    ) -> Self {
        self.approver = approver;
        self.approval = approval;
        self
    }

    /// Persist and replay through `binding`. Without it the agent runs a single stateless turn,
    /// which is the previous behaviour.
    pub fn with_session(mut self, binding: SessionBinding) -> Self {
        self.session = Some(binding);
        self
    }

    /// Rebind this agent to a new or different session.
    pub fn set_session(&mut self, binding: SessionBinding) {
        self.session = Some(binding);
    }

    /// Install the standing permission rules evaluated before the human gate.
    pub fn with_permissions(mut self, permissions: PermissionEngine) -> Self {
        self.permissions = permissions;
        self
    }

    /// Replace the rules at runtime (config reload, `/permissions`).
    pub fn set_permissions(&mut self, permissions: PermissionEngine) {
        self.permissions = permissions;
    }

    /// Serve the summarising call through a provider other than the session's.
    pub fn with_compaction(mut self, setup: CompactionSetup) -> Self {
        self.compaction = Some(setup);
        self
    }

    /// Set or update the compaction setup at runtime.
    pub fn set_compaction(&mut self, setup: Option<CompactionSetup>) {
        self.compaction = setup;
    }

    /// Attach lifecycle hooks (see [`crate::hooks`]). Without this the agent emits no events.
    pub fn with_hooks(mut self, hooks: Arc<HookRunner>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// Replace (or clear) the hook runner at runtime.
    pub fn set_hooks(&mut self, hooks: Option<Arc<HookRunner>>) {
        self.hooks = hooks;
    }

    /// Attach per-turn file checkpoints (see [`crate::checkpoint`]). The registry middleware that
    /// fills them is registered separately, because it has to run inside tool execution.
    pub fn with_checkpoints(mut self, controller: Arc<CheckpointController>) -> Self {
        self.checkpoints = Some(controller);
        self
    }

    /// Point the per-round todo injection at the same scope the `todo_list`
    /// tool was registered with. Hosts that register the tool but never call
    /// this keep the old behaviour (schema only, no injection).
    pub fn with_todo_scope(mut self, scope: crate::tools::TodoScope) -> Self {
        self.todo_scope = Some(scope);
        self
    }

    /// Arm (or clear) persistent Work mode for this agent's session.
    ///
    /// While armed, the turn loop injects the persistent instructions on
    /// every model call and refuses to end the turn on a plain answer while
    /// authorized work remains — the model waits with `sleep` and reports
    /// with `send_message` inside the same turn instead. Clearing
    /// (`None`) restores ordinary turn ending immediately.
    pub fn set_persistent(&mut self, controls: Option<crate::work::PersistentControls>) {
        self.persistent = controls;
    }

    /// Disarm an armed persistent run without clearing the controls: the
    /// in-flight turn ends on its next plain answer. Used by `/work off`
    /// while a persistent turn is running.
    pub fn disarm_persistent(&self) {
        if let Some(controls) = &self.persistent {
            controls.disarm();
        }
    }

    /// The unfinished-todo block to inject before the next model call, read
    /// live from the scope's file: `None` when no scope is wired, the tool is
    /// disabled for this session, or nothing is unfinished. A missing,
    /// unreadable or corrupt file reads as an empty list
    /// ([`crate::tools::read_snapshot`]) — injection must never fail a turn.
    pub(super) fn todo_block(&self) -> Option<String> {
        let scope = self.todo_scope.as_ref()?;
        if !self.config.tool_enabled("todo_list") {
            return None;
        }
        let snapshot = crate::tools::read_snapshot(&scope.path());
        crate::tools::unfinished_todo_block(&snapshot)
    }

    /// The checkpoint controller this agent writes into, if any (used by `/rewind`).
    pub fn checkpoints(&self) -> Option<Arc<CheckpointController>> {
        self.checkpoints.clone()
    }

    /// Set or update the workspace root for the agent and its checkpoint controller.
    pub fn set_workspace_root(&mut self, root: PathBuf) {
        if let Some(cp) = &self.checkpoints {
            cp.set_workspace(root.clone());
        }
        self.config.workspace_root = Some(root);
    }

    /// Enable or disable saved memory for this session.
    ///
    /// Disabling it also stops the background saver: a feature that is off must not keep writing
    /// records behind the turn.
    pub fn set_memory_enabled(&mut self, enabled: bool) {
        self.config.memory_enabled = enabled;
        if let Some(hook) = self.saver.as_ref() {
            hook.saver.set_memory_enabled(enabled);
        }
    }

    /// Set or clear the project scope filter for active memories.
    pub fn set_memory_project_filter(&mut self, filter: Option<String>) {
        self.config.memory_project_filter = filter
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    /// Set the maximum number of memory cards passed to the model per turn.
    /// Clamped to at least 1; the caller is responsible for the 1..=50 range.
    pub fn set_memory_cards_per_turn(&mut self, n: usize) {
        self.config.memory_cards_per_turn = n.max(1);
    }

    /// The current memory cards-per-turn cap.
    pub fn memory_cards_per_turn(&self) -> usize {
        self.config.memory_cards_per_turn
    }

    /// The current memory project filter, if any (manual pin takes priority over auto-focus).
    pub fn memory_project_filter(&self) -> Option<&str> {
        self.config.memory_project_filter.as_deref()
    }

    /// The automatically inferred sticky project focus, when no manual filter is pinned.
    pub fn auto_project_focus(&self) -> Option<String> {
        self.auto_project_focus
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Update the automatically inferred sticky project focus.
    pub(super) fn set_auto_project_focus(&self, project: Option<String>) {
        *self
            .auto_project_focus
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = project;
    }

    /// Access the underlying memory engine.
    pub fn memory_engine(&self) -> Arc<M> {
        self.memory.clone()
    }

    /// Enable or disable note tools and the note protocol for this session.
    ///
    /// In background mode the saver writes notes too, so the runtime gate is forwarded to it.
    pub fn set_notes_enabled(&mut self, enabled: bool) {
        self.config.notes_enabled = enabled;
        if let Some(hook) = self.saver.as_ref() {
            hook.saver.set_notes_enabled(enabled);
        }
    }

    /// Enable or disable skill tools and skill commands for this session.
    pub fn set_skills_enabled(&mut self, enabled: bool) {
        self.config.skills_enabled = enabled;
    }

    /// Set the list of pinned skill names.
    pub fn set_pinned_skills(&mut self, skills: Vec<String>) {
        self.config.pinned_skills = skills;
    }

    /// Set active user-defined priority instructions included in the system prompt.
    pub fn set_priority_instructions(&mut self, instructions: Vec<String>) {
        self.config.priority_instructions = instructions;
    }

    /// Set runtime resolved pinned skill instructions `[(name, instructions)]`.
    pub fn set_pinned_skill_instructions(&mut self, instructions: Vec<(String, String)>) {
        self.config.pinned_skill_instructions = instructions;
    }

    /// Read the list of pinned skill names.
    pub fn pinned_skills(&self) -> &[String] {
        &self.config.pinned_skills
    }

    /// Read runtime resolved pinned skill instructions.
    pub fn pinned_skill_instructions(&self) -> &[(String, String)] {
        &self.config.pinned_skill_instructions
    }

    /// Enable or disable MCP tools and the MCP prompt block for this session.
    pub fn set_mcp_enabled(&mut self, enabled: bool) {
        self.config.mcp_enabled = enabled;
    }

    /// Read-only access to current agent configuration.
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    pub fn memory(&self) -> &Arc<M> {
        &self.memory
    }

    pub fn notes(&self) -> &Arc<N> {
        &self.notes
    }

    pub fn registry(&self) -> &Arc<R> {
        &self.registry
    }

    pub fn provider(&self) -> &Arc<P> {
        &self.provider
    }

    pub fn compaction(&self) -> Option<&CompactionSetup> {
        self.compaction.as_ref()
    }

    /// Build a sibling [`Agent`] sharing this instance's shared runtime infrastructure (`memory`,
    /// `notes`, `registry`, `approver`, `permissions`, `approval`, `compaction`, `hooks`,
    /// `checkpoints`, `saver`) but bound to an independent session, provider, observer, steer
    /// queue, and interrupt handle.
    pub fn fork_for_session(
        &self,
        provider: Arc<P>,
        binding: SessionBinding,
        observer: AgentObserver,
        reasoning_effort: Option<ReasoningEffort>,
        context_window: Option<usize>,
    ) -> Self {
        let mut config = self.config.clone();
        config.context_window = context_window;
        Self {
            provider,
            memory: self.memory.clone(),
            notes: self.notes.clone(),
            registry: self.registry.clone(),
            config,
            approver: self.approver.clone(),
            permissions: self.permissions.clone(),
            approval: self.approval.clone(),
            compaction: self.compaction.clone(),
            session: Some(binding),
            hooks: self.hooks.clone(),
            checkpoints: self.checkpoints.clone(),
            observer: Some(observer),
            reasoning_effort,
            steer_queue: Arc::new(Mutex::new(VecDeque::new())),
            interrupt: Arc::new(InterruptHandle::new()),
            saver: self.saver.clone(),
            turns_completed: AtomicUsize::new(0),
            saver_fingerprint: Arc::new(Mutex::new(None)),
            auto_project_focus: Arc::new(Mutex::new(None)),
            resume_after_stop: Arc::new(AtomicBool::new(false)),
            post_reset_watch_pending: Arc::new(AtomicBool::new(false)),
            fold_in_flight: Arc::new(AtomicBool::new(false)),
            fold_disabled_this_turn: Arc::new(AtomicBool::new(false)),
            fold_failure_latch: Arc::new(Mutex::new(None)),
            completed_fold: Arc::new(Mutex::new(None)),
            todo_scope: self.todo_scope.clone(),
            persistent: self.persistent.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each toggle owns exactly its own tools; the mapping is what `/memory off` and friends
    /// rely on, so a new tool in one family must be added here rather than silently bypassing it.
    #[test]
    fn runtime_toggles_own_their_tools() {
        let mut config = AgentConfig::default();
        for name in [
            "save_memory",
            "update_memory",
            "forget_memory",
            "memory_search",
            "save_note",
            "update_note",
            "read_note",
            "search_notes",
            "list_notes",
            "delete_note",
            "skill_view",
            "skills_list",
            "mcp__server__tool",
            "read_file",
        ] {
            assert!(config.tool_enabled(name), "{name} starts enabled");
        }

        config.memory_enabled = false;
        assert!(!config.tool_enabled("save_memory"));
        assert!(!config.tool_enabled("update_memory"));
        assert!(!config.tool_enabled("forget_memory"));
        assert!(!config.tool_enabled("memory_search"));
        assert!(config.tool_enabled("save_note"));
        assert!(config.tool_enabled("read_file"));

        config.notes_enabled = false;
        assert!(!config.tool_enabled("save_note"));
        assert!(!config.tool_enabled("delete_note"));
        assert!(config.tool_enabled("skill_view"));

        config.skills_enabled = false;
        assert!(!config.tool_enabled("skill_view"));
        assert!(!config.tool_enabled("skills_list"));
        assert!(config.tool_enabled("mcp__server__tool"));

        config.mcp_enabled = false;
        assert!(!config.tool_enabled("mcp__server__tool"));
        assert!(config.tool_enabled("read_file"));
    }

    #[test]
    fn background_mode_disables_only_memory_and_note_write_tools() {
        let mut config = AgentConfig::default();
        config.memory_mode = crate::config::MemoryMode::Background;

        // Write tools are suppressed in background mode
        for write_tool in [
            "save_memory",
            "update_memory",
            "forget_memory",
            "save_note",
            "update_note",
            "delete_note",
        ] {
            assert!(
                !config.tool_enabled(write_tool),
                "{write_tool} should be hidden in background mode"
            );
        }

        // Read tools remain enabled while their parent feature is enabled
        for read_tool in ["memory_search", "read_note", "search_notes", "list_notes"] {
            assert!(
                config.tool_enabled(read_tool),
                "{read_tool} should stay enabled in background mode"
            );
        }

        config.memory_enabled = false;
        assert!(!config.tool_enabled("memory_search"));
        config.notes_enabled = false;
        assert!(!config.tool_enabled("read_note"));
    }

    /// A configured bar above the model window is clamped below it; a bar that already fits, or a
    /// host that does not know the window, is left exactly as configured.
    #[test]
    fn the_fold_bar_never_sits_above_the_model_window() {
        assert_eq!(fold_threshold(300_000, Some(256_000)), 179_200);
        // The 1M default bar folds a 1M-window (unknown) model at 70%, not at a
        // small guessed threshold — and a known 200k model at its own 70%.
        assert_eq!(fold_threshold(1_000_000, Some(1_000_000)), 700_000);
        assert_eq!(fold_threshold(1_000_000, Some(200_000)), 140_000);
        assert_eq!(AgentConfig::default().auto_compact_threshold, 1_000_000);
        assert_eq!(AgentConfig::default().compact_at_tokens, 1_000_000);
        assert_eq!(fold_threshold(150_000, Some(1_000_000)), 150_000);
        assert_eq!(fold_threshold(300_000, None), 300_000);
        assert_eq!(fold_threshold(300_000, Some(0)), 300_000);
    }

    /// The urgent bar sits above the ordinary one, so a crossing still has the background path to
    /// fall back on and only a near-window transcript forces the turn to wait.
    #[test]
    fn the_urgent_bar_leaves_room_for_the_reply() {
        assert_eq!(urgent_fold_threshold(Some(256_000)), Some(230_400));
        assert_eq!(urgent_fold_threshold(None), None);
        assert_eq!(urgent_fold_threshold(Some(0)), None);
        assert!(urgent_fold_threshold(Some(256_000)).unwrap() > 179_200);
    }

    /// Replay is bounded below the fold bar: the request is assembled from history at three fifths
    /// of the window, leaving the system prompt, the user line and the reply their own room.
    #[test]
    fn replay_stays_below_the_fold_bar() {
        let budget = replay_token_budget(Some(256_000)).unwrap();
        assert_eq!(budget, 153_600);
        assert!(budget < fold_threshold(300_000, Some(256_000)));
        assert_eq!(replay_token_budget(None), None);
        assert_eq!(replay_token_budget(Some(0)), None);
    }

    #[test]
    fn desktop_and_profile_tools_require_skills_enabled() {
        let mut config = AgentConfig::default();
        assert!(config.tool_enabled("desktop_click"));
        assert!(config.tool_enabled("profile_create"));
        assert_eq!(
            AgentConfig::required_skills_for_tool("desktop_click"),
            &["agent-desktop"]
        );
        assert_eq!(
            AgentConfig::required_skills_for_tool("profile_create"),
            &["profile", "automation"]
        );
        assert!(AgentConfig::required_skills_for_tool("read_file").is_empty());

        config.skills_enabled = false;
        assert!(!config.tool_enabled("desktop_click"));
        assert!(!config.tool_enabled("desktop_snapshot"));
        assert!(!config.tool_enabled("profile_create"));
        assert!(!config.tool_enabled("profile_list"));
        assert!(config.tool_enabled("read_file"));
    }
}
