//! The terminal side of the approval gate: the prompt a human answers, and the approver the CLI
//! injects into `Agent` from `tools.approval`.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use colored::Colorize;
use tokio::sync::{mpsc, oneshot, Notify};

use harness_app::decider::AutoDecider;
use harness_core::{
    AllowAll, ApprovalDecision, ApprovalLevel, ApprovalMode, ApprovalRequest, ApprovalSettings,
    Approver, Config, DenyAll, HarnessError, NonInteractive,
};

/// The three answers the approval popup offers, in focus order.
pub const APPROVAL_ACTIONS: [&str; 3] = [
    "[y] Approve once",
    "[a] Approve all for this session",
    "[n] Deny execution",
];

/// What the interactive approval prompt resolved to, before it maps onto [`ApprovalDecision`].
pub enum ApprovalChoice {
    Once,
    AllSession,
    Deny,
}

/// Renders the approval popup: a rounded box that names the tool, shows the exact command or
/// path in an inset panel, and lists the three actions with the focused one marked.
pub fn render_approval_box(
    request: &ApprovalRequest,
    selected: usize, // index into APPROVAL_ACTIONS
    width: usize,
) -> String {
    let total = width.clamp(32, 76);
    let visible_len = |s: &str| dialoguer::console::strip_ansi_codes(s).chars().count();
    let cut = |s: &str, room: usize| -> String {
        if visible_len(s) > room {
            format!(
                "{}…",
                dialoguer::console::strip_ansi_codes(s)
                    .chars()
                    .take(room.saturating_sub(1))
                    .collect::<String>()
            )
        } else {
            s.to_string()
        }
    };

    let row = |content: &str| -> String {
        let max_content = total.saturating_sub(4);
        let vlen = visible_len(content);
        if vlen > max_content {
            let truncated = cut(content, max_content);
            let pad = max_content.saturating_sub(visible_len(&truncated));
            format!("│ {}{} │", truncated, " ".repeat(pad))
        } else {
            let pad = max_content - vlen;
            format!("│ {}{} │", content, " ".repeat(pad))
        }
    };
    let blank = row("");

    let inner_row = |payload: &str| -> String {
        let max_inner = total.saturating_sub(10);
        let truncated = cut(payload, max_inner);
        let pad = max_inner.saturating_sub(visible_len(&truncated));
        row(&format!(" │ {}{} │ ", truncated, " ".repeat(pad)))
    };
    let inner_top = |label: &str| -> String {
        let dashes = total.saturating_sub(label.len() + 11);
        row(&format!(" ┌─ {} {}┐ ", label.cyan(), "─".repeat(dashes)))
    };
    let inner_bottom =
        || -> String { row(&format!(" └{}┘ ", "─".repeat(total.saturating_sub(8)))) };

    let mut lines = Vec::new();
    let title = if total >= 44 {
        "Tool Execution Approval"
    } else if total >= 34 {
        "Approval Required"
    } else {
        "Approval"
    };
    let dashes = total.saturating_sub(title.len() + 5);
    lines.push(format!("╭─ {} {}╮", title.bold(), "─".repeat(dashes)));

    lines.push(blank.clone());
    let tool_msg = if total >= 50 {
        format!(" The agent requested access to: {}", request.tool.bold())
    } else {
        format!(" Tool: {}", request.tool.bold())
    };
    lines.push(row(&tool_msg));
    lines.push(blank.clone());

    if let Some(diff) = &request.diff {
        lines.push(inner_top("Diff"));
        let diff_lines: Vec<&str> = diff.lines().collect();
        let max_diff = 8.min(diff_lines.len());
        for dl in &diff_lines[..max_diff] {
            let truncated = cut(dl, total.saturating_sub(12));
            let colored = if dl.starts_with('+') {
                truncated.green().to_string()
            } else if dl.starts_with('-') {
                truncated.red().to_string()
            } else if dl.starts_with('@') {
                truncated.cyan().to_string()
            } else {
                truncated.dimmed().to_string()
            };
            lines.push(inner_row(&format!("  {}", colored)));
        }
        if diff_lines.len() > max_diff {
            lines.push(inner_row(&format!(
                "  {} (+{} more)",
                "…".dimmed(),
                diff_lines.len() - max_diff
            )));
        }
        lines.push(inner_bottom());
    } else if let Some(target) = &request.target {
        let label = match request.tool.as_str() {
            "terminal" | "shell" | "bash" => "Command",
            "write_file" | "patch" => "File",
            "save_note" | "update_note" | "delete_note" => "Note",
            _ => "Target",
        };
        lines.push(inner_top(label));
        let is_command = matches!(request.tool.as_str(), "terminal" | "shell" | "bash");
        let room = total.saturating_sub(14); // interior minus indent and "$ "
        let plain = cut(target, room);
        let payload = if is_command {
            format!("{} {}", "$".cyan().bold(), plain.bold())
        } else {
            plain.cyan().to_string()
        };
        lines.push(inner_row(&payload));
        lines.push(inner_bottom());
    }

    lines.push(blank.clone());
    lines.push(row(" Action"));
    let actions = if total >= 44 {
        APPROVAL_ACTIONS
    } else {
        [
            "[y] Approve once",
            "[a] Approve all (session)",
            "[n] Deny execution",
        ]
    };
    for (idx, action) in actions.iter().enumerate() {
        if idx == selected {
            lines.push(row(&format!(" {} {}", "❯".cyan().bold(), action.bold())));
        } else {
            lines.push(row(&format!(" {} {}", " ", action.dimmed())));
        }
    }
    lines.push(blank.clone());
    let hint = if total >= 54 {
        "Navigate with ↑/↓ • Press Enter or key to confirm"
    } else {
        "↑/↓ • Enter or y/a/n to confirm"
    };
    lines.push(row(&format!(" {}", hint.dimmed())));
    lines.push(format!("╰{}╯", "─".repeat(total.saturating_sub(2))));

    // The box's height is a property of the text (`lines().count()`), so nothing that draws it has
    // to be handed it separately.
    lines.join("\n") + "\n"
}

