//! The session a tool call belongs to.
//!
//! A tool call carries no session argument, but the work it starts has to be reported to the
//! session that started it: a background job or a delegated child that finishes in another
//! session wakes the wrong conversation and writes the wrong transcript. The turn's session
//! rides in a task-local so a tool can read it without a new argument on every tool signature,
//! together with the channels a tool may publish on without holding the agent:
//!
//! * the parent session's steer queue — a delegated child that finishes elsewhere pushes its
//!   completion notice there, so the notice reaches the session that asked for the work;
//! * the turn's [`crate::agent::AgentObserver`] — a tool that must speak to the user mid-turn
//!   (persistent `send_message`) emits through it, so the report renders in the session that
//!   started the turn even when the user has switched tabs since.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex};

use crate::agent::AgentObserver;
use crate::work::PersistentControls;

tokio::task_local! {
    static SESSION: SessionScope;
}

/// What a turn hands to the tools it runs.
#[derive(Clone)]
pub struct SessionScope {
    pub session_id: String,
    /// The queue the parent session receives out-of-band messages on. A delegated child
    /// pushes its completion notice here, so the notice reaches the session that asked for
    /// the work even when the user has since switched to another tab.
    pub steer_queue: Option<Arc<Mutex<VecDeque<String>>>>,
    /// The turn's observer, when the agent has one. Tools that talk to the user
    /// mid-turn (persistent `send_message`) emit [`crate::agent::AgentEvent`]s
    /// through it; `None` on surfaces that run turns without a live observer.
    pub observer: Option<AgentObserver>,
    /// The persistent Work controls armed for this turn, when one is running.
    /// Tools that only make sense inside a persistent turn (`send_message`)
    /// read their armed state here instead of holding agent state — the same
    /// task-local pattern as the session id above.
    pub persistent: Option<PersistentControls>,
}

/// Run `future` as part of `session_id` (no observer channel).
pub async fn scope<F>(
    session_id: impl Into<String>,
    steer_queue: Option<Arc<Mutex<VecDeque<String>>>>,
    future: F,
) -> F::Output
where
    F: Future,
{
    scope_with_channels(session_id, steer_queue, None, None, future).await
}

/// Run `future` as part of `session_id`, publishing tool events on `observer`.
pub async fn scope_with_observer<F>(
    session_id: impl Into<String>,
    steer_queue: Option<Arc<Mutex<VecDeque<String>>>>,
    observer: Option<AgentObserver>,
    future: F,
) -> F::Output
where
    F: Future,
{
    scope_with_channels(session_id, steer_queue, observer, None, future).await
}

/// Run `future` as part of `session_id` with its event observer and its
/// persistent Work controls (either may be `None`).
pub async fn scope_with_channels<F>(
    session_id: impl Into<String>,
    steer_queue: Option<Arc<Mutex<VecDeque<String>>>>,
    observer: Option<AgentObserver>,
    persistent: Option<PersistentControls>,
    future: F,
) -> F::Output
where
    F: Future,
{
    SESSION
        .scope(
            SessionScope {
                session_id: session_id.into(),
                steer_queue,
                observer,
                persistent,
            },
            future,
        )
        .await
}

/// The session of the task running now, if it was scoped to one.
pub fn current() -> Option<String> {
    SESSION.try_with(|scope| scope.session_id.clone()).ok()
}

/// The steer queue of the session running now, if it was scoped to one.
pub fn current_steer_queue() -> Option<Arc<Mutex<VecDeque<String>>>> {
    SESSION
        .try_with(|scope| scope.steer_queue.clone())
        .ok()
        .flatten()
}

/// The observer of the turn running now, if it was scoped to one. Tools use
/// this to speak to the user without ending the turn (persistent reports).
pub fn current_observer() -> Option<AgentObserver> {
    SESSION
        .try_with(|scope| scope.observer.clone())
        .ok()
        .flatten()
}

/// The persistent Work controls armed for the turn running now, if any.
/// Tools that only make sense inside a persistent turn read their armed
/// state here (`send_message` refuses when no run is armed).
pub fn current_persistent() -> Option<PersistentControls> {
    SESSION
        .try_with(|scope| scope.persistent.clone())
        .ok()
        .flatten()
}
