//! Zen free-limit recovery (`/opencode-free-bypass`): when the free route hits its
//! per-IP limit mid-work, toggle mobile data off/on to mint a fresh IP (and bucket),
//! soft-cancel the in-flight call, send `continue`, and keep re-sending `continue`
//! every 10 seconds until real progress events prove the agent woke up again.
//!
//! The trigger is deliberately narrow:
//! - It fires **once per distinct limit hit**: the moment Zen returns the free-limit
//!   error, that IP's allowance is actually spent (we never guess a call count — Zen
//!   does not publish one, and the per-IP `sent` counter in `ip_segments` is the record
//!   of what it took). Retries of the same hit do not re-fire it.
//! - It only proceeds when the public IP **actually changed** after the toggle. Same IP
//!   afterwards means the toggle did not take (data never dropped, carrier held the
//!   lease) and continuing would just re-hit the same spent bucket — so the cycle
//!   aborts and says so instead of spamming `continue`.
//! - It only runs when armed with `/opencode-free-bypass` and a device serial is
//!   configured; toggling a phone's data is a visible side effect the user opts into.
//!
//! Progress is observed, not assumed: the recovery loop watches the agent's own event
//! stream (`ContentDelta` / `ToolExecuting` / `ToolExecuted` / `ReasoningDelta` after
//! the send) and only stops once one arrives. The agent "not waking up" after a cancel
//! is exactly the failure this loop exists to ride out.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::agent::{AgentEvent, InterruptHandle, InterruptOutcome};

/// How long mobile data stays off during the toggle: 0.5 seconds, as specified.
pub const DATA_OFF_MS: u64 = 500;
/// How long to wait for progress after each `continue` before sending another.
pub const CONTINUE_INTERVAL_SECS: u64 = 10;
/// Hard bound on recovery continues per trigger, so a dead route cannot loop forever.
pub const MAX_CONTINUES: u32 = 30;

/// What the toggle driver does, supplied by the platform layer (adb shell-out) so this
/// state machine stays testable with a fake.
#[async_trait::async_trait]
pub trait DataToggle: Send + Sync {
    /// Turn mobile data off, wait `off_ms`, turn it back on, settle, and return the
    /// public IP detected after the toggle (`None` when detection failed entirely).
    async fn toggle_and_detect_ip(&self, off_ms: u64) -> Option<String>;
}

/// Shared on/off arming flag toggled by `/opencode-free-bypass`.
#[derive(Debug, Default)]
pub struct QuotaBypass {
    armed: AtomicBool,
}

impl QuotaBypass {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    /// Flip the flag; returns the new state.
    pub fn toggle(&self) -> bool {
        let next = !self.is_armed();
        self.armed.store(next, Ordering::SeqCst);
        next
    }
}

/// The process-wide bypass flag every session shares. `/opencode-free-bypass` in any
/// chat arms/disarms recovery for the whole process — the toggle is a machine-level
/// action (it flips the phone's data), so per-session flags would race each other.
static GLOBAL_BYPASS: std::sync::OnceLock<Arc<QuotaBypass>> = std::sync::OnceLock::new();

/// The shared bypass flag for this process.
pub fn global_bypass() -> Arc<QuotaBypass> {
    GLOBAL_BYPASS
        .get_or_init(|| Arc::new(QuotaBypass::new()))
        .clone()
}

/// One recovery cycle's outcome, reported to observers/logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// IP changed and progress was observed after `continues` continue(s).
    Recovered { continues: u32 },
    /// The toggle ran but the public IP did not change; nothing was sent.
    IpUnchanged { ip_before: String, ip_after: String },
    /// IP changed, but no progress event arrived within the continue budget.
    NoProgress { continues: u32 },
    /// The toggle/detection itself failed.
    ToggleFailed { reason: String },
}

/// The recovery coordinator: fed quota-hit notifications from the provider client,
/// drives at most one cycle at a time, and reports each cycle once.
pub struct QuotaRecovery {
    handle: Arc<InterruptHandle>,
    toggle: Arc<dyn DataToggle>,
    armed: Arc<QuotaBypass>,
    /// A cycle is running (guards against overlapping triggers from retries).
    in_flight: Mutex<bool>,
    /// The segment key of the last limit hit that already triggered a cycle, so the
    /// same hit's retries (session rotations, core backoff) never re-fire it. A *new*
    /// hit on the same IP after a completed cycle may fire again — that is a genuinely
    /// new exhaustion of a fresh bucket after real work.
    last_triggered_segment: Mutex<Option<String>>,
    /// The shared progress flag between the observer tap and the recovery loop.
    pub progress_watch: Arc<ProgressWatch>,
    /// Hits forwarded on this channel run one cycle each via the forwarder task.
    pub hits_tx: tokio::sync::mpsc::UnboundedSender<(String, Option<String>)>,
}

