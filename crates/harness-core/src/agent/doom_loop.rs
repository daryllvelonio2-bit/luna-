//! Progress-based doom-loop detector for the agent turn loop.
//!
//! Tracks `(tool_name, canonical_args, result_hash)` across a sliding window of
//! recent rounds. When a round repeats already-seen calls with identical outputs
//! (no new information gained), it intervenes in two steps:
//! 1. Nudge: inject a system note naming the repeated call(s).
//! 2. Hard stop: abort the turn with [`HarnessError::DoomLoopDetected`] if the
//!    model keeps repeating after the nudge.

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

use super::TurnToolCall;

/// Sliding window depth in rounds: catches both immediate `A -> A -> A` repeats
/// and oscillating `A -> B -> A -> B` cycles without penalizing earlier unrelated work.
const WINDOW_ROUNDS: usize = 16;

/// Number of consecutive no-progress rounds before Strike 1 (the system nudge).
const NUDGE_AFTER_STREAK: usize = 2;

/// Number of consecutive no-progress rounds before Strike 2 (hard stop).
const STOP_AFTER_STREAK: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CallFingerprint {
    tool_name: String,
    args_hash: u64,
    result_hash: u64,
}

#[derive(Debug)]
pub(super) enum LoopVerdict {
    /// Progress observed (new call or changed output).
    Ok,
    /// Strike 1: repeated calls with identical outputs; nudge the model once.
    Nudge(String),
    /// Strike 2: model repeated again after the nudge; halt the turn.
    Stop { repeats: usize, calls: String },
}

/// Sliding-window detector for no-progress tool-call loops within a single turn.
#[derive(Debug, Default)]
pub(super) struct DoomLoopDetector {
    window: VecDeque<Vec<CallFingerprint>>,
    no_progress_streak: usize,
    nudged: bool,
}

impl DoomLoopDetector {
    pub(super) fn observe_round(&mut self, round_calls: &[TurnToolCall]) -> LoopVerdict {
        // `sleep` in persistent Work mode is intentional waiting, not a loop;
        // failing/denied calls are already bounded by `track_tool_failure`
        // (`max_consecutive_failures`).
        let relevant: Vec<&TurnToolCall> = round_calls
            .iter()
            .filter(|call| call.name != "sleep" && !call.is_error && !call.denied)
            .collect();
        if relevant.is_empty() {
            return LoopVerdict::Ok;
        }

        let fps: Vec<CallFingerprint> = relevant
            .iter()
            .map(|call| CallFingerprint {
                tool_name: call.name.clone(),
                args_hash: canonical_json_hash(&call.arguments),
                result_hash: hash_result(call),
            })
            .collect();

        // A round made zero progress if EVERY call in it already appeared in the
        // sliding window with the exact same arguments AND identical output.
        let all_seen = fps.iter().all(|fp| {
            self.window
                .iter()
                .any(|past_round| past_round.iter().any(|past| past == fp))
        });

        self.window.push_back(fps);
        while self.window.len() > WINDOW_ROUNDS {
            self.window.pop_front();
        }

        if !all_seen {
            self.no_progress_streak = 0;
            self.nudged = false;
            return LoopVerdict::Ok;
        }

        self.no_progress_streak += 1;
        let summary = summarize_calls(&relevant);

        if self.nudged && self.no_progress_streak >= STOP_AFTER_STREAK {
            return LoopVerdict::Stop {
                repeats: self.no_progress_streak,
                calls: summary,
            };
        }

        if !self.nudged && self.no_progress_streak >= NUDGE_AFTER_STREAK {
            self.nudged = true;
            return LoopVerdict::Nudge(summary);
        }

        LoopVerdict::Ok
    }
}

fn hash_result(call: &TurnToolCall) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    call.is_error.hash(&mut hasher);
    call.denied.hash(&mut hasher);
    call.output.hash(&mut hasher);
    hasher.finish()
}

