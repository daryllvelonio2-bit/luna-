//! Modal, picker, and background-session state for the full-screen TUI.
//!
//! Split out of `state.rs` to keep it under the 2,000-line limit. Everything here is
//! re-exported from `super` (`state`), so downstream paths are unchanged.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use harness_core::{
    ApprovalDecision, ApprovalRequest, HarnessError, InterruptHandle, ReasoningEffort,
    SessionRecord, TurnOutcome,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::super::super::helpers::IdleMemoryPass;
use super::super::super::render::{TurnProcessItem, TurnRecord};
use super::super::super::turn::InterruptNotice;
use super::super::super::ui::ChatUi;
use super::super::super::ChatAgent;
use super::super::actions;
use super::{
    AgentMode, InputAction, LiveThinkingView, ModelTarget, SelectAction, SettledTranscriptCache,
};
use crate::commands::clarify::{ClarifyRequest, ClarifyResponse};

/// A deferred interactive prompt (approval, clarify, or sudo) belonging to a session that is
/// either parked in the background or waiting behind another open modal.
pub enum PendingModal {
    Approval {
        req: ApprovalRequest,
        resp_tx: oneshot::Sender<ApprovalDecision>,
    },
    Clarify {
        req: ClarifyRequest,
        resp_tx: oneshot::Sender<ClarifyResponse>,
    },
    Sudo {
        prompt: String,
        resp_tx: oneshot::Sender<Option<String>>,
    },
}

impl PendingModal {
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Approval { resp_tx, .. } => resp_tx.is_closed(),
            Self::Clarify { resp_tx, .. } => resp_tx.is_closed(),
            Self::Sudo { resp_tx, .. } => resp_tx.is_closed(),
        }
    }

    pub fn into_active_modal(self) -> ActiveModal {
        match self {
            Self::Approval { req, resp_tx } => ActiveModal::Approval {
                req,
                resp_tx,
                selected: 0,
                diff_scroll: 0,
                editing_input: false,
                input: String::new(),
                asking: false,
                reply: None,
                reply_scroll: 0,
                error: None,
            },
            Self::Clarify { req, resp_tx } => ActiveModal::Clarify {
                req,
                resp_tx,
                question_idx: 0,
                answers: Vec::new(),
                selected: 0,
                custom: String::new(),
                editing_custom: false,
                scroll: 0,
                follow_selection: true,
            },
            Self::Sudo { prompt, resp_tx } => ActiveModal::Sudo {
                prompt,
                resp_tx,
                input: String::new(),
            },
        }
    }
}

