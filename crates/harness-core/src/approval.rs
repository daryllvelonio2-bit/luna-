//! Human-in-the-loop approval for mutating tool calls.
//!
//! The gate is a [`Approver`] trait object injected into [`crate::Agent`]: the agent loop asks it
//! *before* a mutating tool runs and turns any answer other than [`ApprovalDecision::Run`] into a
//! normal `ToolResult::error(call_id, "approval denied…")`, so the model can react to a denial
//! instead of the harness aborting.
//!
//! Two knobs, deliberately orthogonal (see `docs/TRENDS_2026.md` §2.2): *this* module decides
//! **whether** a mutating call runs (`agent.require_hitl_for_mutation`, `tools.approval`); the
//! sandbox owned by the shell card decides **what a call can reach once it runs**. Neither
//! substitutes for the other — a one-keypress prompt is not a boundary, and a boundary is not a
//! human decision.
//!
//! Fail closed everywhere: an unreachable human ([`NonInteractive`]) is an error, a registry that
//! cannot report mutability is treated as mutating, and no answer inside the timeout is a denial.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::error::HarnessError;

/// Default for `tools.approval_timeout_secs`; the single source of truth for that key's default.
pub const DEFAULT_APPROVAL_TIMEOUT_SECS: u64 = 120;

/// What the human is shown, and what a hook or test approver gets to decide on.
///
/// `target` and `diff` come from [`crate::Tool::preview`] — never from the tool's argument blob, so
/// a tool decides what a human needs to see (a path, an exact command, a unified diff).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub tool: String,
    pub call_id: String,
    /// The path that will be written, or the exact command that will run.
    pub target: Option<String>,
    /// Unified diff for a patch-shaped call, rendered by [`unified_diff`].
    pub diff: Option<String>,
    /// The call's arguments, so an interactive approver can offer an edit. Never logged.
    pub arguments: serde_json::Value,
}

/// The human's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum ApprovalDecision {
    /// Run the call as the model asked.
    Run,
    /// Run it with replacement arguments (the "edit-and-run" answer).
    RunWithArguments(serde_json::Value),
    /// Do not run it.
    Deny,
    /// Do not run it, and pass the human's suggestion or feedback back to the agent so it can revise.
    DenyWithFeedback(String),
}

/// Decides whether a mutating call runs.
///
/// Returning `Err(HarnessError::ApprovalRejected(reason))` is the no-human-available answer and is
/// treated exactly like a denial, with `reason` carried into the tool result and the log.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError>;

    /// Optional activity signal used to reset the inactivity timeout while a human is typing a
    /// question or waiting on an approval-model reply. Default returns `None` (fixed deadline).
    fn activity_notifier(&self) -> Option<Arc<Notify>> {
        None
    }
}

/// Approves every mutating call: `tools.approval = allow`, or `--yes`.
pub struct AllowAll;

#[async_trait]
impl Approver for AllowAll {
    async fn approve(&self, _request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        Ok(ApprovalDecision::Run)
    }
}

/// Refuses every mutating call without asking: `tools.approval = deny`.
pub struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn approve(&self, _request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        Ok(ApprovalDecision::Deny)
    }
}

/// No interactive human is reachable (stdin is not a terminal, cron/background turn, hook not
/// installed). The fail-closed answer, and the producer of
/// [`HarnessError::ApprovalRejected`].
pub struct NonInteractive {
    reason: String,
}

impl NonInteractive {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[async_trait]
impl Approver for NonInteractive {
    async fn approve(&self, _request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        Err(HarnessError::ApprovalRejected(self.reason.clone()))
    }
}

/// A synchronous closure as an approver — tests, and embedders that already have a policy function.
/// A closure cannot await, which is the point: a decision that needs IO should be its own
/// [`Approver`] impl.
pub struct FnApprover<F>(pub F);

#[async_trait]
impl<F> Approver for FnApprover<F>
where
    F: Fn(&ApprovalRequest) -> ApprovalDecision + Send + Sync,
{
    async fn approve(&self, request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        Ok((self.0)(request))
    }
}

/// `tools.approval`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalMode {
    /// Ask the human for every mutating call (default).
    #[default]
    Ask,
    /// Run mutating calls without asking. Only defensible behind a real sandbox boundary.
    Allow,
    /// Never run a mutating call, and do not ask.
    Deny,
}

impl ApprovalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalMode::Ask => "ask",
            ApprovalMode::Allow => "allow",
            ApprovalMode::Deny => "deny",
        }
    }
}

