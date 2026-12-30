//! Zen free-limit recovery (`/opencode-free-bypass`): when the free route hits its
//! per-IP limit mid-work, toggle mobile data off/on to mint a fresh IP (and bucket),
//! verify the IP actually changed, and only then let the send path retry the
//! **original request** — no `continue` message, no soft-cancel, no new turn. The
//! attempt is awaited inline in the send loop, so nothing races the toggle.
//!
//! The trigger is deliberately narrow:
//! - It fires **once per distinct limit hit**: the moment Zen returns the free-limit
//!   error, that IP's allowance is actually spent (we never guess a call count — Zen
//!   does not publish one, and the per-IP `sent` counter in `ip_segments` is the record
//!   of what it took). Retries of the same hit do not re-fire it.
//! - It only proceeds when the public IP **actually changed** after the toggle. Same IP
//!   afterwards means the toggle did not take (data never dropped, carrier held the
//!   lease) and retrying would just re-hit the same spent bucket — so the cycle
//!   aborts and says so instead of retrying pointlessly.
//! - It only runs when armed with `/opencode-free-bypass` and a device serial is
//!   configured; toggling a phone's data is a visible side effect the user opts into.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

use tokio::sync::Mutex;

/// How long mobile data stays off during the toggle: 0.5 seconds, as specified.
pub const DATA_OFF_MS: u64 = 500;

/// What the toggle driver does, supplied by the platform layer (adb shell-out) so this
/// state machine stays testable with a fake.
#[async_trait::async_trait]
pub trait DataToggle: Send + Sync {
    /// Turn mobile data off, wait `off_ms`, then back on — and nothing more. Detecting
    /// the post-toggle IP is the recovery loop's job (it polls; see
    /// [`QuotaRecovery::recover`]), because the carrier may take seconds to hand out
    /// the new lease and a single early read would wrongly report "unchanged".
    /// Returns `Err` when the toggle could not be issued (missing adb, no device, or
    /// shell failure) so callers never advance to `STAGE_UP` on a no-op toggle.
    async fn toggle_data(&self, off_ms: u64) -> Result<(), String>;
    /// Read the current public IP now (fresh lookup, never the cache).
    async fn detect_ip(&self) -> Option<String>;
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