/// Parked state for a session that is not currently displayed (and may still be running a turn).
pub struct BackgroundSession {
    pub session_id: String,
    pub agent: Arc<tokio::sync::Mutex<ChatAgent>>,
    pub ui: Arc<ChatUi>,
    pub in_flight_tools: Arc<Mutex<Vec<TurnProcessItem>>>,
    pub interruptions: Arc<Mutex<Vec<InterruptNotice>>>,
    pub steer_handle: Arc<Mutex<VecDeque<String>>>,
    pub interrupt_handle: Arc<InterruptHandle>,
    pub compacting: Arc<AtomicBool>,
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub mode: AgentMode,
    pub turns: Vec<TurnRecord>,
    pub turn_meta: Vec<TurnMeta>,
    pub settled_cache: SettledTranscriptCache,
    pub system_notices: Vec<SystemNotice>,
    pub expanded_thinking: HashSet<(usize, usize)>,
    pub expanded_tools: HashSet<(usize, usize)>,
    pub expanded_turns: HashSet<usize>,
    pub collapsed_turns: HashSet<usize>,
    pub expanded_live_thinking: HashSet<usize>,
    pub expanded_live_tools: HashSet<usize>,
    pub live_thinking_view: LiveThinkingView,
    pub process_expanded: bool,
    pub scroll_from_bottom: usize,
    pub scroll_anchor_top: Option<usize>,
    pub queue: VecDeque<String>,
    pub current_cancel: CancellationToken,
    pub active_turn: Option<tokio::task::JoinHandle<Result<TurnOutcome, HarnessError>>>,
    /// Whether this parked session had a `luna web`-hosted turn in flight when
    /// parked. The queue must not drain locally while it is still running.
    pub remote_turn_active: bool,
    pub active_goal: Option<harness_core::GoalRunState>,
    /// Armed Work run for this parked session, if any.
    pub active_work: Option<harness_core::WorkRunState>,
    /// When a Sleeping Work run wakes once this session is reselected.
    pub work_wake_at: Option<std::time::Instant>,
    pub current_query: String,
    pub turn_start: std::time::Instant,
    pub idle_pass: IdleMemoryPass,
    pub pending_images: Arc<Mutex<Vec<String>>>,
    pub pending_job_turn: Option<(String, std::time::Instant)>,
    /// The delegate twin of `pending_job_turn` for a parked session.
    pub pending_delegate_turn: Option<(String, std::time::Instant)>,
    pub memory_project_filter: Option<String>,
    pub feature_toggles: (bool, bool, bool, bool),
    pub compacted_added: usize,
    pub compacted_deleted: usize,
    pub session_max_added: usize,
    pub session_max_deleted: usize,
    pub pending_modals: VecDeque<PendingModal>,
    pub has_unread_done: bool,
    pub active_orchestrator: Option<String>,
    /// Which orchestrator model holding this parked session, so a hand-off that lands while it
    /// is parked continues on the right model instead of being dropped.
    pub phase: crate::commands::chat::tui::actions::orchestrator::Phase,
    /// Hand-offs chained inside the parked session's current user turn (see `TuiState`).
    pub handoff_streak: u32,
    pub(crate) session_lock: Option<crate::commands::chat::tui::session_lock::TuiSessionLock>,
}

/// A transient notice in the TUI transcript (compaction reports, queue notices, goal updates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemNotice {
    pub text: String,
    pub created_at: std::time::Instant,
}

impl SystemNotice {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            created_at: std::time::Instant::now(),
        }
    }

    pub fn is_stale(&self, now: std::time::Instant, queue_empty: bool, turn_active: bool) -> bool {
        if actions::is_transient_queue_notice(&self.text) {
            queue_empty && !turn_active
        } else {
            now.duration_since(self.created_at).as_secs() >= 5
        }
    }
}

impl From<String> for SystemNotice {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for SystemNotice {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl std::ops::Deref for SystemNotice {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        &self.text
    }
}

impl BackgroundSession {
    pub fn has_pending_popup(&self) -> bool {
        self.pending_modals.iter().any(|m| !m.is_closed())
    }

    pub fn prune_stale_notices(&mut self) {
        let now = std::time::Instant::now();
        let queue_empty = self.queue.is_empty();
        let turn_active = self.active_turn.is_some();
        self.system_notices
            .retain(|n| !n.is_stale(now, queue_empty, turn_active));
        if self.system_notices.len() > 20 {
            let excess = self.system_notices.len() - 20;
            self.system_notices.drain(..excess);
        }
    }
}

/// Per-turn metadata stored alongside `TurnRecord` for rendering OpenCode-style footers
/// (`Build · Model · 2.2s · 5.6 tok/s`).
#[derive(Debug, Clone)]
pub struct TurnMeta {
    pub mode: String,
    pub model: String,
    pub output_tokens: Option<u32>,
}

/// Actions offered inside the `ctrl+p` Command Palette.
#[derive(Debug, Clone)]
pub struct PaletteItem {
    pub title: String,
    pub shortcut: String,
    pub category: String,
    pub action: PaletteAction,
}

#[derive(Debug, Clone)]
pub enum PaletteAction {
    NewSession,
    SwitchSession,
    SwitchModel,
    CycleAgentMode,
    SelectThinking,
    ToggleProcessDetails,
    ToggleTodoPanel,
    CompactContext,
    ShowDiff,
    ShowUsage,
    ShowBackgroundJobs,
    ShowHelp,
    SlashCommand(String),
    Quit,
}

/// Synthetic provider id used in `/model` when at least one orchestrator preset exists.
pub const ORCHESTRATORS_PROVIDER_ID: &str = "__orchestrators__";

/// In-progress orchestrator builder state preserved while jumping into Provider/Model pickers.
#[derive(Debug, Clone)]
pub struct OrchestratorDraftState {
    pub name: String,
    pub config: harness_core::OrchestratorConfig,
    pub selected: usize,
    pub return_to_list: bool,
}

/// How often each model has run, read from `usage.db`: the main model's own turns and the subagent
/// pool's child runs, keyed by lowercased provider and exact model.
///
/// Kept as a snapshot on the TUI state (the render loop cannot await a query) and refilled whenever
/// the preset editor is opened.
#[derive(Debug, Clone, Default)]
pub struct ModelRunCounts {
    pub chat: std::collections::HashMap<(String, String), u64>,
    pub delegate: std::collections::HashMap<(String, String), u64>,
}

impl ModelRunCounts {
    /// Turns this model answered itself, in every session.
    pub fn chat_turns(&self, provider: &str, model: &str) -> u64 {
        self.chat
            .get(&(provider.to_lowercase(), model.to_string()))
            .copied()
            .unwrap_or(0)
    }

