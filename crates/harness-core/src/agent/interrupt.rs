//! Taking a message while the model is still speaking.
//!
//! A provider fixes the model's context when the request is sent; there is no protocol for adding
//! a line mid-stream. The only way to deliver one *now* is to stop the request and ask again with
//! the message appended. This handle does exactly that much and no more: it stops the model call,
//! keeps everything produced before the cut, and lets [`super::Agent::run_turn`] continue the same
//! turn with the new message.
//!
//! It is deliberately separate from the turn's [`tokio_util::sync::CancellationToken`]:
//!
//! - a **hard** cancel (Ctrl+C, Esc, `/interrupt`) still stops the whole turn, tools included;
//! - a **soft** interrupt stops one model call and nothing else. A tool that is already running is
//!   left to finish; the message waits for the next model call instead.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use tokio_util::sync::CancellationToken;

/// How a submitted message met the running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptOutcome {
    /// A model call was streaming; it was stopped so the message can go out now.
    Streaming,
    /// The turn is running but no model call is in flight (a tool batch is). The message waits for
    /// the next model call; the tool finishes undisturbed.
    Queued,
    /// No turn is running. The caller should start one instead.
    Idle,
}

/// The soft-interrupt channel shared by the agent and whoever is typing at it.
///
/// Pending messages are kept outside the turn's own state so that a message can be handed over
/// without taking the agent's lock — taking it would block until the running turn released it,
/// which is the delay this exists to remove.
#[derive(Debug, Default)]
pub struct InterruptHandle {
    pending: Mutex<VecDeque<String>>,
    /// The token of the model call currently streaming, if any. Present only between
    /// [`InterruptHandle::begin_call`] and the end of that call.
    call: Mutex<Option<CancellationToken>>,
    turn_active: AtomicBool,
}

impl InterruptHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hand over a message, stopping the model call that is streaming if there is one.
    ///
    /// The text is queued before the call is cancelled, so the turn loop cannot wake up, drain an
    /// empty queue and go back to waiting.
    pub fn interrupt(&self, text: &str) -> InterruptOutcome {
        let trimmed = text.trim();
        if trimmed.is_empty() || !self.turn_active.load(Ordering::SeqCst) {
            return InterruptOutcome::Idle;
        }
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(trimmed.to_string());
        let token = self.call.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match token {
            Some(token) => {
                token.cancel();
                InterruptOutcome::Streaming
            }
            None => InterruptOutcome::Queued,
        }
    }

    /// Messages deposited by [`InterruptHandle::interrupt`] that the turn has not taken yet.
    pub fn drain(&self) -> Vec<String> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }

    /// Remove one pending message by exact text (the held-message right-click
    /// menu owns it now). Returns whether it was present. Only the first
    /// match goes: identical duplicates stay held.
    pub fn remove_pending(&self, text: &str) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        match pending.iter().position(|m| m == text) {
            Some(pos) => {
                pending.remove(pos);
                true
            }
            None => false,
        }
    }

    /// Whether a message with this exact text is still pending.
    pub fn pending_contains(&self, text: &str) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|m| m == text)
    }

    /// Re-deposit a message at the front of the pending queue (the held
    /// Edit flow restores it while the composer-draft confirm is open).
    pub fn push_pending(&self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_front(trimmed.to_string());
    }

    /// Cut the model call that is streaming without handing over a message.
    ///
    /// A hard stop (Esc, the web `/interrupt` endpoint) wants the in-flight call cut without
    /// planting a placeholder line in the queue the turn loop drains: the turn's own cancel
    /// token already stops everything, and anything left in `pending` belongs to the caller
    /// (see [`InterruptHandle::take_leftover`]), not to the dead turn. Returns whether a call
    /// was in flight.
    pub fn cancel_call(&self) -> bool {
        let token = self.call.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match token {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// Take whatever arrived just as the turn was ending.
    ///
    /// The turn loop drains before it returns, but a message can land in the sliver between that
    /// drain and the guard below clearing the active flag. The caller owns the queue then: it can
    /// start the next turn with the text rather than losing it or folding it into the turn that
    /// already answered.
    pub fn take_leftover(&self) -> Vec<String> {
        self.drain()
    }

    pub fn turn_active(&self) -> bool {
        self.turn_active.load(Ordering::SeqCst)
    }

    /// Mark a turn as running until the returned guard is dropped.
    pub(super) fn begin_turn(&self) -> TurnGuard<'_> {
        // Anything left from an earlier turn belongs to that turn's caller, not this one.
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.call.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.turn_active.store(true, Ordering::SeqCst);
        TurnGuard { handle: self }
    }

    /// Publish the token of the model call that is about to stream, until the guard is dropped.
    ///
    /// A message arriving between calls finds no token and is simply queued, which is how a tool
    /// batch is allowed to finish.
    pub(super) fn begin_call(&self) -> CallGuard<'_> {
        let token = CancellationToken::new();
        *self.call.lock().unwrap_or_else(|e| e.into_inner()) = Some(token.clone());
        CallGuard {
            handle: self,
            token,
        }
    }
}