    /// Set the flag explicitly; returns the new state. Setup flows arm with this
    /// (not `toggle`) so a verified device always ends armed, never accidentally
    /// flipped back off by an earlier probe toggle.
    pub fn set_armed(&self, armed: bool) -> bool {
        self.armed.store(armed, Ordering::SeqCst);
        armed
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

/// Recovery stage for the footer indicator (`↓ ↑ ⏹` beside the reset count):
/// how far the last recovery cycle actually got, process-wide like the flag.
pub const STAGE_IDLE: u8 = 0;
/// Data toggle started (down).
pub const STAGE_DOWN: u8 = 1;
/// Toggle completed / public IP changed (up).
pub const STAGE_UP: u8 = 2;
/// Session hard-stopped for the `/continue` respawn (stop).
pub const STAGE_STOPPED: u8 = 3;
/// `/continue` turn respawned after the stop.
pub const STAGE_RESUMED: u8 = 4;

static RECOVERY_STAGE: AtomicU8 = AtomicU8::new(STAGE_IDLE);

/// Current recovery stage (see `STAGE_*`).
pub fn recovery_stage() -> u8 {
    RECOVERY_STAGE.load(Ordering::SeqCst)
}

/// Advance/record the recovery stage.
pub fn set_recovery_stage(stage: u8) {
    RECOVERY_STAGE.store(stage, Ordering::SeqCst);
}

/// Monotonic counter incremented once every time a bypass data toggle confirms
/// a real public IP change and increments the persistent reset count. Callers
/// compare snapshots before and after a send so the stop -> resend -> `/continue`
/// sequence triggers ONLY when the IP reset count actually changed.
static IP_RESET_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Current IP-reset generation counter.
pub fn ip_reset_generation() -> u64 {
    IP_RESET_GENERATION.load(Ordering::SeqCst)
}

/// Default seconds to scan for real model output after an IP reset before
/// stopping and resending `/continue`. Configurable via `/opencode-free-bypass`.
pub const DEFAULT_POST_RESET_TIMEOUT_SECS: u64 = 10;

static POST_RESET_TIMEOUT_SECS: AtomicU64 = AtomicU64::new(DEFAULT_POST_RESET_TIMEOUT_SECS);

/// Configured post-reset response-watch timeout in seconds (minimum 1s to avoid
/// a zero-duration spin loop).
pub fn post_reset_timeout_secs() -> u64 {
    POST_RESET_TIMEOUT_SECS.load(Ordering::SeqCst).max(1)
}

/// Update the process-wide post-reset response-watch timeout in seconds.
pub fn set_post_reset_timeout_secs(secs: u64) -> u64 {
    let clamped = secs.max(1);
    POST_RESET_TIMEOUT_SECS.store(clamped, Ordering::SeqCst);
    clamped
}

/// Process-wide active bypass ADB device serial, updated dynamically on setup,
/// config reload, or auto-discovery so already-open sessions and subagents pick
/// up device changes immediately without a restart.
static ACTIVE_DEVICE_SERIAL: std::sync::OnceLock<std::sync::RwLock<String>> =
    std::sync::OnceLock::new();

fn device_serial_cell() -> &'static std::sync::RwLock<String> {
    ACTIVE_DEVICE_SERIAL.get_or_init(|| std::sync::RwLock::new(String::new()))
}

/// Current active bypass device serial (may be empty if not yet discovered).
pub fn active_device_serial() -> String {
    device_serial_cell()
        .read()
        .map(|s| s.clone())
        .unwrap_or_default()
}

/// Update the process-wide active bypass device serial.
pub fn set_active_device_serial(serial: &str) {
    if let Ok(mut guard) = device_serial_cell().write() {
        *guard = serial.trim().to_string();
    }
}

/// Process-wide flag indicating that a `QuotaRecovery::recover` cycle (data toggle
/// and IP poll) is currently executing. Checked by the post-reset watchdog so it
/// never cancels an active data toggle mid-flight.
static RECOVERY_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Whether any `QuotaRecovery` cycle is currently running in this process.
pub fn is_recovery_in_flight() -> bool {
    RECOVERY_IN_FLIGHT.load(Ordering::SeqCst)
}

/// Record that one IP reset succeeded and incremented the persistent reset count.
pub fn note_ip_reset_changed() -> u64 {
    IP_RESET_GENERATION.fetch_add(1, Ordering::SeqCst) + 1
}

/// RAII guard that releases both per-coordinator and process-wide `in_flight`
/// flags even if the recovery future is cancelled or dropped mid-toggle.
struct InFlightGuard<'a>(&'a AtomicBool);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
        RECOVERY_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

/// One recovery cycle's outcome, reported to observers/logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// The public IP actually changed (observed the moment the poll first saw it):
    /// the send path should now re-send the original request immediately (no message
    /// is injected, no fixed wait was sat out).
    RetryNow { ip_before: String, ip_after: String },
    /// The poll window expired with the IP never changing; nothing was retried early.
    IpUnchanged { ip_before: String, ip_after: String },
    /// The toggle/detection itself failed (or the bypass was not armed on this hit).
    ToggleFailed { reason: String },
}

/// How often the recovery loop re-reads the public IP while waiting for it to change.
/// Short enough that a fresh lease is caught within a second of appearing — the retry
/// then fires immediately, with no fixed wait sat out in between.
pub const IP_POLL_INTERVAL_MS: u64 = 200;
/// How long the recovery loop polls for the IP to change before giving up on this hit
/// and falling through to the normal bounded retries. Measured carrier re-lease
/// after an off/on toggle is ~1s (and the manual toggle→wait→continue ritual
/// that works in seconds uses ~5s), so 5s is generous headroom.
pub const IP_CHANGE_WINDOW_SECS: u64 = 5;
/// Zero artificial segment cooldown: only the `in_flight` lock deduplicates
/// concurrent hits at the same instant; subsequent hits re-toggle immediately
/// with no waiting time.
pub const SEGMENT_COOLDOWN_SECS: u64 = 0;