    /// Child runs dispatched to this model.
    pub fn delegate_runs(&self, provider: &str, model: &str) -> u64 {
        self.delegate
            .get(&(provider.to_lowercase(), model.to_string()))
            .copied()
            .unwrap_or(0)
    }
}

/// Provider entry shown in the first step of `/models` / `/model`.
#[derive(Debug, Clone)]
pub struct ProviderPickerItem {
    pub id: String,
    pub display_name: String,
    pub tag: String,
    pub is_current: bool,
}

/// Data a picker modal asked for on a background task and is waiting to receive.
///
/// The modals open instantly with whatever is cached and the event loop fills them in when one of
/// these lands, so `/model` never stalls the loop on a credential file read or a `/models` HTTP
/// call.
#[derive(Debug, Clone)]
pub enum PickerLoad {
    Providers(Vec<ProviderPickerItem>),
    Models {
        provider: String,
        items: Vec<ModelPickerItem>,
    },
}

/// Model entry shown in the Model Picker modal.
#[derive(Debug, Clone)]
pub struct ModelPickerItem {
    pub provider: String,
    pub model: String,
    pub display_name: String,
    pub is_current: bool,
}

/// Number of choices in the approval popup; bounds `selected` for arrow-key wrapping.
pub(crate) const APPROVAL_CHOICE_COUNT: usize = 5;
/// `[q] Ask a question` — Enter runs the in-popup approval Q&A model.
pub(crate) const APPROVAL_ASK_INDEX: usize = 3;
/// `[s] Suggest an alternative` — Enter denies the call and feeds the suggestion back to the model.
pub(crate) const APPROVAL_SUGGEST_INDEX: usize = 4;

/// Which route the approval popup's text input serves. Derived from the selected choice index,
/// which survives `editing_input`, so the modal needs no extra field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalInputMode {
    Ask,
    Suggest,
}

impl ApprovalInputMode {
    pub(crate) fn from_selected(selected: usize) -> Self {
        if selected == APPROVAL_SUGGEST_INDEX {
            Self::Suggest
        } else {
            Self::Ask
        }
    }
}

