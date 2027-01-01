//! State for the first-run onboarding that runs directly inside the TUI.
//!
//! The onboarding screens are full-screen and use TUI styling (not the legacy
//! CLI typewriter panels). The flow asks, in order: memory core, auto-compact,
//! messaging gateway, notes directory, web access (default: Agent Reach), and
//! finally optional GitHub sign-in.

use harness_core::config::SearchBackend;
use harness_core::MemoryMode;

/// The ordered onboarding steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    Memory,
    AutoCompact,
    Gateway,
    Notes,
    Web,
    GitHub,
}

impl OnboardingStep {
    /// Every step in the order they are shown.
    pub const ALL: [OnboardingStep; 6] = [
        OnboardingStep::Memory,
        OnboardingStep::AutoCompact,
        OnboardingStep::Gateway,
        OnboardingStep::Notes,
        OnboardingStep::Web,
        OnboardingStep::GitHub,
    ];

    /// Zero-based position in the flow.
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|step| *step == self).unwrap_or(0)
    }

    /// The next step, or `None` after the final step.
    pub fn next(self) -> Option<Self> {
        Self::ALL.get(self.index() + 1).copied()
    }

    /// The previous step, or `None` at the first step.
    pub fn prev(self) -> Option<Self> {
        if self.index() == 0 {
            None
        } else {
            Self::ALL.get(self.index() - 1).copied()
        }
    }

    /// Short step title shown in the card header.
    pub fn label(self) -> &'static str {
        match self {
            OnboardingStep::Memory => "Memory core",
            OnboardingStep::AutoCompact => "Auto-compact",
            OnboardingStep::Gateway => "Messaging gateway",
            OnboardingStep::Notes => "Notes directory",
            OnboardingStep::Web => "Web access",
            OnboardingStep::GitHub => "GitHub auth",
        }
    }

    /// One-line subtitle under the title.
    pub fn caption(self) -> &'static str {
        match self {
            OnboardingStep::Memory => "Who writes what I remember between sessions?",
            OnboardingStep::AutoCompact => {
                "Keep long conversations inside the model's context window automatically."
            }
            OnboardingStep::Gateway => {
                "Connect Luna to your chat platforms, or keep it terminal-only."
            }
            OnboardingStep::Notes => "Where should your markdown notes live on disk?",
            OnboardingStep::Web => "How should Luna search and read the web for you?",
            OnboardingStep::GitHub => {
                "Optional — sign in with GitHub for git push/pull, repositories, and PRs."
            }
        }
    }
}

/// In-progress selections and cursor state for the onboarding flow.
#[derive(Debug, Clone)]
pub struct OnboardingState {
    pub step: OnboardingStep,
    /// Highlighted row inside the current step.
    pub selected: usize,
    /// True while a text field is being edited.
    pub editing: bool,
    /// Buffer for the active text field edit.
    pub input: String,
    /// Validation / action error to show under the body.
    pub error: Option<String>,

    pub memory: MemoryMode,

    pub compact_enabled: bool,
    pub compact_threshold: usize,
    pub compact_percent: usize,
    pub compact_turns: usize,

    /// Index into the gateway platform table (`none`, `telegram`, `discord`, `whatsapp`).
    pub gateway_platform: usize,
    pub gateway_token: String,

    pub notes_dir: String,

    pub web_backend: SearchBackend,
    pub web_api_key_env: String,

    /// GitHub login name when signed in.
    pub github_login: Option<String>,
    /// False when the `gh` CLI is unavailable on this machine.
    pub github_gh_available: bool,
    /// True while `gh auth login --web` is waiting for browser approval.
    pub github_waiting: bool,
    pub github_code: Option<String>,
    pub github_url: Option<String>,
}