/// Per-session approval policy: the `/approvals` axis.
///
/// This is deliberately separate from the working mode
/// ([`crate::work::WorkingMode`]). Approvals decide whether a mutating call
/// runs; the working mode decides what a session does after a turn. Toggling
/// approvals never changes the mode, and changing the mode never changes
/// approvals. A hard `tools.approval = deny` in config always wins over a
/// session "off" (see [`SessionApprovalPolicy::deny_all`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionApprovalPolicy {
    /// Follow `tools.approval` from config.
    #[default]
    Inherited,
    /// Ask the human for every mutating call, whatever config says short of deny.
    Ask,
    /// Run mutating calls without asking for this session (`/approvals off`).
    AllowAllSession,
    /// Refuse every mutating call for this session without asking.
    DenyAllSession,
}

impl SessionApprovalPolicy {
    /// Whether the gate is on at all (a human is asked / denials are possible).
    /// `Allow` in config, or an `AllowAllSession` override, turns it off.
    pub fn approvals_enabled(self, config: ApprovalMode) -> bool {
        match self {
            SessionApprovalPolicy::AllowAllSession => false,
            SessionApprovalPolicy::Ask | SessionApprovalPolicy::DenyAllSession => true,
            SessionApprovalPolicy::Inherited => config != ApprovalMode::Allow,
        }
    }

    /// Whether mutating calls run without asking.
    pub fn is_allow_all(self, config: ApprovalMode) -> bool {
        if config == ApprovalMode::Deny {
            return false;
        }
        match self {
            SessionApprovalPolicy::AllowAllSession => true,
            SessionApprovalPolicy::Ask | SessionApprovalPolicy::DenyAllSession => false,
            SessionApprovalPolicy::Inherited => config == ApprovalMode::Allow,
        }
    }

    /// Whether every mutating call is refused without asking. A hard
    /// `tools.approval = deny` cannot be overridden off by a session policy.
    pub fn deny_all(self, config: ApprovalMode) -> bool {
        if config == ApprovalMode::Deny {
            return true;
        }
        matches!(self, SessionApprovalPolicy::DenyAllSession)
    }

    /// The policy that turns approvals on (true) or off (false) for a session.
    pub fn from_enabled(enabled: bool) -> Self {
        if enabled {
            SessionApprovalPolicy::Ask
        } else {
            SessionApprovalPolicy::AllowAllSession
        }
    }

    /// Flip the effective on/off state against `config`.
    pub fn toggled(self, config: ApprovalMode) -> Self {
        Self::from_enabled(!self.approvals_enabled(config))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SessionApprovalPolicy::Inherited => "inherited",
            SessionApprovalPolicy::Ask => "ask",
            SessionApprovalPolicy::AllowAllSession => "allow_all_session",
            SessionApprovalPolicy::DenyAllSession => "deny_all_session",
        }
    }
}

/// Shared, lockable cell holding one session's approval policy.
pub type ApprovalPolicyCell = Arc<std::sync::Mutex<SessionApprovalPolicy>>;

pub fn new_approval_policy_cell(policy: SessionApprovalPolicy) -> ApprovalPolicyCell {
    Arc::new(std::sync::Mutex::new(policy))
}

pub fn approval_policy_of(cell: &ApprovalPolicyCell) -> SessionApprovalPolicy {
    *cell.lock().unwrap_or_else(|e| e.into_inner())
}

/// Set `/approvals` on/off in the cell and mirror it into the legacy
/// `allow_all_session` bool the existing approvers read. Returns the new
/// policy. A hard config deny keeps the gate effectively on regardless.
pub fn set_approvals_enabled(
    cell: &ApprovalPolicyCell,
    allow_all: &std::sync::atomic::AtomicBool,
    config: ApprovalMode,
    enabled: bool,
) -> SessionApprovalPolicy {
    let policy = SessionApprovalPolicy::from_enabled(enabled);
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = policy;
    allow_all.store(
        policy.is_allow_all(config),
        std::sync::atomic::Ordering::SeqCst,
    );
    policy
}

/// How one approval request resolved, for observers (the Work loop) that
/// react to outcomes without knowing approval internals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Run,
    Deny,
}

pub fn outcome_of(decision: &ApprovalDecision) -> ApprovalOutcome {
    match decision {
        ApprovalDecision::Run | ApprovalDecision::RunWithArguments(_) => ApprovalOutcome::Run,
        ApprovalDecision::Deny | ApprovalDecision::DenyWithFeedback(_) => ApprovalOutcome::Deny,
    }
}

/// Approval counters shared between an approver and its session owner.
/// The Work loop reads `consecutive_denials` at turn end to decide whether
/// to pause; approvers themselves stay mode-agnostic.
#[derive(Debug, Clone, Default)]
pub struct ApprovalStats {
    pub consecutive_denials: Arc<std::sync::atomic::AtomicUsize>,
    pub total_denials: Arc<std::sync::atomic::AtomicUsize>,
    pub total_runs: Arc<std::sync::atomic::AtomicUsize>,
}

