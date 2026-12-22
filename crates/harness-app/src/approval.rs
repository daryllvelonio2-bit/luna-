//! UI-agnostic approval channel bridge and settings mapping.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot, Notify};

use harness_core::{
    approval_policy_of, outcome_of, AllowAll, ApprovalDecision, ApprovalLevel, ApprovalMode,
    ApprovalPolicyCell, ApprovalRequest, ApprovalSettings, ApprovalStats, Approver, Config,
    DenyAll, HarnessError, NonInteractive, SessionApprovalPolicy,
};

use crate::decider::AutoDecider;

/// Approver for interactive sessions (TUI or GUI): routes approval requests through a channel.
///
/// Two independent gates, in order:
/// 1. the *working-mode* gate — `plan_mode` is true exactly in
///    [`harness_core::WorkingMode::Plan`]; mutating calls never run there;
/// 2. the *approvals* gate — the session [`SessionApprovalPolicy`] against
///    `config_mode`. This gate knows nothing about working modes, and the
///    mode gate knows nothing about approvals.
pub struct ChannelApprover {
    request_tx: mpsc::UnboundedSender<(ApprovalRequest, oneshot::Sender<ApprovalDecision>)>,
    allow_all: Arc<AtomicBool>,
    plan_mode: Arc<AtomicBool>,
    policy: Option<ApprovalPolicyCell>,
    config_mode: ApprovalMode,
    stats: ApprovalStats,
    activity: Arc<Notify>,
    /// The `auto` decision model, when one is configured. `None` keeps the pre-decider
    /// behaviour: ordinary calls run, destructive calls prompt.
    decider: Option<Arc<AutoDecider>>,
    /// Shared decider cell: the runtime rebuilds the decider here when Settings changes the
    /// approval pair, so a live session picks it up without a reopen.
    decider_cell: Option<Arc<std::sync::Mutex<Option<Arc<AutoDecider>>>>>,
    /// Fired when the decider could not answer and the request falls back to the human, so the
    /// host can push a device/OS notification. Receives the fallback reason.
    fallback_notifier: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

impl ChannelApprover {
    pub fn new(
        request_tx: mpsc::UnboundedSender<(ApprovalRequest, oneshot::Sender<ApprovalDecision>)>,
        allow_all: Arc<AtomicBool>,
        plan_mode: Arc<AtomicBool>,
    ) -> Self {
        Self {
            request_tx,
            allow_all,
            plan_mode,
            policy: None,
            config_mode: ApprovalMode::Ask,
            stats: ApprovalStats::default(),
            activity: Arc::new(Notify::new()),
            decider: None,
            decider_cell: None,
            fallback_notifier: None,
        }
    }

    /// Resolve approvals against the config's `tools.approval` value.
    pub fn with_config_mode(mut self, config_mode: ApprovalMode) -> Self {
        self.config_mode = config_mode;
        self
    }

    /// Consult the shared session policy cell (mirrored into `allow_all`).
    pub fn with_policy(mut self, policy: ApprovalPolicyCell) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Share outcome counters with the session owner (the Work loop reads
    /// consecutive denials at turn end).
    pub fn with_stats(mut self, stats: ApprovalStats) -> Self {
        self.stats = stats;
        self
    }

    /// Wire the `auto` decision model: mutating calls are judged against the user's priority
    /// instructions before the level rules apply.
    pub fn with_decider(mut self, decider: Arc<AutoDecider>) -> Self {
        self.decider = Some(decider);
        self
    }

    /// Wire the shared decider cell (the runtime's rebuild target). The cell
    /// wins over `with_decider` whenever it holds a value.
    pub fn with_decider_cell(
        mut self,
        cell: Arc<std::sync::Mutex<Option<Arc<AutoDecider>>>>,
    ) -> Self {
        self.decider_cell = Some(cell);
        self
    }

    fn current_decider(&self) -> Option<Arc<AutoDecider>> {
        if let Some(cell) = &self.decider_cell {
            if let Some(d) = cell.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Some(d);
            }
        }
        self.decider.clone()
    }

    pub fn decider_handle(&self) -> Option<Arc<AutoDecider>> {
        self.current_decider()
    }

    /// Hook fired on every decider fallback (timeout/error/unconfigured), before the human
    /// prompt goes out — the host's cue to raise a device/OS notification.
    pub fn with_fallback_notifier(mut self, notifier: Arc<dyn Fn(String) + Send + Sync>) -> Self {
        self.fallback_notifier = Some(notifier);
        self
    }

    pub fn stats_handle(&self) -> ApprovalStats {
        self.stats.clone()
    }

    fn effective_policy(&self) -> SessionApprovalPolicy {
        match &self.policy {
            Some(cell) => approval_policy_of(cell),
            None => SessionApprovalPolicy::Inherited,
        }
    }

    /// The effective level: the session policy against config when a policy
    /// cell is wired, else the legacy allow-all bool (true = yolo).
    fn effective_level(&self, policy: SessionApprovalPolicy) -> ApprovalLevel {
        if self.policy.is_some() {
            return policy.effective_level(self.config_mode);
        }
        if self.allow_all.load(Ordering::SeqCst) {
            return ApprovalLevel::Yolo;
        }
        match self.config_mode {
            ApprovalMode::Allow => ApprovalLevel::Yolo,
            ApprovalMode::Deny => ApprovalLevel::Deny,
            ApprovalMode::Ask => ApprovalLevel::Ask,
        }
    }

