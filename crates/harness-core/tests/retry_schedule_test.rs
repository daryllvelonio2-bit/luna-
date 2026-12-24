//! The retry schedule for a failed model request: exactly 5 seconds, every retry.
//!
//! One fixed wait for every retryable error, whatever `Retry-After` the provider stated
//! and whatever the attempt number. A stated window can be hours long (Zen's free-limit
//! reset), and honoring it parks the turn past the point where a network reset (fresh
//! IP, fresh per-IP bucket) could land a retry on its own. The attempt limit in the turn
//! loop (not a growing wait) is what bounds the re-sends: automatic recovery when the
//! network changes underneath, a clean failure when nothing changes.

use harness_core::agent::{retry_delay_secs, retry_delay_with_jitter, RETRY_WAIT_SECS};
use harness_core::HarnessError;

/// Every retry waits exactly 5 seconds — no growth by attempt, no provider window.
#[test]
fn every_retry_waits_exactly_five_seconds() {
    assert_eq!(RETRY_WAIT_SECS, 5);
    let rate_limited = HarnessError::RateLimited {
        provider: "opencode-free".to_string(),
        retry_after_secs: Some(57_819),
    };
    let untimed = HarnessError::ProviderError {
        provider: "nvidia".to_string(),
        message: "connection reset".to_string(),
    };
    let windowless = HarnessError::RateLimited {
        provider: "nvidia".to_string(),
        retry_after_secs: None,
    };

    for error in [&rate_limited, &untimed, &windowless] {
        for attempt in 0..10 {
            assert_eq!(
                retry_delay_secs(error, attempt),
                5,
                "attempt {attempt} must wait exactly 5s"
            );
        }
    }
}

#[test]
fn retry_delay_with_jitter_never_undercuts_base_and_adds_bounded_jitter() {
    let error = HarnessError::RateLimited {
        provider: "nvidia".to_string(),
        retry_after_secs: Some(10),
    };

    for attempt in 0..4 {
        let base_secs = retry_delay_secs(&error, attempt);
        let jittered = retry_delay_with_jitter(&error, attempt);
        assert!(
            jittered.as_secs() >= base_secs,
            "jittered delay must be at least base seconds: {:?} >= {}s",
            jittered,
            base_secs
        );
        assert!(
            jittered.as_millis() <= (base_secs * 1000 + 1500) as u128,
            "jitter must be bounded: {:?} <= {}ms",
            jittered,
            base_secs * 1000 + 1500
        );
    }
}