/// The recovery coordinator: awaited inline by the send path on a free-limit hit,
/// drives at most one cycle at a time, and reports each cycle once. There is no
/// background forwarder and no injected message: the caller (the provider client's
/// send loop) awaits [`QuotaRecovery::recover`] and, on `RetryNow`, re-sends the
/// original request unchanged.
pub struct QuotaRecovery {
    toggle: Arc<dyn DataToggle>,
    armed: Arc<QuotaBypass>,
    /// A cycle is running (guards against overlapping triggers from retries).
    /// Cleared via [`InFlightGuard`] on drop so cancellation can never wedge it.
    in_flight: AtomicBool,
    /// `(segment key, when its last cycle finished)` for cooldown suppression
    /// (see [`SEGMENT_COOLDOWN_SECS`]): the same hit's immediate retries never
    /// re-fire, but a later distinct hit on the same IP does.
    last_triggered_segment: Mutex<Option<(String, std::time::Instant)>>,
    /// Suppress same-segment re-triggers for this long after a cycle finishes.
    segment_cooldown: std::time::Duration,
    /// IP-change poll window for one cycle (production: [`IP_CHANGE_WINDOW_SECS`]).
    poll_window: std::time::Duration,
}

impl QuotaRecovery {
    pub fn new(toggle: Arc<dyn DataToggle>, armed: Arc<QuotaBypass>) -> Arc<Self> {
        Arc::new(Self {
            toggle,
            armed,
            in_flight: AtomicBool::new(false),
            last_triggered_segment: Mutex::new(None),
            segment_cooldown: std::time::Duration::from_secs(SEGMENT_COOLDOWN_SECS),
            poll_window: std::time::Duration::from_secs(IP_CHANGE_WINDOW_SECS),
        })
    }