    pub fn activity_handle(&self) -> Arc<Notify> {
        self.activity.clone()
    }
}

#[async_trait]
impl Approver for ChannelApprover {
    fn activity_notifier(&self) -> Option<Arc<Notify>> {
        Some(self.activity.clone())
    }

    async fn approve(&self, request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        // Working-mode gate (Plan): not an approval decision, not counted
        // in approval stats, and unaffected by /approvals on/off.
        if self.plan_mode.load(Ordering::SeqCst) {
            return Err(HarnessError::ApprovalRejected(
                "plan mode (WorkingMode::Plan) active: mutating tool calls are disabled \
                 (Shift+Tab or /plan switches the working mode; /approvals does not affect this)"
                    .to_string(),
            ));
        }
        // Approvals gate: session policy against config. A dropped channel
        // or a hard config deny fails closed.
        let policy = self.effective_policy();
        if policy.deny_all(self.config_mode) {
            self.stats.record(harness_core::ApprovalOutcome::Deny);
            return Ok(ApprovalDecision::Deny);
        }
        let level = self.effective_level(policy);
        // Yolo never asks — not the human, not the decider.
        if level == ApprovalLevel::Yolo {
            self.stats.record(harness_core::ApprovalOutcome::Run);
            return Ok(ApprovalDecision::Run);
        }
        // `auto` with a configured decider: every mutating call is judged against the user's
        // priority instructions first. Only an undecided call (timeout/error/gibberish) — or a
        // destructive call the decider approved, which still deserves human eyes — falls
        // through to the prompt below. Read-only calls never reach this approver.
        if level == ApprovalLevel::Auto {
            // Read-only inspection (`git branch`, `ls`) auto-runs: the decider
            // exists to judge mutations (builds, writes), and judging a read
            // against a builds instruction only produces nonsense denials.
            // Mutating and build calls still fall through to the decider.
            if harness_core::is_read_only_request(request) {
                self.stats.record(harness_core::ApprovalOutcome::Run);
                return Ok(ApprovalDecision::Run);
            }
            if let Some(decider) = self.current_decider() {
                match decider.decide(request).await {
                    Ok(decision) => {
                        self.stats.record(outcome_of(&decision));
                        if matches!(
                            decision,
                            ApprovalDecision::Deny | ApprovalDecision::DenyWithFeedback(_)
                        ) {
                            return Ok(decision);
                        }
                        if !harness_core::is_destructive_call(&request.tool, &request.arguments) {
                            return Ok(decision);
                        }
                        // Destructive but decider-approved: ask the human, unmarked — the
                        // decider said run, the human still gets the final word.
                        return self.ask_human(request, None).await;
                    }
                    Err(reason) => {
                        self.notify_fallback(&reason);
                        return self.ask_human(request, Some(reason)).await;
                    }
                }
            }
            // No decider wired (unconfigured): legacy behaviour — ordinary calls run,
            // destructive calls prompt.
            if level.decides_run(request) {
                self.stats.record(harness_core::ApprovalOutcome::Run);
                return Ok(ApprovalDecision::Run);
            }
        }
        self.ask_human(request, None).await
    }
}

impl ChannelApprover {
    fn notify_fallback(&self, reason: &str) {
        if let Some(notifier) = &self.fallback_notifier {
            notifier(reason.to_string());
        }
    }

    /// Send the request to the human over the channel, optionally tagged with why the decider
    /// gave up (`fallback_reason` rides along so popups and phone pushes can say so).
    async fn ask_human(
        &self,
        request: &ApprovalRequest,
        fallback_reason: Option<String>,
    ) -> Result<ApprovalDecision, HarnessError> {
        let mut request = request.clone();
        request.fallback_reason = fallback_reason;
        let (decision_tx, decision_rx) = oneshot::channel();
        if self.request_tx.send((request, decision_tx)).is_err() {
            self.stats.record(harness_core::ApprovalOutcome::Deny);
            return Ok(ApprovalDecision::Deny);
        }
        match decision_rx.await {
            Ok(decision) => {
                self.stats.record(outcome_of(&decision));
                Ok(decision)
            }
            Err(_) => {
                self.stats.record(harness_core::ApprovalOutcome::Deny);
                Ok(ApprovalDecision::Deny)
            }
        }
    }
}

pub fn build_headless_approver(config: &Config) -> Arc<dyn Approver> {
    match config.tools.approval {
        ApprovalMode::Allow => Arc::new(AllowAll),
        ApprovalMode::Deny => Arc::new(DenyAll),
        ApprovalMode::Ask => Arc::new(NonInteractive::new(
            "headless session: stdin is not a terminal (use --yes or tools.approval=allow to override)",
        )),
    }
}

pub fn approval_settings(config: &Config) -> ApprovalSettings {
    ApprovalSettings {
        timeout: Duration::from_secs(config.tools.approval_timeout_secs),
        mutating_overrides: config.tools.mutating_overrides.clone(),
        auto_decider_active: false,
    }
}

/// Gate knobs for a session whose approver carries an `auto` decider.
pub fn approval_settings_with_decider(config: &Config, decider_active: bool) -> ApprovalSettings {
    ApprovalSettings {
        timeout: Duration::from_secs(config.tools.approval_timeout_secs),
        mutating_overrides: config.tools.mutating_overrides.clone(),
        auto_decider_active: decider_active,
    }
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod tests;
