//! State structures for the full-screen OpenCode-style TUI.
//!
//! Facade over the split slices (`composer`, `transcript`, `session`, `diff`,
//! `subagent`, `tui`, `modals`); bodies moved verbatim from the former single
//! `state.rs`, re-exported here so `state::*` paths are unchanged.

pub mod composer;
pub mod diff;
pub mod modals;
pub mod onboarding;
pub mod session;
pub mod subagent;
pub mod transcript;
pub mod tui;

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;

pub use composer::*;
pub use diff::*;
pub use modals::*;
pub use onboarding::*;
pub use session::*;
pub use subagent::*;
pub use transcript::*;
pub use tui::*;