/// Approver for interactive Chat mode: routes approval requests through a channel to the UI loop.
///
/// Two independent gates, in order: the working-mode gate (`plan_mode` is
/// true exactly in `WorkingMode::Plan` — mutating calls never run there,
/// whatever `/approvals` says), then the approvals gate (session policy
/// against config). Neither gate reads the other's state.
pub struct ChatApprover {
    request_tx: mpsc::UnboundedSender<(
        Option<String>,
        ApprovalRequest,
        oneshot::Sender<ApprovalDecision>,
    )>,
    allow_all: Arc<AtomicBool>,
    plan_mode: Arc<AtomicBool>,
    policy: Option<harness_core::ApprovalPolicyCell>,
    config_mode: ApprovalMode,
    stats: harness_core::ApprovalStats,
    activity: Arc<Notify>,
    /// The `auto` decision model, when one is configured. Set only via the shared *cell* below
    /// so a mid-session pick takes effect; the plain field stays for direct construction.
    decider: Option<Arc<AutoDecider>>,
    /// Shared decider cell: the runtime rebuilds the decider here when Settings changes the
    /// approval pair, so a live session picks it up without a reopen.
    decider_cell: Option<Arc<std::sync::Mutex<Option<Arc<AutoDecider>>>>>,
    /// Fired when the decider could not answer and the request falls back to the human, so the
    /// host can raise an OS/device notification. Receives the fallback reason.
    fallback_notifier: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

#[allow(dead_code)]
impl ChatApprover {
    pub fn new(
        request_tx: mpsc::UnboundedSender<(
            Option<String>,
            ApprovalRequest,
            oneshot::Sender<ApprovalDecision>,
        )>,
        allow_all: Arc<AtomicBool>,
        plan_mode: Arc<AtomicBool>,
    ) -> Self {
        Self {
            request_tx,
            allow_all,
            plan_mode,
            policy: None,
            config_mode: ApprovalMode::Ask,
            stats: harness_core::ApprovalStats::default(),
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
    pub fn with_policy(mut self, policy: harness_core::ApprovalPolicyCell) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Wire the `auto` decision model directly (tests / embedding): mutating calls are judged
    /// against the user's priority instructions before the level rules apply.
    #[allow(dead_code)]
    pub fn with_decider(mut self, decider: Arc<AutoDecider>) -> Self {
        self.decider = Some(decider);
        self
    }

    /// The live `auto` decider, when one is configured (used by the send gate).
    #[allow(dead_code)]
    pub fn decider_handle(&self) -> Option<Arc<AutoDecider>> {
        self.current_decider()
    }

    /// Wire the shared decider cell: the loops rebuild the decider there after approval-model
    /// picks and `/instructions` edits, so a live session tracks them.
    pub fn with_decider_cell(
        mut self,
        cell: Arc<std::sync::Mutex<Option<Arc<AutoDecider>>>>,
    ) -> Self {
        self.decider_cell = Some(cell);
        self
    }

    /// The decider to consult for one call: the shared cell's current value when wired,
    /// else the directly-constructed decider.
    fn current_decider(&self) -> Option<Arc<AutoDecider>> {
        if let Some(cell) = &self.decider_cell {
            if let Ok(guard) = cell.lock() {
                let d = guard.clone();
                drop(guard);
                return d;
            }
        }
        self.decider.clone()
    }

    /// Hook fired on every decider fallback (timeout/error/unconfigured), before the human
    /// prompt goes out — the host's cue to raise an OS/device notification.
    pub fn with_fallback_notifier(mut self, notifier: Arc<dyn Fn(String) + Send + Sync>) -> Self {
        self.fallback_notifier = Some(notifier);
        self
    }

    /// Outcome counters shared with the session owner (the Work loop reads
    /// consecutive denials at turn end).
    pub fn stats_handle(&self) -> harness_core::ApprovalStats {
        self.stats.clone()
    }

    fn effective_policy(&self) -> harness_core::SessionApprovalPolicy {
        match &self.policy {
            Some(cell) => harness_core::approval_policy_of(cell),
            None => harness_core::SessionApprovalPolicy::Inherited,
        }
    }

    /// The effective level: the session policy against config when a policy
    /// cell is wired, else the legacy allow-all bool (true = yolo).
    fn effective_level(&self, policy: harness_core::SessionApprovalPolicy) -> ApprovalLevel {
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
impl Approver for ChatApprover {
    fn activity_notifier(&self) -> Option<Arc<Notify>> {
        Some(self.activity.clone())
    }

    async fn approve(&self, request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        // Working-mode gate (Plan): not an approval decision, not counted
        // in approval stats, unaffected by /approvals on/off.
        if self.plan_mode.load(Ordering::SeqCst) {
            return Err(HarnessError::ApprovalRejected(
                "plan mode (WorkingMode::Plan) active: mutating tool calls are disabled \
                 (Shift+Tab or /plan switches the working mode; /approvals does not affect this)"
                    .to_string(),
            ));
        }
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
                        self.stats.record(harness_core::outcome_of(&decision));
                        if matches!(
                            decision,
                            ApprovalDecision::Deny | ApprovalDecision::DenyWithFeedback(_)
                        ) {
                            return Ok(decision);
                        }
                        if !harness_core::is_destructive_call(&request.tool, &request.arguments) {
                            return Ok(decision);
                        }
                        // Destructive but decider-approved: ask the human, unmarked.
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

impl ChatApprover {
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
        let session_id = harness_core::session_context::current();
        if self
            .request_tx
            .send((session_id, request, decision_tx))
            .is_err()
        {
            self.stats.record(harness_core::ApprovalOutcome::Deny);
            return Ok(ApprovalDecision::Deny);
        }
        match decision_rx.await {
            Ok(decision) => {
                self.stats.record(harness_core::outcome_of(&decision));
                Ok(decision)
            }
            Err(_) => {
                self.stats.record(harness_core::ApprovalOutcome::Deny);
                Ok(ApprovalDecision::Deny)
            }
        }
    }
}

/// Fallback terminal approver for non-chat sessions.
pub struct TerminalApprover;

#[async_trait]
impl Approver for TerminalApprover {
    async fn approve(&self, request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        let text = render_approval_box(request, 0, 72);
        print!("{}", text);
        // Every key this accepts is named: it took `a` as well, and a prompt that hides a key is a
        // prompt a user cannot trust to describe the choice in front of them.
        print!("Choose [y]es / [a]ccept / [n]o: ");
        let _ = io::stdout().flush();

        match read_line().await.trim().chars().next() {
            Some('y') | Some('Y') | Some('a') | Some('A') => Ok(ApprovalDecision::Run),
            _ => Ok(ApprovalDecision::Deny),
        }
    }
}

async fn read_line() -> String {
    use tokio::io::AsyncBufReadExt;
    let mut reader = tokio::io::BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    let _ = reader.read_line(&mut line).await;
    line
}

pub fn build_approver(config: &Config) -> Arc<dyn Approver> {
    match config.tools.approval {
        ApprovalMode::Allow => Arc::new(AllowAll),
        ApprovalMode::Deny => Arc::new(DenyAll),
        ApprovalMode::Ask if io::stdin().is_terminal() => Arc::new(TerminalApprover),
        // Headless / non-terminal: fail closed — no interactive human to ask.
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
#[allow(dead_code)]
pub fn approval_settings_with_decider(config: &Config, decider_active: bool) -> ApprovalSettings {
    ApprovalSettings {
        timeout: Duration::from_secs(config.tools.approval_timeout_secs),
        mutating_overrides: config.tools.mutating_overrides.clone(),
        auto_decider_active: decider_active,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ask_without_a_terminal_fails_closed() {
        let mut config = Config::default();
        config.tools.approval = ApprovalMode::Ask;

        let approver = build_approver(&config);
        let result = approver.approve(&ApprovalRequest::default()).await;
        assert!(
            result.is_err(),
            "headless ask must fail closed, not auto-approve"
        );
        let err = result.unwrap_err();
        assert!(matches!(err, HarnessError::ApprovalRejected(_)));
    }

    #[tokio::test]
    async fn allow_and_deny_do_not_ask() {
        let mut config = Config::default();

        config.tools.approval = ApprovalMode::Allow;
        assert_eq!(
            build_approver(&config)
                .approve(&ApprovalRequest::default())
                .await
                .unwrap(),
            ApprovalDecision::Run
        );

        config.tools.approval = ApprovalMode::Deny;
        assert_eq!(
            build_approver(&config)
                .approve(&ApprovalRequest::default())
                .await
                .unwrap(),
            ApprovalDecision::Deny
        );
    }

    #[tokio::test]
    async fn chat_approver_respects_allow_all_without_deadlock() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let allow_all = Arc::new(AtomicBool::new(false));
        let plan_mode = Arc::new(AtomicBool::new(false));
        let approver = ChatApprover::new(tx, allow_all.clone(), plan_mode);

        // Initial request should ask
        let req = ApprovalRequest::default();
        tokio::spawn(async move {
            if let Some((_sid, _request, decision_tx)) = rx.recv().await {
                let _ = decision_tx.send(ApprovalDecision::Run);
            }
        });

        let decision = approver.approve(&req).await.unwrap();
        assert_eq!(decision, ApprovalDecision::Run);

        // Turn on allow_all: subsequent requests bypass the channel completely
        allow_all.store(true, Ordering::SeqCst);
        let decision2 = approver.approve(&req).await.unwrap();
        assert_eq!(decision2, ApprovalDecision::Run);
    }

    #[tokio::test]
    async fn chat_approver_denies_on_dropped_receiver() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let allow_all = Arc::new(AtomicBool::new(false));
        let plan_mode = Arc::new(AtomicBool::new(false));
        let approver = ChatApprover::new(tx, allow_all, plan_mode);

        let req = ApprovalRequest::default();
        tokio::spawn(async move {
            if let Some((_sid, _request, decision_tx)) = rx.recv().await {
                // Drop decision_tx without sending
                drop(decision_tx);
            }
        });

        let decision = approver.approve(&req).await.unwrap();
        assert_eq!(decision, ApprovalDecision::Deny);
    }

    #[tokio::test]
    async fn chat_approver_gates_mutations_in_plan_mode() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let allow_all = Arc::new(AtomicBool::new(true)); // Even with allow_all on
        let plan_mode = Arc::new(AtomicBool::new(true)); // Plan mode takes precedence
        let approver = ChatApprover::new(tx, allow_all, plan_mode);

        let req = ApprovalRequest::default();
        let err = approver
            .approve(&req)
            .await
            .expect_err("must reject in plan mode");
        assert!(matches!(err, HarnessError::ApprovalRejected(_)));
    }

    /// A child runs in its own session scope but shares this exact approver with the main turn.
    #[tokio::test]
    async fn chat_approver_allow_all_answers_a_child_without_touching_the_channel() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let allow_all = Arc::new(AtomicBool::new(true));
        let plan_mode = Arc::new(AtomicBool::new(false));
        let approver = ChatApprover::new(tx, allow_all, plan_mode);

        let req = ApprovalRequest::default();
        let decision =
            harness_core::session_context::scope("sub_child_allow", None, approver.approve(&req))
                .await
                .unwrap();
        assert_eq!(decision, ApprovalDecision::Run);
        assert!(
            rx.try_recv().is_err(),
            "auto mode must answer in-process, with no modal queued for the child"
        );
    }

    /// The session tag is what lets the UI tell a child's request from the main model's.
    #[tokio::test]
    async fn chat_approver_tags_child_requests_with_the_child_session() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let approver = ChatApprover::new(
            tx,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let req = ApprovalRequest::default();
        let decision = tokio::spawn(async move {
            harness_core::session_context::scope("sub_child_ask", None, approver.approve(&req))
                .await
        });

        let (sid, _, resp_tx) = rx.recv().await.expect("child request must reach the UI");
        assert_eq!(sid.as_deref(), Some("sub_child_ask"));
        let _ = resp_tx.send(ApprovalDecision::Run);
        assert_eq!(decision.await.unwrap().unwrap(), ApprovalDecision::Run);
    }

    #[tokio::test]
    async fn chat_approver_plan_mode_rejects_a_child_even_with_allow_all() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let approver = ChatApprover::new(
            tx,
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(true)),
        );

        let req = ApprovalRequest::default();
        let err =
            harness_core::session_context::scope("sub_child_plan", None, approver.approve(&req))
                .await
                .expect_err("plan mode must reject a child even in auto mode");
        assert!(matches!(err, HarnessError::ApprovalRejected(_)));
    }

    #[tokio::test]
    async fn chat_approver_denies_a_child_when_the_receiver_is_dropped() {
        let (tx, rx) = mpsc::unbounded_channel();
        let approver = ChatApprover::new(
            tx,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        drop(rx);

        let req = ApprovalRequest::default();
        let decision =
            harness_core::session_context::scope("sub_child_closed", None, approver.approve(&req))
                .await
                .unwrap();
        assert_eq!(decision, ApprovalDecision::Deny);
    }

    #[tokio::test]
    async fn hard_config_deny_beats_session_allow_all() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let allow_all = Arc::new(AtomicBool::new(true));
        let cell =
            harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Yolo);
        let approver = ChatApprover::new(tx, allow_all, Arc::new(AtomicBool::new(false)))
            .with_config_mode(ApprovalMode::Deny)
            .with_policy(cell);
        let decision = approver.approve(&ApprovalRequest::default()).await.unwrap();
        assert_eq!(decision, ApprovalDecision::Deny);
    }

    #[tokio::test]
    async fn session_policy_off_bypasses_the_popup_and_records_stats() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let allow_all = Arc::new(AtomicBool::new(false));
        let cell =
            harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Inherited);
        let approver = ChatApprover::new(tx, allow_all.clone(), Arc::new(AtomicBool::new(false)))
            .with_config_mode(ApprovalMode::Ask)
            .with_policy(cell.clone());
        let stats = approver.stats_handle();