impl ApprovalStats {
    pub fn record(&self, outcome: ApprovalOutcome) {
        use std::sync::atomic::Ordering::SeqCst;
        match outcome {
            ApprovalOutcome::Run => {
                self.consecutive_denials.store(0, SeqCst);
                self.total_runs.fetch_add(1, SeqCst);
            }
            ApprovalOutcome::Deny => {
                self.consecutive_denials.fetch_add(1, SeqCst);
                self.total_denials.fetch_add(1, SeqCst);
            }
        }
    }

    pub fn consecutive_denials(&self) -> usize {
        self.consecutive_denials
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The gate knobs the agent loop needs, resolved from `tools.approval_timeout_secs` and
/// `tools.mutating_overrides`.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalSettings {
    /// No answer within this window counts as a denial.
    pub timeout: Duration,
    /// Tool names the gate must treat as mutating even when the tool says otherwise.
    pub mutating_overrides: Vec<String>,
}

impl Default for ApprovalSettings {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS),
            mutating_overrides: Vec::new(),
        }
    }
}

/// What a tool contributes to the prompt before it runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolPreview {
    pub target: Option<String>,
    pub diff: Option<String>,
}

/// A unified diff of `old` → `new`, labelled with `path`, for a human to read before saying yes.
pub fn unified_diff(old: &str, new: &str, path: &str) -> String {
    use similar::TextDiff;

    TextDiff::from_lines(old, new)
        .unified_diff()
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_marks_the_changed_lines() {
        let diff = unified_diff("one\ntwo\n", "one\nthree\n", "notes.txt");

        assert!(diff.contains("--- a/notes.txt"), "{diff}");
        assert!(diff.contains("+++ b/notes.txt"), "{diff}");
        assert!(diff.contains("-two"), "{diff}");
        assert!(diff.contains("+three"), "{diff}");
        assert!(diff.contains(" one"), "{diff}");
    }

    #[test]
    fn unified_diff_of_identical_text_has_no_hunks() {
        let diff = unified_diff("same\n", "same\n", "notes.txt");

        assert!(!diff.contains("@@"), "{diff}");
    }

    #[test]
    fn approval_mode_parses_the_three_documented_values() {
        for (text, expected) in [
            ("ask", ApprovalMode::Ask),
            ("allow", ApprovalMode::Allow),
            ("deny", ApprovalMode::Deny),
        ] {
            let parsed: ApprovalMode = serde_yaml::from_str(text).unwrap();
            assert_eq!(parsed, expected);
        }
    }

    #[test]
    fn session_policy_matrix_against_config() {
        use SessionApprovalPolicy as P;
        // Inherited follows config.
        assert!(P::Inherited.approvals_enabled(ApprovalMode::Ask));
        assert!(!P::Inherited.approvals_enabled(ApprovalMode::Allow));
        assert!(P::Inherited.approvals_enabled(ApprovalMode::Deny));
        assert!(P::Inherited.is_allow_all(ApprovalMode::Allow));
        assert!(P::Inherited.deny_all(ApprovalMode::Deny));
        // Session off bypasses Ask but never a hard deny.
        assert!(!P::AllowAllSession.approvals_enabled(ApprovalMode::Ask));
        assert!(P::AllowAllSession.is_allow_all(ApprovalMode::Ask));
        assert!(P::AllowAllSession.deny_all(ApprovalMode::Deny));
        assert!(!P::AllowAllSession.is_allow_all(ApprovalMode::Deny));
        // Session on re-enables asking even over config allow.
        assert!(P::Ask.approvals_enabled(ApprovalMode::Allow));
        assert!(!P::Ask.is_allow_all(ApprovalMode::Allow));
        // Toggle flips the effective state.
        assert_eq!(P::Inherited.toggled(ApprovalMode::Ask), P::AllowAllSession);
        assert_eq!(P::AllowAllSession.toggled(ApprovalMode::Ask), P::Ask);
        assert_eq!(P::from_enabled(true), P::Ask);
        assert_eq!(P::from_enabled(false), P::AllowAllSession);
    }

    #[test]
    fn approval_stats_track_consecutive_denials() {
        let stats = ApprovalStats::default();
        stats.record(ApprovalOutcome::Deny);
        stats.record(ApprovalOutcome::Deny);
        assert_eq!(stats.consecutive_denials(), 2);
        stats.record(ApprovalOutcome::Run);
        assert_eq!(stats.consecutive_denials(), 0);
        assert_eq!(outcome_of(&ApprovalDecision::Deny), ApprovalOutcome::Deny);
        assert_eq!(
            outcome_of(&ApprovalDecision::RunWithArguments(serde_json::json!({}))),
            ApprovalOutcome::Run
        );
    }

    #[tokio::test]
    async fn non_interactive_approver_produces_approval_rejected() {
        let approver = NonInteractive::new("stdin is not a terminal");
        let error = approver
            .approve(&ApprovalRequest::default())
            .await
            .unwrap_err();

        assert!(
            matches!(error, HarnessError::ApprovalRejected(_)),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("stdin is not a terminal"),
            "{error}"
        );
    }
}
