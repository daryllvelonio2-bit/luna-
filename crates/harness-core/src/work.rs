//! Working modes and the autonomous Work loop state machine.
//!
//! Three working principles govern *loop behaviour only*: how a session
//! continues after a turn. They are deliberately orthogonal to approvals
//! ([`crate::approval::SessionApprovalPolicy`]), which govern whether a
//! mutating tool call runs. Neither axis reads the other's state; the only
//! interface is Work reacting to approval *outcomes* through
//! [`WorkRunState::on_turn_reply`]'s denial count.
//!
//! Work is *persistent*: while a run is armed the agent stays inside its
//! current turn (injected instructions plus in-turn `sleep`/`send_message`
//! tools) instead of ending the turn and being relaunched by a timer. The
//! harness only relaunches a fresh turn when the previous one was cut short
//! by an error, a cancel, or a budget/deadline yield — and then only after
//! the run's backoff, never on a bare unbounded `Continue`.
//!
//! Pure logic only — no terminal formatting lives here. The TUI turn-end
//! handler and the web runtime share this state machine.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::types::WorkSettings;
use crate::error::HarnessError;
use crate::goal::{evaluate_reply, GoalVerdict};

/// The three working principles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkingMode {
    /// One prompt, one turn, then wait for the user (today's Build).
    #[default]
    #[serde(alias = "build", alias = "normal")]
    Default,
    /// 24/7 autonomous worker: one persistent turn (in-turn sleep/report),
    /// relaunched fresh only after an error, cancel, or budget yield.
    Work,
    /// Read-only planning: mutating tools are gated off by the mode gate.
    Plan,
}

impl WorkingMode {
    pub fn label(self) -> &'static str {
        match self {
            WorkingMode::Default => "Default",
            WorkingMode::Work => "Work",
            WorkingMode::Plan => "Plan",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            WorkingMode::Default => "default",
            WorkingMode::Work => "work",
            WorkingMode::Plan => "plan",
        }
    }

    /// Parse a stored `sessions.working_mode` value, falling back to `Default`.
    pub fn parse_stored(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "work" | "continuous" => WorkingMode::Work,
            "plan" => WorkingMode::Plan,
            _ => WorkingMode::Default,
        }
    }

    /// Tab order: Default -> Work -> Plan -> Default.
    pub fn cycle(self) -> Self {
        match self {
            WorkingMode::Default => WorkingMode::Work,
            WorkingMode::Work => WorkingMode::Plan,
            WorkingMode::Plan => WorkingMode::Default,
        }
    }

    /// Parse a working-mode name. Legacy approval words (`auto`, `yolo`,
    /// `allow`, `ask`) are *not* modes and are rejected here; callers that
    /// accept legacy web payloads map them onto the approvals axis instead.
    pub fn parse_lossy(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "default" | "build" | "normal" => Ok(WorkingMode::Default),
            "work" | "continuous" | "never_stop" | "never-stop" | "loop" | "daemon" => {
                Ok(WorkingMode::Work)
            }
            "plan" => Ok(WorkingMode::Plan),
            other => Err(format!(
                "unknown working mode: {other} (expected default|work|plan)"
            )),
        }
    }

    /// Whether this mode gates mutating tools off (Plan only).
    pub fn gates_mutations(self) -> bool {
        matches!(self, WorkingMode::Plan)
    }

    /// Whether this mode keeps launching turns on its own (Work only).
    pub fn loops(self) -> bool {
        matches!(self, WorkingMode::Work)
    }
}

impl std::fmt::Display for WorkingMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a Work run currently is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkPhase {
    /// No run has been armed in this session.
    #[default]
    Idle,
    /// Objective recorded; the first turn has not completed yet.
    Armed,
    /// A turn is in flight.
    Running,
    /// A turn finished and its verdict is being applied.
    Evaluating,
    /// Waiting out the cooldown before the next turn. Interruptible.
    Sleeping,
    /// Stopped because approvals kept being denied/timing out. Needs
    /// `/work resume` or a fresh user turn; never auto-resumes.
    Paused,
    /// The model reported an unresolvable blocker.
    Blocked,
    /// The model verified the objective complete.
    Complete,
    /// The user stopped the run (`/work off` or leaving Work mode).
    Stopped,
}

