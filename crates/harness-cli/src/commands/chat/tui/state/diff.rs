//! state::diff — Diff/todo animation slice: diff counters, roll numbers, and FNV fingerprint helpers.
//!
//! Moved verbatim from `state.rs`; re-exported by the `state` facade.

use std::collections::{HashMap, HashSet};

/// Diff tracker comparing successive `TodoSnapshot` values for one session.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Default)]
pub struct TodoDiffState {
    pub session_id: String,
    pub last_snapshot: Option<harness_core::tools::todo::TodoSnapshot>,
    /// IDs added or modified (status or text changed) in the most recent update.
    pub changed_ids: HashSet<u64>,
    /// Previous status for items whose status changed in the most recent update.
    pub previous_statuses: HashMap<u64, harness_core::tools::todo::TodoStatus>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl TodoDiffState {
    /// Fold the latest snapshot for `session_id` into the diff state.
    pub fn update(
        &mut self,
        session_id: &str,
        snapshot: Option<&harness_core::tools::todo::TodoSnapshot>,
    ) {
        if self.session_id != session_id {
            self.session_id = session_id.to_string();
            self.last_snapshot = snapshot.cloned();
            self.changed_ids.clear();
            self.previous_statuses.clear();
            return;
        }
        let Some(curr) = snapshot else {
            self.last_snapshot = None;
            self.changed_ids.clear();
            self.previous_statuses.clear();
            return;
        };
        if self.last_snapshot.as_ref() == Some(curr) {
            return;
        }
        let mut next_changed = HashSet::new();
        let mut next_prev_statuses = HashMap::new();
        let prev_by_id: HashMap<u64, &harness_core::tools::todo::TodoItem> = self
            .last_snapshot
            .as_ref()
            .map(|prev| prev.items.iter().map(|it| (it.id, it)).collect())
            .unwrap_or_default();
        for item in &curr.items {
            match prev_by_id.get(&item.id) {
                None => {
                    next_changed.insert(item.id);
                }
                Some(prev) => {
                    let status_changed = prev.status != item.status;
                    let text_changed = prev.text != item.text;
                    if status_changed || text_changed {
                        next_changed.insert(item.id);
                        if status_changed {
                            next_prev_statuses.insert(item.id, prev.status);
                        }
                    }
                }
            }
        }
        self.changed_ids = next_changed;
        self.previous_statuses = next_prev_statuses;
        self.last_snapshot = Some(curr.clone());
    }
}

/// How long a changed digit takes to roll to its new value.
pub(crate) const DIFF_ROLL_MS: f64 = 640.0;

/// FNV-1a offset basis shared by the render-cache fingerprints below.
pub(crate) const FNV_SEED: u64 = 0xcbf2_9ce4_8422_2325;

/// Mix one word into an FNV-style fingerprint hash (shared by the settled
/// diff counter here and the active-item cache in `render::cards`).
pub(crate) fn fnv_mix(h: &mut u64, v: u64) {
    *h ^= v.wrapping_add(0x9e37_79b9_7f4a_7c15);
    *h = h.wrapping_mul(0x100_0000_01b3);
}

/// Mix a string's bytes (plus a separator word) into a fingerprint hash.
pub(crate) fn fnv_str(h: &mut u64, s: &str) {
    for b in s.as_bytes() {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x100_0000_01b3);
    }
    fnv_mix(h, 0xff);
}

/// Render an odometer roll from `from` to `to` at `progress`.
///
/// Digits that change cycle through the values between them: `300 → 305` steps the trailing
/// `0` up through `1, 2, 3, 4` before landing on `5`, and `direction = -1` rolls a deletion
/// counter downward. The result is right-aligned to the target's width, so the row keeps its
/// footprint while the number grows instead of shifting sideways.
pub(crate) fn roll_number(from: usize, to: usize, progress: f32, direction: i8) -> String {
    let start = from.to_string();
    let target = to.to_string();
    let width = start.len().max(target.len());
    let t = progress.clamp(0.0, 1.0);
    let left = format!("{start:>width$}");
    let right = format!("{target:>width$}");
    let mut out = String::with_capacity(width);
    for (a, b) in left.chars().zip(right.chars()) {
        if a == b {
            out.push(b);
            continue;
        }
        let (Some(a_digit), Some(b_digit)) = (a.to_digit(10), b.to_digit(10)) else {
            // The number got longer: the new leading digit rides in with the carry.
            out.push(if t > 0.0 { b } else { a });
            continue;
        };
        let (distance, step_dir) = if direction < 0 {
            ((a_digit + 10 - b_digit) % 10, -1i32)
        } else {
            ((b_digit + 10 - a_digit) % 10, 1i32)
        };
        if distance == 0 {
            out.push(b);
            continue;
        }
        let step = ((t * distance as f32).floor() as i32).min(distance as i32);
        let digit = (a_digit as i32 + step_dir * step).rem_euclid(10) as u32;
        out.push(char::from_digit(digit, 10).unwrap_or(b));
    }
    out
}