impl QuotaRecovery {
    /// Build the coordinator and spawn its hit-forwarder: every `(segment, ip)` sent on
    /// [`QuotaRecovery::hits_sender`] runs one cycle through [`QuotaRecovery::on_quota_hit`].
    /// The task ends when all senders drop (the provider client's callback holds one).
    pub fn new(
        handle: Arc<InterruptHandle>,
        toggle: Arc<dyn DataToggle>,
        armed: Arc<QuotaBypass>,
    ) -> Arc<Self> {
        let (hits_tx, mut hits_rx) = tokio::sync::mpsc::unbounded_channel();
        let coordinator = Arc::new(Self {
            handle,
            toggle,
            armed,
            in_flight: Mutex::new(false),
            last_triggered_segment: Mutex::new(None),
            progress_watch: Arc::new(ProgressWatch::new()),
            hits_tx,
        });
        let forward = coordinator.clone();
        tokio::spawn(async move {
            while let Some((segment_key, ip)) = hits_rx.recv().await {
                forward.on_quota_hit(&segment_key, ip, |_| {}).await;
            }
        });
        coordinator
    }

    /// A sender the provider callback pushes hits into.
    pub fn hits_sender(&self) -> tokio::sync::mpsc::UnboundedSender<(String, Option<String>)> {
        self.hits_tx.clone()
    }

    /// Whether a recovery cycle is currently running.
    pub async fn in_flight(&self) -> bool {
        *self.in_flight.lock().await
    }

    /// Notify a Zen free-limit hit on `segment_key` (sha256 of the IP at hit time).
    /// Returns `Some(outcome)` when a cycle actually ran to a conclusion here; `None`
    /// when the bypass is disarmed, a cycle is already running, or this exact hit
    /// already triggered one. `progress` is called with each new agent event observed
    /// during the wait phase (the caller typically forwards progress detection into it,
    /// or polls [`Self::handle`] state — see `run_cycle`).
    pub async fn on_quota_hit(
        &self,
        segment_key: &str,
        ip_before: Option<String>,
        mut progress: impl FnMut(&AgentEvent),
    ) -> Option<RecoveryOutcome> {
        if !self.armed.is_armed() {
            return None;
        }
        {
            // One hit triggers one cycle: the same segment's retries (session rotations,
            // core backoff re-sends) must not re-fire until a cycle has completed and a
            // genuinely new hit arrives on (possibly) a fresh segment.
            let mut last = self.last_triggered_segment.lock().await;
            if last.as_deref() == Some(segment_key) {
                return None;
            }
            *last = Some(segment_key.to_string());
        }
        {
            let mut guard = self.in_flight.lock().await;
            if *guard {
                return None;
            }
            *guard = true;
        }
        let outcome = self.run_cycle(segment_key, ip_before, &mut progress).await;
        *self.in_flight.lock().await = false;
        Some(outcome)
    }

    async fn run_cycle(
        &self,
        _segment_key: &str,
        ip_before: Option<String>,
        progress: &mut impl FnMut(&AgentEvent),
    ) -> RecoveryOutcome {
        let before = match ip_before {
            Some(ip) => ip,
            None => {
                return RecoveryOutcome::ToggleFailed {
                    reason: "could not determine the current public IP before toggling".to_string(),
                }
            }
        };

        // 1) Toggle data off (0.5s) and back on; detect the new public IP.
        let after = self.toggle.toggle_and_detect_ip(DATA_OFF_MS).await;
        let after = match after {
            Some(ip) => ip,
            None => {
                return RecoveryOutcome::ToggleFailed {
                    reason: "data toggled but no public IP could be detected afterwards"
                        .to_string(),
                }
            }
        };

        // 2) Only proceed on a real IP change. Same IP = same spent bucket.
        if after == before {
            return RecoveryOutcome::IpUnchanged {
                ip_before: before,
                ip_after: after,
            };
        }

        // 3) Cancel-then-continue via the soft interrupt: it cuts the in-flight model
        //    call (nothing is mid-tool) and queues the text into the same turn, so the
        //    agent resumes with full context instead of starting over.
        let mut continues = 0u32;
        loop {
            continues += 1;
            if continues > MAX_CONTINUES {
                return RecoveryOutcome::NoProgress {
                    continues: continues - 1,
                };
            }
            // Only progress produced *after* this continue counts.
            self.progress_watch.reset();
            let outcome = self.handle.interrupt(CONTINUE_TEXT);
            match outcome {
                InterruptOutcome::Idle => {
                    // No turn is running (it already died on the limit, or finished).
                    // The interrupt handle drops the text when idle, so the wake is
                    // handed back to the caller via `progress` as a synthetic event it
                    // can turn into a fresh turn start.
                    progress(&AgentEvent::Steered {
                        text: CONTINUE_TEXT.to_string(),
                    });
                    return RecoveryOutcome::Recovered { continues };
                }
                InterruptOutcome::Streaming | InterruptOutcome::Queued => {}
            }

            // 4) Wait up to CONTINUE_INTERVAL_SECS for a real progress event. The
            //    runtime's observer tap notes every such event into `progress_watch`;
            //    if none arrives, the agent did not wake — send `continue` again.
            if self
                .progress_watch
                .waited(Duration::from_secs(CONTINUE_INTERVAL_SECS))
                .await
            {
                return RecoveryOutcome::Recovered { continues };
            }
            tracing::warn!(
                continues,
                "no agent progress within {}s of continue; sending again",
                CONTINUE_INTERVAL_SECS
            );
        }
    }
}