/// Hash a `serde_json::Value` canonically (object keys sorted) so equivalent
/// JSON arguments always produce the same hash regardless of key order.
fn canonical_json_hash(value: &serde_json::Value) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hash_value(value, &mut hasher);
    hasher.finish()
}

fn hash_value<H: Hasher>(value: &serde_json::Value, hasher: &mut H) {
    match value {
        serde_json::Value::Null => 0u8.hash(hasher),
        serde_json::Value::Bool(b) => {
            1u8.hash(hasher);
            b.hash(hasher);
        }
        serde_json::Value::Number(n) => {
            2u8.hash(hasher);
            n.to_string().hash(hasher);
        }
        serde_json::Value::String(s) => {
            3u8.hash(hasher);
            s.hash(hasher);
        }
        serde_json::Value::Array(items) => {
            4u8.hash(hasher);
            items.len().hash(hasher);
            for item in items {
                hash_value(item, hasher);
            }
        }
        serde_json::Value::Object(map) => {
            5u8.hash(hasher);
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            entries.len().hash(hasher);
            for (k, v) in entries {
                k.hash(hasher);
                hash_value(v, hasher);
            }
        }
    }
}

fn summarize_calls(calls: &[&TurnToolCall]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(calls.len().min(4));
    for call in calls.iter().take(4) {
        let arg_preview = match call
            .arguments
            .get("command")
            .or_else(|| call.arguments.get("path"))
            .and_then(|v| v.as_str())
        {
            Some(s) => s.to_string(),
            None => call.arguments.to_string(),
        };
        let clipped: String = arg_preview.chars().take(60).collect();
        let suffix = if arg_preview.chars().count() > 60 {
            "…"
        } else {
            ""
        };
        parts.push(format!("{}({}{})", call.name, clipped, suffix));
    }
    if calls.len() > 4 {
        parts.push(format!("+{} more", calls.len() - 4));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, args: serde_json::Value, output: &str) -> TurnToolCall {
        TurnToolCall {
            name: name.to_string(),
            arguments: args,
            output: output.to_string(),
            is_error: false,
            denied: false,
        }
    }

    #[test]
    fn catches_immediate_repeat_nudge_then_stop() {
        let mut d = DoomLoopDetector::default();
        let a = call("terminal", json!({"command": "grep foo"}), "match 1");

        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Ok
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Ok
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Nudge(_)
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Stop { repeats: 3, .. }
        ));
    }

    #[test]
    fn catches_oscillating_ab_cycle() {
        let mut d = DoomLoopDetector::default();
        let a = call("terminal", json!({"command": "sed 1,50p f"}), "part 1");
        let b = call("terminal", json!({"command": "sed 51,100p f"}), "part 2");

        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Ok
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&b)),
            LoopVerdict::Ok
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Ok
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&b)),
            LoopVerdict::Nudge(_)
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Stop { .. }
        ));
    }

    #[test]
    fn allows_polling_when_output_changes() {
        let mut d = DoomLoopDetector::default();
        for i in 0..10 {
            let c = call(
                "terminal",
                json!({"command": "git status"}),
                &format!("step {i}"),
            );
            assert!(matches!(d.observe_round(&[c]), LoopVerdict::Ok));
        }
    }

    #[test]
    fn resets_streak_when_model_recovers_after_nudge() {
        let mut d = DoomLoopDetector::default();
        let a = call("read_file", json!({"path": "a.rs"}), "same");
        let b = call("patch", json!({"path": "a.rs"}), "patched");

        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Ok
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Ok
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Nudge(_)
        ));
        // Model changes approach after nudge -> streak resets.
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&b)),
            LoopVerdict::Ok
        ));
        assert!(matches!(
            d.observe_round(std::slice::from_ref(&a)),
            LoopVerdict::Ok
        ));
    }

    #[test]
    fn canonical_json_hash_ignores_object_key_order() {
        let v1 = json!({"a": 1, "b": {"x": 2, "y": 3}});
        let v2 = json!({"b": {"y": 3, "x": 2}, "a": 1});
        assert_eq!(canonical_json_hash(&v1), canonical_json_hash(&v2));
    }
}