impl WorkPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkPhase::Idle => "idle",
            WorkPhase::Armed => "armed",
            WorkPhase::Running => "running",
            WorkPhase::Evaluating => "evaluating",
            WorkPhase::Sleeping => "sleeping",
            WorkPhase::Paused => "paused",
            WorkPhase::Blocked => "blocked",
            WorkPhase::Complete => "complete",
            WorkPhase::Stopped => "stopped",
        }
    }
}

/// What the loop does after a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkVerdict {
    /// The turn ended without the objective closing (deadline, budget,
    /// stall, or an error backoff). This is the ONLY relaunch path now:
    /// a plain answer inside an armed persistent turn never reaches here,
    /// because the agent loop keeps the turn open instead. `reason` says
    /// why the turn yielded, so the next fresh turn knows what happened.
    Yielded {
        cooldown_secs: u64,
        iteration: u64,
        reason: String,
    },
    /// Objective verified complete.
    Complete { summary: String },
    /// Model-reported blocker.
    Blocked { reason: String },
    /// Too many consecutive approval denials: pause for a human.
    Paused { reason: String },
    /// Too many consecutive turn failures: block for a human.
    Failed { reason: String },
}

/// Exponential backoff shared with the process supervisor's pattern:
/// 3s doubling, capped at 60s. `consecutive` is 1-based.
pub fn backoff_delay(consecutive_failures: usize) -> Duration {
    let shift = consecutive_failures.saturating_sub(1).min(5);
    Duration::from_secs((3u64 << shift).min(60))
}

/// Why a persistent turn was allowed to end (yield) instead of staying open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistentYield {
    /// The model emitted `<goal_complete>` with evidence.
    Complete,
    /// The model emitted `<goal_blocked: reason>`.
    Blocked,
    /// Wall-clock deadline reached while the objective was still open.
    Deadline,
    /// Token budget spent.
    Budget,
    /// Too many consecutive rounds with no new tool calls (no progress).
    Stalled,
    /// Too many consecutive approval denials/timeouts.
    Paused,
}

/// What the harness should tell the model when it tries to end a persistent
/// turn while authorized work remains. Pure data; the agent loop renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistentHint {
    /// Remaining budget, when the run has one.
    pub tokens_remaining: Option<u64>,
    /// Seconds until the wall-clock deadline, when the run has one.
    pub deadline_remaining_secs: Option<u64>,
    /// Consecutive no-tool rounds so far (including this one).
    pub stalled_rounds: u64,
}

/// Shared, in-turn persistent controls for one armed Work run.
///
/// Lives on the agent (cloned into forks) so a sleeper inside the turn and a
/// `send_message` call share the counters with the loop that decides whether
/// a plain answer may end the turn. All mutation goes through one lock so
/// the decision in `conclude_turn` and the tool executions cannot race.
#[derive(Debug, Clone)]
pub struct PersistentControls {
    inner: std::sync::Arc<std::sync::Mutex<PersistentInner>>,
}

#[derive(Debug, Clone)]
struct PersistentInner {
    objective: String,
    armed: bool,
    deadline: Option<std::time::Instant>,
    token_budget: Option<u64>,
    tokens_used: u64,
    max_stalled_rounds: u64,
    max_approval_denials: u64,
    consecutive_stalled: u64,
    consecutive_denials: u64,
}

