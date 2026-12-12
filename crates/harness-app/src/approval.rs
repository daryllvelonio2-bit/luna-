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
        // Level decides without asking: yolo always, auto only for ordinary
        // calls. Ask (and auto+destructive) fall through to the prompt.
        if self.effective_level(policy).decides_run(request) {
            self.stats.record(harness_core::ApprovalOutcome::Run);
            return Ok(ApprovalDecision::Run);
        }
        let (decision_tx, decision_rx) = oneshot::channel();
        if self
            .request_tx
            .send((request.clone(), decision_tx))
            .is_err()
        {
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
    }
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod tests;