        // /approvals off: policy + mirror flip together, popup never queued.
        harness_core::set_approvals_enabled(&cell, &allow_all, ApprovalMode::Ask, false);
        let decision = approver.approve(&ApprovalRequest::default()).await.unwrap();
        assert_eq!(decision, ApprovalDecision::Run);
        assert_eq!(stats.consecutive_denials(), 0);
    }

    #[tokio::test]
    async fn auto_level_runs_ordinary_calls_without_the_popup() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let allow_all = Arc::new(AtomicBool::new(false));
        let cell =
            harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Auto);
        let approver = ChatApprover::new(tx, allow_all.clone(), Arc::new(AtomicBool::new(false)))
            .with_config_mode(ApprovalMode::Ask)
            .with_policy(cell.clone());
        let stats = approver.stats_handle();

        // The legacy bool mirror must stay false in auto.
        harness_core::set_approval_level(&cell, &allow_all, ApprovalMode::Ask, ApprovalLevel::Auto);
        assert!(!allow_all.load(Ordering::SeqCst));

        let ordinary = ApprovalRequest {
            tool: "write_file".to_string(),
            arguments: serde_json::json!({"path": "a.md", "content": "hi"}),
            ..Default::default()
        };
        let decision = approver.approve(&ordinary).await.unwrap();
        assert_eq!(decision, ApprovalDecision::Run);
        assert!(rx.try_recv().is_err(), "auto must not queue a popup");
        assert_eq!(stats.consecutive_denials(), 0);
    }

    #[tokio::test]
    async fn auto_level_prompts_for_destructive_calls() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let allow_all = Arc::new(AtomicBool::new(false));
        let cell =
            harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Auto);
        let approver = ChatApprover::new(tx, allow_all, Arc::new(AtomicBool::new(false)))
            .with_config_mode(ApprovalMode::Ask)
            .with_policy(cell);
        let destructive = ApprovalRequest {
            tool: "terminal".to_string(),
            arguments: serde_json::json!({"command": "rm -rf build"}),
            ..Default::default()
        };
        let task = tokio::spawn(async move { approver.approve(&destructive).await });
        let (_sid, _req, resp_tx) = rx.recv().await.expect("destructive call must prompt");
        let _ = resp_tx.send(ApprovalDecision::Deny);
        assert_eq!(task.await.unwrap().unwrap(), ApprovalDecision::Deny);
    }

    #[tokio::test]
    async fn yolo_level_still_respects_plan_mode() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let cell =
            harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Yolo);
        let approver = ChatApprover::new(
            tx,
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(true)),
        )
        .with_config_mode(ApprovalMode::Ask)
        .with_policy(cell);
        let err = approver
            .approve(&ApprovalRequest::default())
            .await
            .expect_err("plan mode must reject even at yolo");
        assert!(matches!(err, HarnessError::ApprovalRejected(_)));
    }

    #[test]
    fn settings_come_from_the_config_keys() {
        let mut config = Config::default();
        config.tools.approval_timeout_secs = 7;
        config.tools.mutating_overrides = vec!["save_note".to_string()];

        let settings = approval_settings(&config);
        assert_eq!(settings.timeout, Duration::from_secs(7));
        assert_eq!(settings.mutating_overrides, vec!["save_note".to_string()]);
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;

    #[test]
    fn command_popup_matches_the_design() {
        let request = ApprovalRequest {
            tool: "terminal".to_string(),
            call_id: "c1".to_string(),
            target: Some("ls -la && head -100 README.md agents.md 2>/dev/null".to_string()),
            diff: None,
            arguments: serde_json::json!({"command": "ls -la"}),
            fallback_reason: None,
            context: None,
        };
        let text = render_approval_box(&request, 0, 74);
        print!("\n{}", text);
        assert!(text.contains("Tool Execution Approval"));
        assert!(text.contains("The agent requested access to: terminal"));
        assert!(text.contains("$ ls -la && head -100 README.md"));
        assert!(text.contains("[y] Approve once"));
        assert!(text.contains("[a] Approve all for this session"));
        assert!(text.contains("[n] Deny execution"));
        // Every visible row is the same display width: the box must not wobble.
        let widths: Vec<usize> = text
            .lines()
            .map(|l| dialoguer::console::strip_ansi_codes(l).chars().count())
            .collect();
        assert!(
            widths.iter().all(|&w| w == widths[0]),
            "widths: {:?}",
            widths
        );
    }

    #[test]
    fn focus_moves_mark_the_selected_action() {
        let request = ApprovalRequest {
            tool: "write_file".to_string(),
            call_id: "c2".to_string(),
            target: Some("/tmp/report.md".to_string()),
            diff: Some("--- a/report.md\n+++ b/report.md\n@@ -1 +1 @@\n-old\n+new\n".to_string()),
            arguments: serde_json::json!({}),
            fallback_reason: None,
            context: None,
        };
        for selected in 0..3 {
            let text = render_approval_box(&request, selected, 74);
            let plain = dialoguer::console::strip_ansi_codes(&text).to_string();
            let focused = plain.lines().filter(|l| l.contains('❯')).count();
            assert_eq!(
                focused, 1,
                "selected={} must mark exactly one action",
                selected
            );
            assert!(plain.contains("Diff"), "diff panel must render");
            assert!(plain.contains("+new"));
        }
    }

    #[test]
    fn narrow_terminal_approval_box_does_not_overflow_or_wobble() {
        let request = ApprovalRequest {
            tool: "terminal".to_string(),
            call_id: "c3".to_string(),
            target: Some(
                "ls -la ~/Downloads/rust-agent-harness 2>/dev/null; echo '---'; ls".to_string(),
            ),
            diff: None,
            arguments: serde_json::json!({"command": "ls -la"}),
            fallback_reason: None,
            context: None,
        };
        for width in [36, 42, 50, 60] {
            let text = render_approval_box(&request, 0, width);
            let widths: Vec<usize> = text
                .lines()
                .map(|l| dialoguer::console::strip_ansi_codes(l).chars().count())
                .collect();
            assert!(
                widths.iter().all(|&w| w == widths[0]),
                "widths at width={}: {:?}",
                width,
                widths
            );
            assert!(
                widths[0] <= width,
                "box width {} exceeds terminal width {}",
                widths[0],
                width
            );
        }
    }
}
