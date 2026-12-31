//! Modal, picker, and background-session state for the full-screen TUI.
//!
//! Split out of `state.rs` to keep it under the 2,000-line limit. Everything here is
//! re-exported from `super` (`state`), so downstream paths are unchanged.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use harness_core::{ApprovalDecision, ApprovalRequest, ReasoningEffort, SessionRecord};
use tokio::sync::oneshot;

use super::super::super::helpers::IdleMemoryPass;
use super::super::super::render::{TurnProcessItem, TurnRecord};
use super::super::super::ui::ChatUi;
use super::{
    AgentMode, InputAction, LiveThinkingView, ModelTarget, SelectAction, SettledTranscriptCache,
};
use crate::commands::clarify::{ClarifyRequest, ClarifyResponse};

/// A deferred interactive prompt (approval, clarify, or sudo) belonging to a session that is
/// either parked in the background or waiting behind another open modal.
pub enum PendingModal {
    Approval {
        request_id: String,
        req: ApprovalRequest,
        resp_tx: oneshot::Sender<ApprovalDecision>,
    },
    Clarify {
        request_id: String,
        req: ClarifyRequest,
        resp_tx: oneshot::Sender<ClarifyResponse>,
    },
    Sudo {
        request_id: String,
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

    pub fn request_id(&self) -> &str {
        match self {
            Self::Approval { request_id, .. }
            | Self::Clarify { request_id, .. }
            | Self::Sudo { request_id, .. } => request_id,
        }
    }

    pub fn into_active_modal(self) -> ActiveModal {
        match self {
            Self::Approval {
                request_id,
                req,
                resp_tx,
            } => ActiveModal::Approval {
                request_id,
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
            Self::Clarify {
                request_id,
                req,
                resp_tx,
            } => ActiveModal::Clarify {
                request_id,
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
            Self::Sudo {
                request_id,
                prompt,
                resp_tx,
            } => ActiveModal::Sudo {
                request_id,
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
    pub ui: Arc<ChatUi>,
    pub in_flight_tools: Arc<Mutex<Vec<TurnProcessItem>>>,
    pub compacting: Arc<AtomicBool>,
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub mode: AgentMode,
    pub approval_level: harness_core::ApprovalLevel,
    pub turns: Vec<TurnRecord>,
    pub turn_meta: Vec<TurnMeta>,
    pub settled_cache: SettledTranscriptCache,
    pub expanded_thinking: HashSet<(usize, usize)>,
    pub expanded_tools: HashSet<(usize, usize)>,
    pub expanded_turns: HashSet<usize>,
    pub collapsed_turns: HashSet<usize>,
    pub expanded_live_thinking: HashSet<usize>,
    pub expanded_live_tools: HashSet<usize>,
    pub live_thinking_view: LiveThinkingView,
    pub scroll_from_bottom: usize,
    pub scroll_anchor_top: Option<usize>,
    pub queue: VecDeque<String>,
    /// Slash commands deferred while this session's turn held the agent lock.
    /// Parked with the session: draining them after a switch would run one
    /// session's `/goal` (etc.) against another session (`deferred_commands`
    /// is global TuiState, so without this the queue leaks across switches).
    pub deferred_commands: VecDeque<String>,
    /// Held `auto`-gate prompt for this session (see `TuiState::decision_gate`).
    pub decision_gate: Option<crate::commands::chat::tui::state::DecisionGate>,
    /// Whether this parked session had a `luna web`-hosted turn in flight when
    /// parked. The queue must not drain locally while it is still running.
    pub remote_turn_active: bool,
    /// Off-loop settle replay in flight when parked. Carried with the slot
    /// so a settle that lands while parked still folds in on restore
    /// (including any relaunched-turn query stashed during the replay)
    /// instead of being overwritten by the cold-session snapshot.
    pub settle_replay: Option<crate::commands::chat::tui::state::SettleReplayPending>,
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
    /// Watchdog sweep state for the parked session (see `TuiState`).
    pub last_watchdog_sweep: Option<std::time::Instant>,
    pub watchdog_known_jobs: std::collections::HashSet<String>,
    pub watchdog_known_subs: std::collections::HashSet<String>,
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

impl BackgroundSession {
    pub fn has_pending_popup(&self) -> bool {
        self.pending_modals.iter().any(|m| !m.is_closed())
    }

    /// Remove a queued prompt by daemon request id. Used when another client
    /// resolves it while this session is parked: dropping the sender wakes
    /// this TUI's resolver task as already-handled, without cancelling the
    /// daemon decision (the daemon already consumed it).
    pub fn remove_pending_by_request_id(&mut self, request_id: &str) -> bool {
        if let Some(pos) = self
            .pending_modals
            .iter()
            .position(|m| m.request_id() == request_id)
        {
            self.pending_modals.remove(pos);
            true
        } else {
            false
        }
    }
}

/// Per-turn metadata stored alongside `TurnRecord` for rendering OpenCode-style footers
/// (`Build · Model · 2.2s · 5.6 tok/s`).
///
/// `output_tokens` is the completion-token count the tok/s span reads; it
/// mirrors `stats.completion_tokens` when present. Kept as its own field
/// because replayed turns (no stats) still carry a footer from `mode`/
/// `model` alone, and older call sites construct `TurnMeta` without stats.
/// Invariant: `stats` is `Some` only on the turn that just settled live;
/// replayed/resumed turns keep `None` so the footer shows no fake zeros.
#[derive(Debug, Clone)]
pub struct TurnMeta {
    pub mode: String,
    pub model: String,
    pub output_tokens: Option<u32>,
    pub stats: Option<crate::commands::chat::render::TurnStats>,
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
    /// Startup-deferred session chrome: the stored session name and the
    /// session-pinned skills, read off-loop so neither sits between the
    /// terminal opening and its first frame.
    StartupChrome {
        session_name: String,
        session_pinned_skills: Vec<String>,
    },
}

/// A session switch currently loading in the background.
///
/// `started` drives the elapsed readout on the loading screen; `title` is
/// the target session's display name captured at click time (the picker is
/// already gone by the time the load finishes). Invariant: `Some` only
/// between the click that started the load and the loop applying (or
/// failing) the prepared session — it is in `main_activity`, so the
/// spinner ticks instead of freezing with the old frame.
#[derive(Debug, Clone)]
pub struct SessionSwitching {
    pub target_id: String,
    pub title: String,
    pub started: std::time::Instant,
}

/// What a background cold session load hands back to the event loop.
///
/// `Ok` carries everything the swap needs except loop-owned state
/// (parking the current session, bridge repointing happen on apply);
/// `Err` restores the picker / transient error instead of stranding the
/// user on the loading screen.
pub enum SessionLoad {
    Prepared {
        target_id: String,
        // Boxed: the record alone is ~400 bytes and clippy rightly refuses
        // a 408-byte enum for a once-per-switch channel message.
        record: Box<harness_core::SessionRecord>,
        target_provider: String,
        target_model: String,
        turns: Vec<crate::commands::chat::render::TurnRecord>,
        turn_meta: Vec<TurnMeta>,
        ctx_max: u32,
    },
    Failed {
        target_id: String,
        error: String,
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
        /// Dimmed hint shown only while the field is empty; it disappears on the first keystroke
        /// and is never pre-filled into the value.
        placeholder: Option<String>,
        secret: bool,
        action: InputAction,
    },
    TextModal {
        title: String,
        lines: Vec<String>,
        scroll: usize,
    },
    /// Bypass setup guide with a Done row: lines plus a single selectable action.
    /// `action` is the [`crate::commands::chat::tui::state::SelectAction`] run on
    /// Enter; Esc dismisses.
    GuideModal {
        title: String,
        lines: Vec<String>,
        action: SelectAction,
    },
    /// Detail lines plus Confirm/Cancel rows (selected 0=Confirm, 1=Cancel):
    /// Enter runs `action` with that choice; Esc dismisses with no action.
    ConfirmModal {
        title: String,
        lines: Vec<String>,
        action: SelectAction,
        selected: usize,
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
        request_id: String,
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
        request_id: String,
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
        request_id: String,
        prompt: String,
        resp_tx: oneshot::Sender<Option<String>>,
        input: String,
    },
    Help {
        scroll: usize,
    },
    /// The background-work drawer (Ctrl+B): a bottom strip with Subagents / Shell /
    /// Terminals tabs. `selected` indexes the *visible* (filtered) list of the active tab;
    /// `selected_sub`/`selected_job` remember each tab's cursor independently.
    SubagentsModal {
        items: Vec<SubagentUiEntry>,
        jobs: Vec<harness_core::tasks::JobSummary>,
        tab: DrawerTab,
        selected: usize,
        selected_sub: usize,
        selected_job: usize,
        active_only: bool,
    },
    SubagentInspector {
        items: Vec<SubagentUiEntry>,
        jobs: Vec<harness_core::tasks::JobSummary>,
        current_idx: usize,
        scroll: usize,
    },
    /// Full-screen live output of one background job (Shell/Terminals).
    JobInspector {
        job_id: String,
        lines: Vec<String>,
        command: String,
        status: String,
        elapsed_secs: u64,
        scroll: usize,
        follow: bool,
    },
    /// Full-screen team grid inside the main loop (cards + orchestrator
    /// input at bottom). Enter on a card switches to that member's normal
    /// session; typing + Enter sends to the orchestrator session.
    TeamGrid,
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
    /// Full-screen two-column Settings screen (replaces tab bar + conversation).
    Settings(crate::commands::chat::tui::settings_view::SettingsState),
}

/// Which tab of the background-work drawer is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawerTab {
    Subagents,
    Shell,
    Terminals,
}

impl DrawerTab {
    /// The next tab in the ←/→ cycle (wraps).
    pub fn next(self) -> Self {
        match self {
            DrawerTab::Subagents => DrawerTab::Shell,
            DrawerTab::Shell => DrawerTab::Terminals,
            DrawerTab::Terminals => DrawerTab::Subagents,
        }
    }

    /// The previous tab in the ←/→ cycle (wraps).
    pub fn prev(self) -> Self {
        match self {
            DrawerTab::Subagents => DrawerTab::Terminals,
            DrawerTab::Shell => DrawerTab::Subagents,
            DrawerTab::Terminals => DrawerTab::Shell,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubagentUiEntry {
    pub id: String,
    pub agent: String,
    pub title: String,
    pub status: String,
    pub activity: String,
    pub elapsed_secs: u64,
    pub model: String,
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