/// The text sent to wake the agent. Short, imperative, and clearly a continuation of the
/// same task (it lands inside the same turn via the soft interrupt).
pub const CONTINUE_TEXT: &str = "continue";

/// A one-shot progress flag: the runtime's observer tap calls [`ProgressWatch::note`]
/// for every real progress event; the recovery loop waits on it per interval.
#[derive(Debug, Default)]
pub struct ProgressWatch {
    fired: AtomicBool,
}

impl ProgressWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a progress event (called from the observer tap).
    pub fn note(&self) {
        self.fired.store(true, Ordering::SeqCst);
    }

    /// Wrap in an `Arc` for sharing with the observer tap.
    pub fn shared(self: Arc<Self>) -> Arc<Self> {
        self
    }

    /// Clear the flag (called before each continue is sent).
    pub fn reset(&self) {
        self.fired.store(false, Ordering::SeqCst);
    }

    pub fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }

    /// Wait up to `window`, polling finely so a progress event ends the wait promptly.
    /// Returns whether progress fired within the window; the flag is left set for the
    /// caller to reset before the next continue.
    pub async fn waited(&self, window: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + window;
        loop {
            if self.fired() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return self.fired();
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

/// Whether an agent event counts as the agent actually working again.
pub fn is_progress_event(event: &AgentEvent) -> bool {
    match event {
        AgentEvent::ContentDelta(text) => !text.is_empty(),
        AgentEvent::ReasoningDelta(text) => !text.is_empty(),
        AgentEvent::ToolExecuting { .. }
        | AgentEvent::ToolExecuted { .. }
        | AgentEvent::ToolOutput { .. }
        | AgentEvent::ThinkingEncrypted => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_output_counts_as_progress() {
        assert!(is_progress_event(&AgentEvent::ContentDelta("hi".into())));
        assert!(!is_progress_event(&AgentEvent::ContentDelta(String::new())));
        assert!(is_progress_event(&AgentEvent::ReasoningDelta(
            "thinking".into()
        )));
        assert!(is_progress_event(&AgentEvent::ToolExecuting {
            name: "read_file".into(),
            arguments: serde_json::json!({}),
        }));
        assert!(!is_progress_event(&AgentEvent::ContextTokensUpdated {
            tokens_used: 10,
            reset: false,
        }));
    }

    #[test]
    fn bypass_toggles() {
        let bypass = QuotaBypass::new();
        assert!(!bypass.is_armed());
        assert!(bypass.toggle());
        assert!(bypass.is_armed());
        assert!(!bypass.toggle());
    }

    struct FakeToggle {
        calls: Mutex<u32>,
        after: Option<String>,
    }

    #[async_trait::async_trait]
    impl DataToggle for FakeToggle {
        async fn toggle_and_detect_ip(&self, _off_ms: u64) -> Option<String> {
            *self.calls.lock().await += 1;
            self.after.clone()
        }
    }

    fn coordinator(after: Option<&str>) -> Arc<QuotaRecovery> {
        let armed = Arc::new(QuotaBypass::new());
        armed.toggle();
        QuotaRecovery::new(
            Arc::new(InterruptHandle::new()),
            Arc::new(FakeToggle {
                calls: Mutex::new(0),
                after: after.map(str::to_string),
            }),
            armed,
        )
    }

    /// The actual-limit rule: one hit triggers one cycle; the same segment's retries
    /// never re-fire it; the cycle only proceeds when the IP actually changed.
    #[tokio::test]
    async fn one_hit_one_cycle_and_only_on_real_ip_change() {
        let recovery = coordinator(Some("203.0.113.9"));

        let first = recovery
            .on_quota_hit("seg-a", Some("203.0.113.7".into()), |_| {})
            .await;
        assert_eq!(
            first,
            Some(RecoveryOutcome::Recovered { continues: 1 }),
            "idle agent: the wake is handed back immediately"
        );

        let retry = recovery
            .on_quota_hit("seg-a", Some("203.0.113.9".into()), |_| {})
            .await;
        assert_eq!(retry, None, "the same hit's retries must not re-fire");

        let unchanged = coordinator(Some("203.0.113.7"))
            .on_quota_hit("seg-a", Some("203.0.113.7".into()), |_| {})
            .await;
        assert_eq!(
            unchanged,
            Some(RecoveryOutcome::IpUnchanged {
                ip_before: "203.0.113.7".into(),
                ip_after: "203.0.113.7".into(),
            }),
            "same IP after the toggle: abort instead of spamming continue"
        );
    }

    #[tokio::test]
    async fn disarmed_bypass_never_cycles() {
        let recovery = QuotaRecovery::new(
            Arc::new(InterruptHandle::new()),
            Arc::new(FakeToggle {
                calls: Mutex::new(0),
                after: Some("203.0.113.9".into()),
            }),
            Arc::new(QuotaBypass::new()),
        );
        assert_eq!(
            recovery
                .on_quota_hit("seg-a", Some("203.0.113.7".into()), |_| {})
                .await,
            None
        );
    }
}
