//! state::session — Session slice: tabs, agent mode, input/select actions, model targets, decision gate.
//!
//! Moved verbatim from `state.rs`; re-exported by the `state` facade.

/// Agent execution mode toggled by `Shift+Tab` (shown in coral/accent on composer footer).
/// Which model slot a provider → model picker is choosing for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ModelTarget {
    /// The live session model (`/model`).
    #[default]
    Session,
    /// The persisted default model (`/default_model`). `global` is the scope the caller already
    /// supplied; `None` means ask with a follow-up picker.
    Default { global: Option<bool> },
    /// The unified background model (`/bg-model`) used for compaction, background memory/notes
    /// saver, and `/instructions` prompt refinement.
    BgModel { global: Option<bool> },
    /// The model used to answer questions or suggestions inside the approval popup.
    Approval,
    /// The model asked to describe an image when the session model rejects one.
    ImageFallback,
    /// Main model inside the `/orchestrator` editor.
    OrchestratorMain,
    /// Subagent entry inside the `/orchestrator` editor (`None` = append new, `Some(i)` = replace).
    OrchestratorSubagent(Option<usize>),
    /// `/subagent` fallback slot (`None` = append new, `Some(i)` = replace that slot).
    SubagentSlot(Option<usize>),
}

/// Async result returned by the approval-model assistant query for an open approval modal.
#[derive(Debug, Clone)]
pub struct ApprovalReply {
    pub call_id: String,
    pub result: Result<String, String>,
}

/// A choice a generic TUI select modal hands back to the action layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectAction {
    #[allow(dead_code)]
    SettingsMain,
    SettingsBlockLimit,
    SettingsTheme,
    SettingsThemeVariant,
    SettingsVoice,
    SettingsVoiceList,
    SettingsMemoryCards,
    DirScope {
        path: String,
    },
    ModelScope {
        target: ModelTarget,
        provider: String,
        model: String,
    },
    ConnectMenu,
    /// The `auto` setup gate popup: connect, pick the approval model, add an instruction, or
    /// cancel back to the composer.
    DecisionGate,
    ConnectAddProvider {
        ids: Vec<String>,
    },
    ConnectRemoveProvider {
        ids: Vec<String>,
    },
    ConnectRemoveCredential {
        provider: String,
        ids: Vec<String>,
    },
    ConnectPriorityProvider {
        ids: Vec<String>,
    },
    ConnectPriorityCredential {
        provider: String,
        ids: Vec<String>,
    },
    ConnectPriorityScope {
        provider: String,
        id: String,
        has_override: bool,
    },
    ConnectStrategyProvider {
        ids: Vec<String>,
    },
    ConnectStrategy {
        provider: String,
    },
    ConnectResetCooldowns {
        ids: Vec<String>,
    },
    ProfileDeleteConfirm {
        name: String,
    },
    SkillPinSelect {
        skills: Vec<String>,
    },
    SkillPinScope {
        skill: String,
    },
    ProfileCreateProviders {
        name: String,
        summary: String,
    },
    MemoryProject {
        projects: Vec<String>,
    },
    EditOrchestrator {
        names: Vec<String>,
    },
    UseOrchestrator {
        names: Vec<String>,
    },
    InstructionsList {
        ids: Vec<String>,
    },
    InstructionsAddMethod,
    InstructionItemMenu {
        id: String,
    },
    /// The `/subagent` list: choosing a slot opens its menu; the trailing rows add/clear.
    SubagentList,
    SubagentSlotMenu {
        index: usize,
    },
    SubagentMoveTarget {
        index: usize,
    },
    /// `/opencode-free-bypass` setup step 1: "Are you using mobile data?"
    /// (Yes → ADB device picker; No → data-required popup, abort).
    BypassUsesMobileData,
    /// Setup step 2: pick a connected device (serials in order; the trailing row is
    /// "type a different address…", which opens the manual input popup).
    BypassPickDevice {
        serials: Vec<String>,
    },
    /// Setup guide "Done": preceded by the USB-cable instructions; runs the
    /// USB→TCP/IP switch on the first connected device, then connect+verify.
    BypassGuideDone,
    /// Setup confirmation: shows the detected device's details; choice 0
    /// (Confirm) persists + connects + arms, anything else (Cancel) aborts
    /// without persisting or arming.
    BypassConfirmDevice {
        serial: String,
    },
    /// Quick menu opened by `/opencode-free-bypass` without re-running setup:
    /// toggle ON/OFF, set post-reset watch timeout, or re-run device setup.
    BypassMenu {
        armed: bool,
    },
    /// Timeout picker inside `/opencode-free-bypass` for `post_reset_timeout_secs`.
    BypassTimeoutPicker {
        options: Vec<u64>,
    },
    /// Right-click on a running tool call: ban its shell command pattern.
    BanToolCommand {
        command: String,
    },
    /// `/ban` list: selecting one removes that ban.
    BanListUnban {
        bans: Vec<String>,
    },
    /// Right-click on a held mid-turn message (or the queued hint row): the
    /// popup offers Interrupt / Edit. `HeldKey` names which message it acts
    /// on, so the choice still lands on the same message after other rows move.
    HeldMessageMenu {
        key: HeldMessageKey,
    },
    /// Edit tapped while the composer already holds a draft: replace the
    /// draft with the held text, or cancel and keep the draft.
    HeldMessageEditConfirm {
        key: HeldMessageKey,
    },
}

