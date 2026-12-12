//! Working modes and the autonomous Work loop state machine.
//!
//! Three working principles govern *loop behaviour only*: how a session
//! continues after a turn. They are deliberately orthogonal to approvals
//! ([`crate::approval::SessionApprovalPolicy`]), which govern whether a
//! mutating tool call runs. Neither axis reads the other's state; the only
//! interface is Work reacting to approval *outcomes* through
//! [`WorkRunState::on_turn_reply`]'s denial count.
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
    /// 24/7 autonomous worker: turn, evaluate, sleep interruptibly, relaunch.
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
    /// Keep going: sleep for the cooldown, then relaunch.
    Continue { cooldown_secs: u64, iteration: u64 },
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
    /// Precedence: complete > blocked > approval-denial cap > continue.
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
                WorkVerdict::Continue {
                    cooldown_secs: settings.cooldown_secs,
                    iteration: self.iteration,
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
        WorkVerdict::Continue {
            cooldown_secs: backoff_delay(self.consecutive_failures).as_secs(),
            iteration: self.iteration,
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
            WorkVerdict::Continue {
                cooldown_secs: settings.cooldown_secs,
                iteration: 2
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
            WorkVerdict::Continue {
                cooldown_secs: 3,
                iteration: 1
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
}