/// Keeps [`InterruptHandle::turn_active`] honest however the turn ends, including a panic.
pub(super) struct TurnGuard<'a> {
    handle: &'a InterruptHandle,
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        *self.handle.call.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.handle.turn_active.store(false, Ordering::SeqCst);
    }
}

/// Holds the token of one model call. Dropping it takes the call out of the interrupt path.
pub(super) struct CallGuard<'a> {
    handle: &'a InterruptHandle,
    token: CancellationToken,
}

impl CallGuard<'_> {
    pub(super) fn token(&self) -> CancellationToken {
        self.token.clone()
    }
}

impl Drop for CallGuard<'_> {
    fn drop(&mut self) {
        *self.handle.call.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line handed over while a turn runs must survive a hard cancel: the turn ends without
    /// draining, and the caller — not the next turn — owns the message. `begin_turn` clears the
    /// channel only when a *new* turn starts, so taking the leftover is the only way to keep it.
    #[test]
    fn a_hard_cancel_leaves_the_held_line_for_the_caller() {
        let handle = InterruptHandle::new();
        let turn = handle.begin_turn();
        assert_eq!(handle.interrupt("keep this"), InterruptOutcome::Queued);

        // The shape of a hard cancel: the turn returns without the loop's drain.
        drop(turn);

        assert_eq!(
            handle.take_leftover(),
            vec!["keep this".to_string()],
            "a cancelled turn must not swallow the line the user typed"
        );
        assert!(handle.take_leftover().is_empty(), "taking is a move");
    }

    /// A hard stop cuts the streaming call without queueing a placeholder line: the web
    /// `/interrupt` endpoint used to push `"stop"` through [`InterruptHandle::interrupt`],
    /// which planted a line the dead turn never drained and the next `begin_turn` had to
    /// swallow — and which leaked into the requeued turn once a cancel preserved held
    /// messages.
    /// A soft interrupt (redirect) cuts only the in-flight model call. The
    /// turn stays active so its next round can drain and answer the message —
    /// unlike a hard turn cancel, which drops the turn guard and emits
    /// `TurnFailed`.
    #[test]
    fn a_soft_interrupt_keeps_the_turn_active_for_the_redirect() {
        let handle = InterruptHandle::new();
        let turn = handle.begin_turn();
        let call = handle.begin_call();
        let call_token = call.token();

        assert_eq!(handle.interrupt("steer next"), InterruptOutcome::Streaming);
        assert!(call_token.is_cancelled(), "the streaming call is cut");
        assert!(handle.turn_active(), "the turn itself stays active");

        drop(call);
        assert_eq!(handle.drain(), vec!["steer next".to_string()]);
        assert!(handle.turn_active(), "the next round runs inside this turn");
        drop(turn);
        assert!(!handle.turn_active());
    }

    #[test]
    fn cancel_call_cuts_the_call_without_queueing_a_line() {
        let handle = InterruptHandle::new();
        let turn = handle.begin_turn();
        assert!(!handle.cancel_call(), "no call in flight: nothing to cut");
        let call = handle.begin_call();
        assert!(handle.cancel_call(), "a streaming call is cut");
        drop(call);
        drop(turn);
        assert!(
            handle.take_leftover().is_empty(),
            "a hard stop must not plant a placeholder message"
        );
    }

    #[test]
    fn held_message_can_be_removed_and_restored_by_text() {
        let handle = InterruptHandle::new();
        let _turn = handle.begin_turn();
        assert_eq!(handle.interrupt("hold this"), InterruptOutcome::Queued);
        assert!(handle.pending_contains("hold this"));
        assert!(handle.remove_pending("hold this"), "held copy taken out");
        assert!(
            !handle.remove_pending("hold this"),
            "second take finds nothing"
        );
        assert!(!handle.pending_contains("hold this"));
        handle.push_pending("hold this");
        assert!(
            handle.pending_contains("hold this"),
            "restored for the confirm"
        );
        assert_eq!(handle.drain(), vec!["hold this".to_string()]);
    }
}