impl PersistentControls {
    /// Arm controls for `objective`. `None`/zero budgets mean unbounded; a
    /// zero deadline means no wall-clock deadline.
    pub fn new(
        objective: impl Into<String>,
        token_budget: Option<u64>,
        deadline_secs: u64,
        max_stalled_rounds: u64,
        max_approval_denials: u64,
    ) -> Self {
        let now = std::time::Instant::now();
        Self {
            inner: std::sync::Arc::new(std::sync::Mutex::new(PersistentInner {
                objective: objective.into(),
                armed: true,
                deadline: if deadline_secs == 0 {
                    None
                } else {
                    Some(now + Duration::from_secs(deadline_secs))
                },
                token_budget: token_budget.filter(|b| *b > 0),
                tokens_used: 0,
                max_stalled_rounds: max_stalled_rounds.max(1),
                max_approval_denials: max_approval_denials.max(1),
                consecutive_stalled: 0,
                consecutive_denials: 0,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PersistentInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a persistent run is armed on these controls.
    pub fn is_armed(&self) -> bool {
        self.lock().armed
    }

    /// Disarm: the next plain answer ends the turn normally. Used when the
    /// user stops Work mid-turn (`/work off`) without cancelling the turn.
    pub fn disarm(&self) {
        self.lock().armed = false;
    }

    /// Re-arm Work mode (e.g. when `<goal_complete>` or a stall yield is
    /// rejected because open todos remain in `todo_list`).
    pub fn rearm(&self) {
        self.lock().armed = true;
    }

    /// Reset the consecutive tool-free stall counter.
    pub fn reset_stalled(&self) {
        self.lock().consecutive_stalled = 0;
    }

    /// The armed objective, if any.
    pub fn objective(&self) -> String {
        self.lock().objective.clone()
    }

    /// The persistent instructions block for the current objective, rendered
    /// from `prompts.md` (`WORK_PERSISTENT_PROMPT`). `Err` only when the
    /// bundled prompt section is missing, which is a build error.
    pub fn instructions(&self) -> Result<String, HarnessError> {
        let objective = self.objective();
        let body = crate::prompts::section(crate::prompts::WORK_PERSISTENT_PROMPT)?;
        Ok(body
            .replace("{{WORK_OBJECTIVE}}", &objective)
            .replace("{{GOAL_COMPLETE_TAG}}", crate::goal::GOAL_COMPLETE_TAG)
            .replace(
                "{{GOAL_BLOCKED_EXAMPLE}}",
                crate::goal::GOAL_BLOCKED_EXAMPLE,
            ))
    }

    /// Record one finished round's token usage (prompt-completion delta is
    /// the caller's job; here whole-turn usage accumulates).
    pub fn record_tokens(&self, used: u64) {
        let mut inner = self.lock();
        inner.tokens_used = inner.tokens_used.saturating_add(used);
    }

    /// Note one approval denial/timeout observed during the turn.
    pub fn record_denial(&self) {
        let mut inner = self.lock();
        inner.consecutive_denials = inner.consecutive_denials.saturating_add(1);
    }

    /// Note one approval granted during the turn (reset the streak).
    pub fn record_approval(&self) {
        self.lock().consecutive_denials = 0;
    }

    /// Decide whether a tool-free reply may end the turn.
    ///
    /// - `Complete`/`Blocked` tags always end, with the matching yield.
    /// - Open work yields only on deadline/budget/stall/pause caps; caps
    ///   disarm so the *next* turn is a plain turn.
    /// - Otherwise returns `Err(hint)`: keep going inside this turn.
    pub fn on_plain_reply(
        &self,
        reply: &str,
        executed_tools_this_round: usize,
    ) -> Result<PersistentYield, PersistentHint> {
        // Completion/blocker detection is shared with the goal loop so both
        // agree on what "done" means (fences ignored, tag at the tail).
        match crate::goal::evaluate_reply(reply) {
            GoalVerdict::Complete(_) => {
                self.lock().armed = false;
                return Ok(PersistentYield::Complete);
            }
            GoalVerdict::Blocked(_) => {
                self.lock().armed = false;
                return Ok(PersistentYield::Blocked);
            }
            GoalVerdict::Continue => {}
        }

        let mut inner = self.lock();
        if !inner.armed {
            // Disarmed mid-turn (user stopped Work): let the answer stand.
            // Report Complete so the caller treats it as a normal end.
            return Ok(PersistentYield::Complete);
        }
        if inner
            .deadline
            .is_some_and(|d| std::time::Instant::now() >= d)
        {
            inner.armed = false;
            return Ok(PersistentYield::Deadline);
        }
        if let Some(budget) = inner.token_budget {
            if inner.tokens_used >= budget {
                inner.armed = false;
                return Ok(PersistentYield::Budget);
            }
        }
        if inner.consecutive_denials >= inner.max_approval_denials {
            inner.armed = false;
            return Ok(PersistentYield::Paused);
        }
        if executed_tools_this_round == 0 {
            inner.consecutive_stalled = inner.consecutive_stalled.saturating_add(1);
            if inner.consecutive_stalled >= inner.max_stalled_rounds {
                inner.armed = false;
                return Ok(PersistentYield::Stalled);
            }
        } else {
            inner.consecutive_stalled = 0;
        }
        Err(PersistentHint {
            tokens_remaining: inner
                .token_budget
                .map(|b| b.saturating_sub(inner.tokens_used)),
            deadline_remaining_secs: inner.deadline.map(|d| {
                d.saturating_duration_since(std::time::Instant::now())
                    .as_secs()
            }),
            stalled_rounds: inner.consecutive_stalled,
        })
    }
}

/// One armed Work run: an objective pursued turn after turn until the model
/// reports completion/blockage, approvals block it, or the user stops it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRunState {
    pub objective: String,
    /// 1-based count of turns launched for this objective.
    pub iteration: u64,
    #[serde(default)]
    pub phase: WorkPhase,
    #[serde(default)]
    pub consecutive_failures: usize,
    #[serde(default)]
    pub consecutive_approval_denials: usize,
    #[serde(default)]
    pub last_reason: Option<String>,
}

impl WorkRunState {
    /// Arm a run. An empty objective is refused: a 24/7 loop with nothing to
    /// pursue would just burn tokens.
    pub fn new(objective: impl Into<String>) -> Result<Self, HarnessError> {
        let objective = objective.into().trim().to_string();
        if objective.is_empty() {
            return Err(HarnessError::ConfigurationError(
                "work objective must not be empty (usage: /work <objective>)".to_string(),
            ));
        }
        Ok(Self {
            objective,
            iteration: 1,
            phase: WorkPhase::Armed,
            consecutive_failures: 0,
            consecutive_approval_denials: 0,
            last_reason: None,
        })
    }

    /// The prompt for the next automatic turn. Short and delta-only, in the
    /// same spirit as the goal-loop continuation prompts.
    pub fn continuation_prompt(&self) -> String {
        format!(
            "[work loop iteration {}] Continue autonomously toward this objective:\n{}\n\n\
             Keep working step by step with tools. When the objective is fully done and \
             verified, end with <goal_complete>. If you are blocked on something only the \
             user can resolve, end with <goal_blocked: reason>.",
            self.iteration, self.objective
        )
    }

    /// Apply a finished turn's reply plus the number of consecutive approval
    /// denials observed (from the approver's stats) and decide what is next.
    ///
    /// Precedence: complete > blocked > approval-denial cap > yielded.
    /// A plain reply with no tags reaches `Continue` here only when the turn
    /// was cut short outside the persistent loop (error/cancel paths feed
    /// `on_turn_error` instead); an armed persistent turn intercepts plain
    /// replies in the agent loop and never ends on them, so a `Continue`
    /// verdict always carries an explicit yield reason and a cooldown —
    /// there is no bare-Continue relaunch anymore.
    pub fn on_turn_reply(
        &mut self,
        reply: &str,
        consecutive_approval_denials: usize,
        settings: &WorkSettings,
    ) -> WorkVerdict {
        self.phase = WorkPhase::Evaluating;
        self.consecutive_failures = 0;
        self.consecutive_approval_denials = consecutive_approval_denials;

        match evaluate_reply(reply) {
            GoalVerdict::Complete(summary) => {
                self.phase = WorkPhase::Complete;
                self.last_reason = Some(summary.clone());
                WorkVerdict::Complete { summary }
            }
            GoalVerdict::Blocked(reason) => {
                self.phase = WorkPhase::Blocked;
                self.last_reason = Some(reason.clone());
                WorkVerdict::Blocked { reason }
            }
            GoalVerdict::Continue => {
                if consecutive_approval_denials >= settings.max_consecutive_approval_denials.max(1)
                {
                    let reason = format!(
                        "{consecutive_approval_denials} consecutive approval denials \
                         (approvals on, nobody answered). Paused — approve in person, \
                         turn /approvals off, then /work resume."
                    );
                    self.phase = WorkPhase::Paused;
                    self.last_reason = Some(reason.clone());
                    return WorkVerdict::Paused { reason };
                }
                self.iteration += 1;
                self.phase = WorkPhase::Sleeping;
                let reason = "turn ended without completing the objective; \
                              resuming in a fresh turn"
                    .to_string();
                self.last_reason = Some(reason.clone());
                WorkVerdict::Yielded {
                    cooldown_secs: settings.cooldown_secs,
                    iteration: self.iteration,
                    reason,
                }
            }
        }
    }

    /// Apply a failed turn (provider error, panic, hand-off failure):
    /// back off, and block once the failure cap is spent.
    pub fn on_turn_error(&mut self, error: &str, settings: &WorkSettings) -> WorkVerdict {
        self.consecutive_failures += 1;
        if self.consecutive_failures >= settings.max_consecutive_failures.max(1) {
            let reason = format!(
                "{} consecutive turn failures (last: {error}). Blocked — /work resume \
                 retries, /work off stops.",
                self.consecutive_failures
            );
            self.phase = WorkPhase::Blocked;
            self.last_reason = Some(reason.clone());
            return WorkVerdict::Failed { reason };
        }
        self.phase = WorkPhase::Sleeping;
        self.last_reason = Some(error.to_string());
        WorkVerdict::Yielded {
            cooldown_secs: backoff_delay(self.consecutive_failures).as_secs(),
            iteration: self.iteration,
            reason: format!("turn failed ({error}); backing off before a fresh turn"),
        }
    }

    /// Resume a Paused/Blocked run: the next launch is iteration+1 after a
    /// fresh user decision. Failure counters reset; the objective is kept.
    pub fn resume(&mut self) {
        self.consecutive_failures = 0;
        self.consecutive_approval_denials = 0;
        self.iteration += 1;
        self.phase = WorkPhase::Armed;
    }

    /// Whether the loop should relaunch on its own right now. Only Sleeping
    /// auto-wakes; Paused/Blocked wait for a human by design.
    pub fn should_auto_wake(&self) -> bool {
        matches!(self.phase, WorkPhase::Sleeping)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_mode_labels_cycle_and_parse() {
        assert_eq!(WorkingMode::default(), WorkingMode::Default);
        assert_eq!(WorkingMode::Default.cycle(), WorkingMode::Work);
        assert_eq!(WorkingMode::Work.cycle(), WorkingMode::Plan);
        assert_eq!(WorkingMode::Plan.cycle(), WorkingMode::Default);
        assert_eq!(
            WorkingMode::parse_lossy("build").unwrap(),
            WorkingMode::Default
        );
        assert_eq!(
            WorkingMode::parse_lossy(" WORK ").unwrap(),
            WorkingMode::Work
        );
        assert_eq!(WorkingMode::parse_lossy("plan").unwrap(), WorkingMode::Plan);
        // Legacy approval words are not modes.
        assert!(WorkingMode::parse_lossy("auto").is_err());
        assert!(WorkingMode::parse_lossy("yolo").is_err());
        assert!(WorkingMode::Plan.gates_mutations());
        assert!(!WorkingMode::Work.gates_mutations());
        assert!(WorkingMode::Work.loops());
        // Serde: legacy "build" alias deserializes to Default.
        let mode: WorkingMode = serde_yaml::from_str("build").unwrap();
        assert_eq!(mode, WorkingMode::Default);
    }

    #[test]
    fn work_run_refuses_empty_objective() {
        assert!(WorkRunState::new("   ").is_err());
        let run = WorkRunState::new(" ship it ").unwrap();
        assert_eq!(run.objective, "ship it");
        assert_eq!(run.iteration, 1);
        assert_eq!(run.phase, WorkPhase::Armed);
        assert!(run.continuation_prompt().contains("ship it"));
    }

    #[test]
    fn work_verdicts_complete_blocked_and_continue() {
        let settings = WorkSettings::default();
        let mut run = WorkRunState::new("do the thing").unwrap();

        let verdict = run.on_turn_reply("still working", 0, &settings);
        assert_eq!(
            verdict,
            WorkVerdict::Yielded {
                cooldown_secs: settings.cooldown_secs,
                iteration: 2,
                reason: "turn ended without completing the objective; \
                         resuming in a fresh turn"
                    .to_string(),
            }
        );
        assert_eq!(run.phase, WorkPhase::Sleeping);
        assert!(run.should_auto_wake());

        let verdict = run.on_turn_reply("done\n<goal_complete>", 0, &settings);
        assert!(matches!(verdict, WorkVerdict::Complete { .. }));
        assert_eq!(run.phase, WorkPhase::Complete);
        assert!(!run.should_auto_wake());

        let mut run = WorkRunState::new("do the thing").unwrap();
        let verdict = run.on_turn_reply("stuck\n<goal_blocked: need token>", 0, &settings);
        assert_eq!(
            verdict,
            WorkVerdict::Blocked {
                reason: "need token".to_string()
            }
        );
        assert_eq!(run.phase, WorkPhase::Blocked);
    }

    #[test]
    fn approval_denial_cap_pauses_before_continuing() {
        let settings = WorkSettings {
            max_consecutive_approval_denials: 3,
            ..WorkSettings::default()
        };
        let mut run = WorkRunState::new("do the thing").unwrap();
        let verdict = run.on_turn_reply("tried to edit", 3, &settings);
        assert!(matches!(verdict, WorkVerdict::Paused { .. }));
        assert_eq!(run.phase, WorkPhase::Paused);
        assert!(!run.should_auto_wake());

        run.resume();
        assert_eq!(run.phase, WorkPhase::Armed);
        assert_eq!(run.consecutive_approval_denials, 0);
    }

    #[test]
    fn turn_errors_back_off_then_block() {
        let settings = WorkSettings {
            max_consecutive_failures: 2,
            ..WorkSettings::default()
        };
        let mut run = WorkRunState::new("do the thing").unwrap();
        let verdict = run.on_turn_error("provider timeout", &settings);
        assert_eq!(
            verdict,
            WorkVerdict::Yielded {
                cooldown_secs: 3,
                iteration: 1,
                reason: "turn failed (provider timeout); backing off before a fresh turn"
                    .to_string(),
            }
        );
        assert_eq!(run.phase, WorkPhase::Sleeping);

        let verdict = run.on_turn_error("provider timeout", &settings);
        assert!(matches!(verdict, WorkVerdict::Failed { .. }));
        assert_eq!(run.phase, WorkPhase::Blocked);
        assert!(!run.should_auto_wake());
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_delay(1), Duration::from_secs(3));
        assert_eq!(backoff_delay(2), Duration::from_secs(6));
        assert_eq!(backoff_delay(3), Duration::from_secs(12));
        assert_eq!(backoff_delay(50), Duration::from_secs(60));
    }

    #[test]
    fn persistent_plain_reply_hints_until_stall_cap() {
        let controls = PersistentControls::new("ship it", None, 0, 2, 3);
        // First plain answer with no tools this round: keep the turn open.
        let hint = controls.on_plain_reply("halfway there", 0).unwrap_err();
        assert_eq!(hint.stalled_rounds, 1);
        assert!(controls.is_armed());
        // A round with tool calls resets the stall streak.
        let hint = controls.on_plain_reply("progress", 1).unwrap_err();
        assert_eq!(hint.stalled_rounds, 0);
        // Two consecutive tool-free rounds hit the cap and yield.
        let _ = controls.on_plain_reply("x", 0).unwrap_err();
        let yielded = controls.on_plain_reply("y", 0).unwrap();
        assert_eq!(yielded, PersistentYield::Stalled);
        assert!(!controls.is_armed());
    }

    #[test]
    fn persistent_completion_and_blocked_always_end() {
        let controls = PersistentControls::new("ship it", None, 0, 3, 3);
        assert_eq!(
            controls.on_plain_reply("done\n<goal_complete>", 0),
            Ok(PersistentYield::Complete)
        );
        assert!(!controls.is_armed());

        let controls = PersistentControls::new("ship it", None, 0, 3, 3);
        assert_eq!(
            controls.on_plain_reply("stuck\n<goal_blocked: need token>", 0),
            Ok(PersistentYield::Blocked)
        );
        assert!(!controls.is_armed());
    }

    #[test]
    fn persistent_budget_and_denial_caps_yield() {
        let controls = PersistentControls::new("ship it", Some(100), 0, 3, 2);
        controls.record_tokens(60);
        let hint = controls.on_plain_reply("working", 1).unwrap_err();
        assert_eq!(hint.tokens_remaining, Some(40));
        controls.record_tokens(40);
        assert_eq!(
            controls.on_plain_reply("working", 1),
            Ok(PersistentYield::Budget)
        );

        let controls = PersistentControls::new("ship it", None, 0, 3, 2);
        controls.record_denial();
        controls.record_denial();
        assert_eq!(
            controls.on_plain_reply("working", 1),
            Ok(PersistentYield::Paused)
        );
    }

    #[test]
    fn persistent_disarm_lets_plain_reply_end() {
        let controls = PersistentControls::new("ship it", None, 0, 3, 3);
        controls.disarm();
        assert_eq!(
            controls.on_plain_reply("final answer", 0),
            Ok(PersistentYield::Complete)
        );
    }

    #[test]
    fn persistent_instructions_render_objective_and_tags() {
        let controls = PersistentControls::new("ship the thing", None, 0, 3, 3);
        let text = controls.instructions().unwrap();
        assert!(text.contains("ship the thing"), "{text}");
        assert!(text.contains("<goal_complete>"), "{text}");
        assert!(text.contains("<goal_blocked:"), "{text}");
        assert!(!text.contains("{{"), "unrendered placeholder in: {text}");
    }
}