/// Which held message a right-click menu acts on.
///
/// Mid-turn messages sent while a tool runs live in two places: the local
/// turn's `InterruptHandle` pending queue (matched by exact text), and —
/// for the `st.queue` fallback (compaction, busy agent, remote-undelivered)
/// — by index into `st.queue`. Remote mid-turn messages were already sent
/// to the daemon as a redirect, so they carry no client-side copy and are
/// never offered here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeldMessageKey {
    /// Local turn: `env.in_flight_tools` holds a user-message card with this
    /// exact text and the held status; the owning pending entry is found by
    /// text in `InterruptHandle` (see `actions::queued`).
    LocalPending(String),
    /// Fallback queue: index into `TuiState::queue` at menu-open time, plus a
    /// text snapshot so resolution survives shifts while the menu is open.
    Queued { index: usize, text: String },
}

/// Text a generic TUI input modal hands back to the action layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputAction {
    DirPath {
        /// `Some(true)` persists globally, `Some(false)` is session-only, and `None`
        /// asks for the scope in a follow-up picker.
        scope: Option<bool>,
    },
    ApiKeyLabel {
        provider: String,
    },
    ApiKeySecret {
        provider: String,
        label: String,
    },
    CustomProviderName,
    CustomProviderEndpoint {
        provider: String,
    },
    CustomProviderApiKey {
        provider: String,
        endpoint: String,
    },
    CreateOrchestrator,
    AutoCompactThreshold,
    AutoCompactPercent {
        threshold: usize,
    },
    ProfileCreateName,
    ProfileCreateSummary {
        name: String,
    },
    MemoryCustomProject,
    VoiceCustomName,
    InstructionCreate,
    InstructionEdit {
        id: String,
    },
    InstructionAskBgModel,
    DrawerSendSubagent {
        id: String,
        mode: String,
    },
    DrawerSendJob {
        id: String,
    },
    /// `/opencode-free-bypass` setup step 2: the ADB-over-TCP address to connect.
    BypassAdbAddress,
}

/// The three working principles (loop behaviour only — approvals are a
/// separate axis, see `harness_core::SessionApprovalPolicy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentMode {
    #[default]
    Default,
    Work,
    Plan,
}

impl AgentMode {
    pub fn label(self) -> &'static str {
        match self {
            AgentMode::Default => "Default",
            AgentMode::Work => "Work",
            AgentMode::Plan => "Plan",
        }
    }

    /// Tab order: Default -> Work -> Plan -> Default.
    pub fn cycle(self) -> Self {
        match self {
            AgentMode::Default => AgentMode::Work,
            AgentMode::Work => AgentMode::Plan,
            AgentMode::Plan => AgentMode::Default,
        }
    }
}

impl From<harness_core::WorkingMode> for AgentMode {
    fn from(mode: harness_core::WorkingMode) -> Self {
        match mode {
            harness_core::WorkingMode::Default => AgentMode::Default,
            harness_core::WorkingMode::Work => AgentMode::Work,
            harness_core::WorkingMode::Plan => AgentMode::Plan,
        }
    }
}

impl From<AgentMode> for harness_core::WorkingMode {
    fn from(mode: AgentMode) -> Self {
        match mode {
            AgentMode::Default => harness_core::WorkingMode::Default,
            AgentMode::Work => harness_core::WorkingMode::Work,
            AgentMode::Plan => harness_core::WorkingMode::Plan,
        }
    }
}

/// One tab shown in the top session bar.
#[derive(Debug, Clone)]
pub struct SessionTab {
    pub id: String,
    pub title: String,
}

/// Hit-test region for mouse clicks in the top bar.
#[derive(Debug, Clone)]
pub enum TabHitTarget {
    OverflowButton,
    Session(String),
    NewSession,
}

#[derive(Debug, Clone)]
pub struct TabHitBox {
    pub x_start: u16,
    pub x_end: u16,
    pub target: TabHitTarget,
}

/// All UI & session loop state for the TUI.
/// A message parked by the `auto` setup gate, plus what is still missing before it can send.
#[derive(Debug, Clone, Default)]
pub struct DecisionGate {
    /// What the user submitted, restored verbatim on cancel.
    pub query: String,
    /// Attached images submitted with it.
    pub images: Vec<String>,
    /// No explicit decision model configured.
    pub needs_model: bool,
    /// No active priority instruction to enforce.
    pub needs_instructions: bool,
}
