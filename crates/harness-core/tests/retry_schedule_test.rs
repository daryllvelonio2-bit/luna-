//! The retry schedule for a failed model request: fixed waits of 5s, 10s, 15s, then 20s.
//!
//! One schedule for every retryable error, whatever `Retry-After` the provider stated. A
//! stated window can be hours long (Zen's free-limit reset), and honoring it parks the turn
//! past the point where a network reset (fresh IP, fresh per-IP bucket) could land a retry
//! on its own. The 50s total window plus the attempt limit in the turn loop bound the
//! re-sends: automatic recovery when the network changes underneath, a clean failure
//! within a minute when nothing changes.

use harness_core::agent::{retry_delay_secs, retry_delay_with_jitter};
use harness_core::HarnessError;

/// Every retryable error waits out the same fixed schedule, by attempt.
#[test]
fn retry_waits_follow_the_fixed_schedule() {
    let rate_limited = HarnessError::RateLimited {
        provider: "opencode-free".to_string(),
        retry_after_secs: Some(30),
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
        assert_eq!(retry_delay_secs(error, 0), 5);
        assert_eq!(retry_delay_secs(error, 1), 10);
        assert_eq!(retry_delay_secs(error, 2), 15);
        assert_eq!(retry_delay_secs(error, 3), 20);
    }
}

/// A stated window of hours does not extend the schedule: the waits stay 5/10/15/20.
#[test]
fn an_hours_long_window_does_not_extend_the_schedule() {
    let error = HarnessError::RateLimited {
        provider: "opencode-free".to_string(),
        retry_after_secs: Some(57_819),
    };

    assert_eq!(retry_delay_secs(&error, 0), 5);
    assert_eq!(retry_delay_secs(&error, 1), 10);
    assert_eq!(retry_delay_secs(&error, 2), 15);
    assert_eq!(retry_delay_secs(&error, 3), 20);
}

/// Past the end of the schedule the last wait repeats (the turn loop's own limit stops
/// well before this; the schedule function itself stays total).
#[test]
fn waits_past_the_schedule_repeat_the_last_wait() {
    let error = HarnessError::RateLimited {
        provider: "nvidia".to_string(),
        retry_after_secs: None,
    };

    assert_eq!(retry_delay_secs(&error, 4), 20);
    assert_eq!(retry_delay_secs(&error, 9), 20);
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
