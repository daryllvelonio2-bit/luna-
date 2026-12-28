//! Session actions, slash-command execution, turn lifecycle, and tab management for the TUI.

use std::io;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

use harness_core::{
    ApprovalRequest, CompactionSetup, CompletionOptions, HarnessError, MemoryEngine, Message,
    ModelProvider, ReasoningEffort, SessionStore, TurnOutcome,
};
use harness_providers::{GenericProviderClient, RotationStrategy};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use super::super::commands::{
    apply_auto_compact_values, apply_dir_choice, command_entries, connected_providers,
    execute_slash_command, format_settings_summary, handle_settings_command, list_keys_text,
    looks_like_path, parse_dir_args, provider_id_of, provider_items, reset_workspace, Feature,
    SlashOutcome,
};
use super::super::helpers::{finish_slash_command, IdleMemoryPass};
use super::super::history::append_prompt_history;
use super::super::interactive::state::{Env, Flow};
use super::super::render::{parse_turns_from_history, TurnProcessItem, TurnRecord};
use super::super::status::refresh_antigravity_status_if_needed;
use super::super::todo;
use super::super::turn::handle_composer_command;
use super::state::{
    ActiveModal, AgentMode, ApprovalReply, BackgroundSession, InputAction, LiveThinkingView,
    ModelPickerItem, ModelTarget, PaletteAction, ProviderPickerItem, SelectAction, SessionTab,
    SubagentUiEntry, TuiState, TurnMeta,
};
use super::theme::{friendly_model_name, friendly_provider_name};
use super::trace_event;
use crate::commands::context_window::context_window;

pub mod approval;
pub mod bans;
pub mod composer;
pub mod decision_gate;
pub mod instructions;
pub mod mcp;
pub mod modals_dispatch;
pub mod orchestrator;
pub mod pickers;
pub mod queued;
pub(crate) mod remote;
pub mod sessions;
pub mod settings;
pub mod skills;
pub mod subagent_fallbacks;
pub mod subagents;
pub mod team_grid;
pub mod turn;
pub mod voice_actions;

#[cfg(test)]
mod tests;

pub use approval::*;
pub use bans::*;
pub use composer::*;
pub(crate) use decision_gate::*;
pub use mcp::*;
pub use modals_dispatch::*;
pub use orchestrator::*;
pub use pickers::*;
pub use queued::*;
pub(crate) use remote::*;
pub use sessions::*;
pub use settings::*;
pub use skills::*;
pub(crate) use subagent_fallbacks::*;
pub use subagents::*;
pub use team_grid::*;
pub use turn::*;
pub use voice_actions::*;