/// Modal overlay currently owning keyboard input.
pub enum ActiveModal {
    None,
    CommandPalette {
        query: String,
        selected: usize,
    },
    SessionPicker {
        query: String,
        sessions: Vec<SessionRecord>,
        selected: usize,
    },
    ProviderPicker {
        target: ModelTarget,
        query: String,
        items: Vec<ProviderPickerItem>,
        selected: usize,
    },
    ModelPicker {
        target: ModelTarget,
        provider: String,
        provider_display: String,
        query: String,
        items: Vec<ModelPickerItem>,
        selected: usize,
    },
    SelectModal {
        title: String,
        items: Vec<String>,
        selected: usize,
        action: SelectAction,
    },
    InputModal {
        title: String,
        prompt: String,
        value: String,
        secret: bool,
        action: InputAction,
    },
    TextModal {
        title: String,
        lines: Vec<String>,
        scroll: usize,
    },
    ThinkingPicker {
        current: Option<ReasoningEffort>,
        selected: usize,
    },
    OrchestratorEditor {
        name: String,
        draft: harness_core::OrchestratorConfig,
        selected: usize,
        return_to_list: bool,
    },
    Approval {
        req: ApprovalRequest,
        resp_tx: oneshot::Sender<ApprovalDecision>,
        selected: usize,
        diff_scroll: usize,
        editing_input: bool,
        input: String,
        asking: bool,
        reply: Option<String>,
        reply_scroll: usize,
        error: Option<String>,
    },
    Clarify {
        req: ClarifyRequest,
        resp_tx: oneshot::Sender<ClarifyResponse>,
        question_idx: usize,
        answers: Vec<crate::commands::clarify::ClarifyAnswer>,
        selected: usize,
        custom: String,
        editing_custom: bool,
        scroll: usize,
        follow_selection: bool,
    },
    Sudo {
        prompt: String,
        resp_tx: oneshot::Sender<Option<String>>,
        input: String,
    },
    Help {
        scroll: usize,
    },
    SubagentsModal {
        items: Vec<SubagentUiEntry>,
        selected: usize,
        active_only: bool,
    },
    SubagentInspector {
        items: Vec<SubagentUiEntry>,
        current_idx: usize,
        scroll: usize,
    },
    /// The `/mcp` popup: one row per configured server, space cycles its enablement.
    McpList {
        entries: Vec<McpListEntry>,
        selected: usize,
    },
    /// The `/skills` popup: one row per installed skill, space cycles its pinning.
    SkillsList {
        entries: Vec<SkillListEntry>,
        selected: usize,
    },
    /// The launch-time "update available" popup. `expanded` reveals the release
    /// notes; `selected` is 0 = Update now, 1 = Update later.
    UpdateAvailable {
        status: crate::commands::update::UpdateStatus,
        expanded: bool,
        selected: usize,
        scroll: usize,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubagentUiEntry {
    pub id: String,
    pub agent: String,
    pub title: String,
    pub status: String,
    pub activity: String,
    pub elapsed_secs: u64,
    pub turns: Vec<TurnRecord>,
    pub log_tail: Vec<String>,
}

/// One MCP server as the `/mcp` list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct McpListEntry {
    pub name: String,
    /// The config default (`mcp.servers[].enabled`).
    pub global: bool,
    /// Turned on for this session only.
    pub session: bool,
}

impl McpListEntry {
    /// The label shown after the name, exactly as the three states read.
    pub fn status_label(&self) -> &'static str {
        if self.session {
            "enabled for this session"
        } else if self.global {
            "enabled globally"
        } else {
            "disabled"
        }
    }

    /// Space cycles disabled -> session -> global -> disabled, so one key reaches every state.
    pub fn cycle(&mut self) {
        if self.session {
            self.session = false;
            self.global = true;
        } else if self.global {
            self.global = false;
        } else {
            self.session = true;
        }
    }
}

/// One installed skill in the `/skills` popup. A skill is either pinned globally (config), pinned
/// for this session (store), or not pinned — the same three states, reached the same way.
#[derive(Clone, Debug, PartialEq)]
pub struct SkillListEntry {
    pub name: String,
    pub global: bool,
    pub session: bool,
}

impl SkillListEntry {
    pub fn status_label(&self) -> &'static str {
        if self.session {
            "pinned for this session"
        } else if self.global {
            "pinned globally"
        } else {
            "not pinned"
        }
    }

    /// Space cycles not pinned -> session -> global -> not pinned.
    pub fn cycle(&mut self) {
        if self.session {
            self.session = false;
            self.global = true;
        } else if self.global {
            self.global = false;
        } else {
            self.session = true;
        }
    }
}
