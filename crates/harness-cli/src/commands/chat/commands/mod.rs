//! The slash-command surface: the table the picker lists, the dispatcher, and the handlers.
//!
//! This file is the facade. The table lives in `catalog`, the toggles in `features`, the
//! dispatcher in `dispatch`, and the handlers in submodules grouped by what they act on:
//! `models`, `session_ops`, `reasoning`, and the shared `value_prompt`.

mod bgsaver;
mod catalog;
mod dir;
mod dispatch;
mod features;
mod goal;
mod models;
mod pair;
mod picker;
mod profile_wizard;
mod reasoning;
mod session_ops;
mod settings;
mod subagent;
mod usage;
mod value_prompt;
mod worker;

pub(crate) use catalog::looks_like_path;
#[allow(unused_imports)]
pub use catalog::{command_entries, CommandEntry, SlashCommand, SLASH_COMMANDS};
pub(crate) use dispatch::{execute_slash_command, SlashOutcome};
use features::parse_profile_command;
pub(crate) use features::{
    handle_feature_toggle, handle_feature_toggle_remote, handle_memory_command,
    handle_memory_command_remote, is_bare_feature_command, Feature, FeatureToggles,
};
pub(crate) use models::{
    apply_compact_model_choice, handle_compact_model_switch, handle_default_model_switch,
    handle_model_switch,
};
pub(crate) use reasoning::{
    handle_reasoning_switch, handle_reasoning_switch_remote, handle_thinking_switch,
    handle_thinking_switch_remote,
};
pub(super) use session_ops::draw_transcript;
pub(crate) use session_ops::{
    apply_auto_compact_values, handle_auto_compact_command, handle_compact_command,
    handle_delete_command, handle_diff_command, handle_fork_command, handle_name_command,
    handle_new_command, handle_rewind_command, handle_sessions_switch,
    handle_summarize_and_new_command,
};
pub(crate) use settings::{format_settings_summary, handle_settings_command};

pub(crate) use super::connect::{
    connected_providers, list_keys_text, provider_id_of, provider_items,
};
pub(crate) use bgsaver::{apply_bgsaver_model_choice, handle_bgsaver_model_command};
pub(crate) use dir::{apply_dir_choice, handle_dir_command, parse_dir_args, reset_workspace};
pub(crate) use goal::{emit_goal_status, handle_goal_command};
pub(crate) use pair::handle_pair_command;
pub(crate) use picker::{input_from_rx, select_from_rx, select_slash_command};
pub(crate) use subagent::{apply_subagent_fallbacks, handle_subagent_command, save_subagent_list};
pub(crate) use usage::{handle_opencode_free_usage_command, handle_usage_command};
pub(crate) use worker::RESERVED_COMMAND_NAMES;