    /// Whether a recovery cycle is currently running.
    pub async fn in_flight(&self) -> bool {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// Await the recovery cycle for a Zen free-limit hit on `segment_key` (sha256 of
    /// the IP at hit time). Returns `Some(outcome)` when a cycle actually ran to a
    /// conclusion here; `None` when the bypass is disarmed, a cycle is already
    /// running, or this exact hit already triggered one. The caller awaits this
    /// inline in its send loop: on `RetryNow` it re-sends the original request at
    /// once (no injected message); on any other outcome it falls through to the
    /// normal bounded retries.
    pub async fn recover(
        &self,
        segment_key: &str,
        ip_before: Option<String>,
    ) -> Option<RecoveryOutcome> {
        if !self.armed.is_armed() {
            return None;
        }
        // In-flight first: a concurrent hit during a running cycle must not
        // record segment state (the old order poisoned the segment even
        // though this hit never ran a cycle). The drop guard ensures a
        // cancelled/dropped caller can never leave `in_flight` wedged true.
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        RECOVERY_IN_FLIGHT.store(true, Ordering::SeqCst);
        let _in_flight_guard = InFlightGuard(&self.in_flight);
        {
            // Cooldown suppression: the same hit's immediate retries (session
            // rotations, core backoff re-sends) never re-fire, but suppression
            // expires — a later distinct hit on the same IP re-triggers even
            // if the previous cycle failed. Permanent suppression (the old
            // behavior) meant one failed cycle disabled recovery for that IP
            // for the rest of the process lifetime.
            let mut last = self.last_triggered_segment.lock().await;
            if let Some((seg, finished_at)) = last.as_ref() {
                if seg == segment_key && finished_at.elapsed() < self.segment_cooldown {
                    return None;
                }
            }
            *last = Some((segment_key.to_string(), std::time::Instant::now()));
        }
        let outcome = self.run_cycle(ip_before).await;
        // Cooldown runs from cycle completion, whatever the outcome was.
        *self.last_triggered_segment.lock().await =
            Some((segment_key.to_string(), std::time::Instant::now()));
        match &outcome {
            RecoveryOutcome::RetryNow { .. } => {
                tracing::info!(
                    segment = %segment_key.chars().take(8).collect::<String>(),
                    "quota recovery: public IP changed after data toggle; re-sending original request"
                );
            }
            RecoveryOutcome::IpUnchanged { .. } => {
                tracing::warn!(
                    segment = %segment_key.chars().take(8).collect::<String>(),
                    "quota recovery: public IP unchanged after data toggle ({}s window); bypass will retry on a later hit after cooldown",
                    self.poll_window.as_secs()
                );
            }
            RecoveryOutcome::ToggleFailed { reason } => {
                tracing::warn!(
                    segment = %segment_key.chars().take(8).collect::<String>(),
                    "quota recovery: toggle cycle failed: {reason}"
                );
            }
        }
        Some(outcome)
    }

    async fn run_cycle(&self, ip_before: Option<String>) -> RecoveryOutcome {
        let before = match ip_before {
            Some(ip) => ip,
            None => {
                return RecoveryOutcome::ToggleFailed {
                    reason: "could not determine the current public IP before toggling".to_string(),
                }
            }
        };

        // 1) Toggle data off (0.5s) and back on. No settle, no single read: the carrier
        //    may take seconds to hand out the new lease, so the next step polls.
        //    If the toggle itself could not run (missing adb / unreachable phone),
        //    abort immediately without falsely advancing to `STAGE_UP`.
        set_recovery_stage(STAGE_DOWN);
        if let Err(reason) = self.toggle.toggle_data(DATA_OFF_MS).await {
            set_recovery_stage(STAGE_IDLE);
            return RecoveryOutcome::ToggleFailed { reason };
        }
        set_recovery_stage(STAGE_UP);

        // 2) Poll the public IP until it differs — the retry fires the instant it does,
        //    with no fixed wait sat out. The window bounds a dead toggle so one hit
        //    cannot park the turn forever; expiry falls through to normal retries.
        let deadline = tokio::time::Instant::now() + self.poll_window;
        let mut last_seen = before.clone();
        loop {
            match self.toggle.detect_ip().await {
                Some(ip) if ip != before => {
                    // Fresh bucket: tell the send loop to re-send the original request
                    // now. Nothing is injected — the same messages go out again.
                    return RecoveryOutcome::RetryNow {
                        ip_before: before,
                        ip_after: ip,
                    };
                }
                Some(ip) => last_seen = ip,
                None => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return RecoveryOutcome::IpUnchanged {
                    ip_before: before,
                    ip_after: last_seen,
                };
            }
            tokio::time::sleep(std::time::Duration::from_millis(IP_POLL_INTERVAL_MS)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypass_toggles() {
        let bypass = QuotaBypass::new();
        assert!(!bypass.is_armed());
        assert!(bypass.toggle());
        assert!(bypass.is_armed());
        assert!(!bypass.toggle());
    }

    #[test]
    fn bypass_set_armed_is_idempotent() {
        let bypass = QuotaBypass::new();
        assert!(bypass.set_armed(true));
        assert!(bypass.set_armed(true), "setting armed twice stays armed");
        assert!(bypass.is_armed());
        assert!(!bypass.set_armed(false));
        assert!(!bypass.set_armed(false));
    }

    /// Models the carrier lease: `detect_ip` returns `before` for the first
    /// `flip_after` polls after the toggle, then `after` (forever). `None` = never flips.
    struct FakeToggle {
        calls: Mutex<u32>,
        polls: Mutex<u32>,
        before: String,
        after: Option<String>,
        flip_after: u32,
    }

    #[async_trait::async_trait]
    impl DataToggle for FakeToggle {
        async fn toggle_data(&self, _off_ms: u64) -> Result<(), String> {
            *self.calls.lock().await += 1;
            Ok(())
        }

        async fn detect_ip(&self) -> Option<String> {
            let mut polls = self.polls.lock().await;
            *polls += 1;
            match &self.after {
                Some(after) if *polls > self.flip_after => Some(after.clone()),
                _ => Some(self.before.clone()),
            }
        }
    }

    fn fake(after: Option<&str>, flip_after: u32) -> Arc<FakeToggle> {
        Arc::new(FakeToggle {
            calls: Mutex::new(0),
            polls: Mutex::new(0),
            before: "203.0.113.7".to_string(),
            after: after.map(str::to_string),
            flip_after,
        })
    }

    fn coordinator(after: Option<&str>) -> Arc<QuotaRecovery> {
        coordinator_with(fake(after, 0))
    }

    fn coordinator_with(toggle: Arc<FakeToggle>) -> Arc<QuotaRecovery> {
        let armed = Arc::new(QuotaBypass::new());
        armed.toggle();
        let mut recovery = QuotaRecovery::new(toggle, armed);
        // Tests: no cooldown wait, and a 3s poll window (enough polls for the
        // late-lease fake, far short of nothing in particular).
        let r = Arc::get_mut(&mut recovery).expect("freshly built coordinator is unique");
        r.segment_cooldown = std::time::Duration::ZERO;
        r.poll_window = std::time::Duration::from_secs(3);
        recovery
    }

    /// Explicit cooldown (used only by the cooldown test) with a short poll window.
    fn coordinator_with_cooldown(
        toggle: Arc<FakeToggle>,
        cooldown: std::time::Duration,
    ) -> Arc<QuotaRecovery> {
        let armed = Arc::new(QuotaBypass::new());
        armed.toggle();
        let mut recovery = QuotaRecovery::new(toggle, armed);
        let r = Arc::get_mut(&mut recovery).expect("freshly built coordinator is unique");
        r.segment_cooldown = cooldown;
        r.poll_window = std::time::Duration::from_secs(3);
        recovery
    }

    /// The actual-limit rule: one hit triggers one cycle; when a cooldown is configured
    /// the same segment's immediate retries never re-fire it; the cycle only proceeds
    /// when the IP actually changed, and then the caller re-sends the original request.
    #[tokio::test]
    async fn one_hit_one_cycle_and_only_on_real_ip_change() {
        let recovery = coordinator_with_cooldown(
            fake(Some("203.0.113.9"), 0),
            std::time::Duration::from_secs(5),
        );

        let first = recovery.recover("seg-a", Some("203.0.113.7".into())).await;
        assert_eq!(
            first,
            Some(RecoveryOutcome::RetryNow {
                ip_before: "203.0.113.7".into(),
                ip_after: "203.0.113.9".into(),
            }),
            "changed IP: re-send the original request now"
        );

        let retry = recovery.recover("seg-a", Some("203.0.113.9".into())).await;
        assert_eq!(retry, None, "the same hit's retries must not re-fire");

        let unchanged = coordinator(Some("203.0.113.7"))
            .recover("seg-a", Some("203.0.113.7".into()))
            .await;
        assert_eq!(
            unchanged,
            Some(RecoveryOutcome::IpUnchanged {
                ip_before: "203.0.113.7".into(),
                ip_after: "203.0.113.7".into(),
            }),
            "same IP after the toggle: abort instead of retrying pointlessly"
        );
    }

    /// Regression: a FAILED cycle must not poison the segment forever. The old
    /// permanent per-segment block meant one IpUnchanged cycle (slow carrier,
    /// transient adb/IP hiccup) silently disabled recovery for every later
    /// hit on that IP — the ledger showed segments with 16 quota hits and no
    /// further toggles. With cooldown semantics (zero here), the next hit on
    /// the same segment re-fires the toggle.
    #[tokio::test]
    async fn failed_cycle_does_not_poison_segment() {
        let toggle = fake(None, 0);
        let recovery = coordinator_with(toggle.clone());

        let first = recovery.recover("seg-a", Some("203.0.113.7".into())).await;
        assert_eq!(
            first,
            Some(RecoveryOutcome::IpUnchanged {
                ip_before: "203.0.113.7".into(),
                ip_after: "203.0.113.7".into(),
            })
        );
        let second = recovery.recover("seg-a", Some("203.0.113.7".into())).await;
        assert_eq!(
            second,
            Some(RecoveryOutcome::IpUnchanged {
                ip_before: "203.0.113.7".into(),
                ip_after: "203.0.113.7".into(),
            }),
            "a later hit on the same segment must re-fire after a failed cycle"
        );
        assert_eq!(
            *toggle.calls.lock().await,
            2,
            "both hits toggled data (no permanent poisoning)"
        );
    }

    /// The lease arriving late (carrier takes a few polls) still recovers: the loop
    /// polls instead of reading once, so an early "unchanged" read never aborts it.
    #[tokio::test]
    async fn late_ip_change_is_caught_by_polling() {
        let toggle = fake(Some("203.0.113.9"), 3);
        let recovery = coordinator_with(toggle.clone());
        let outcome = recovery.recover("seg-a", Some("203.0.113.7".into())).await;
        assert_eq!(
            outcome,
            Some(RecoveryOutcome::RetryNow {
                ip_before: "203.0.113.7".into(),
                ip_after: "203.0.113.9".into(),
            })
        );
        assert_eq!(*toggle.calls.lock().await, 1, "exactly one toggle");
        assert!(
            *toggle.polls.lock().await > 3,
            "polled past the flip point: {}",
            *toggle.polls.lock().await
        );
    }

    #[tokio::test]
    async fn disarmed_bypass_never_cycles() {
        let recovery =
            QuotaRecovery::new(fake(Some("203.0.113.9"), 0), Arc::new(QuotaBypass::new()));
        assert_eq!(
            recovery.recover("seg-a", Some("203.0.113.7".into())).await,
            None
        );
    }

    /// Regression: cancelling/dropping a running `recover()` future mid-toggle
    /// must release `in_flight` immediately via its drop guard so later quota
    /// hits are not permanently locked out.
    #[tokio::test]
    async fn cancelled_recover_releases_in_flight() {
        struct SlowToggle;
        #[async_trait::async_trait]
        impl DataToggle for SlowToggle {
            async fn toggle_data(&self, _off_ms: u64) -> Result<(), String> {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                Ok(())
            }
            async fn detect_ip(&self) -> Option<String> {
                Some("203.0.113.9".to_string())
            }
        }

        let armed = Arc::new(QuotaBypass::new());
        armed.set_armed(true);
        let recovery = QuotaRecovery::new(Arc::new(SlowToggle), armed);

        let res = tokio::time::timeout(
            std::time::Duration::from_millis(25),
            recovery.recover("seg-a", Some("203.0.113.7".into())),
        )
        .await;
        assert!(res.is_err(), "recover should time out during SlowToggle");
        assert!(
            !recovery.in_flight().await,
            "dropping recover() must clear in_flight immediately"
        );
    }

    #[test]
    fn ip_reset_generation_is_monotonic() {
        let before = ip_reset_generation();
        let next = note_ip_reset_changed();
        assert!(next > before);
        assert_eq!(ip_reset_generation(), next);
    }

    #[tokio::test]
    async fn toggle_failure_aborts_without_advancing_to_stage_up() {
        struct FailingToggle;
        #[async_trait::async_trait]
        impl DataToggle for FailingToggle {
            async fn toggle_data(&self, _off_ms: u64) -> Result<(), String> {
                Err("no reachable adb device found".to_string())
            }
            async fn detect_ip(&self) -> Option<String> {
                panic!("must not poll IP when toggle_data failed");
            }
        }

        set_recovery_stage(STAGE_IDLE);
        let armed = Arc::new(QuotaBypass::new());
        armed.set_armed(true);
        let recovery = QuotaRecovery::new(Arc::new(FailingToggle), armed);
        let outcome = recovery
            .recover("seg-fail", Some("203.0.113.7".into()))
            .await;
        assert_eq!(
            outcome,
            Some(RecoveryOutcome::ToggleFailed {
                reason: "no reachable adb device found".to_string(),
            })
        );
        assert_eq!(
            recovery_stage(),
            STAGE_IDLE,
            "failed toggle must not leave STAGE_DOWN or STAGE_UP lit"
        );
    }
}
