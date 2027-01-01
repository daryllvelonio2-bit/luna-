//! The chat command: one session, one REPL, one non-interactive loop.
//!
//! This file is only the facade. The pieces live in focused submodules:
//!
//! - [`setup`] resolves the session, provider, tools and agent into a [`setup::ChatRuntime`].
//! - [`piped`] runs the read-a-line-and-answer loop used when stdout is not a terminal.
//! - [`interactive`] owns the attended REPL and its event loop.
//! - [`helpers`] holds the small shared routines (transcript redraw, MCP registration, ...).

use std::sync::Arc;

use harness_core::{Agent, Config, DefaultToolRegistry, HarnessError};
use harness_memory::MemoryEngineKind;
use harness_notes::FileNotesEngine;
use harness_providers::{CredentialManager, GenericProviderClient, ModelDiscovery};

use crate::commands::sessions::SessionSelection;

pub mod commands;
pub(crate) mod connect;
pub(crate) mod helpers;
pub(crate) mod history;
pub(crate) mod interactive;
pub(crate) mod keys;
pub(crate) mod memory_writer;
pub(crate) mod modal;
pub(crate) mod observers;
pub(crate) mod piped;
pub(crate) mod prompts;
pub(crate) mod render;
pub(crate) mod setup;
pub(crate) mod status;
pub mod todo;
pub(crate) mod tui;
pub(crate) mod turn;
pub mod ui;
pub mod viewer;
#[cfg(any(windows, test))]
pub(crate) mod windows_paste;

#[cfg(test)]
mod tests;

// Kept on the facade so crate code and tests can name them by their old paths.
#[allow(unused_imports)]
pub(crate) use helpers::{
    finish_slash_command, key_keeps_landing, redraw_transcript, register_mcp_servers,
    IdleMemoryPass,
};
pub(crate) use history::clear_on_exit;
pub(crate) use keys::AppKey;
#[cfg(test)]
use turn::Submission;

pub(crate) type ChatAgent =
    Agent<GenericProviderClient, MemoryEngineKind, FileNotesEngine, DefaultToolRegistry>;

/// Launch-time update notice for the inline REPL: one line to stderr (stdout stays
/// clean for pipes), never awaited, so opening Luna never waits on the network.
/// Anonymous and cache-backed; see `commands::update::check_at_launch`.
fn spawn_update_notice(config: Config) {
    tokio::spawn(async move {
        if let Some(status) = crate::commands::update::check_at_launch(&config).await {
            eprintln!(
                "\n/update to install {} (/update dismiss to skip)",
                status.latest_label()
            );
        }
    });
}

/// Open the main TUI on a team orchestrator session with the team grid open.
/// `luna team <name>` is exactly this: no separate team loop, no local runtimes.
pub async fn run_team_main_tui(
    config: Config,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    selection: SessionSelection,
    explicit_model: bool,
    team_name: String,
) -> Result<(), HarnessError> {
    let mut runtime =
        setup::web_only(config, cred_manager, discovery, selection, explicit_model).await?;
    if !runtime.is_attended {
        return piped::run(&mut runtime).await;
    }
    let force_cli = std::env::var("LUNA_UI")
        .map(|v| v.eq_ignore_ascii_case("cli"))
        .unwrap_or(false);
    if force_cli {
        spawn_update_notice(runtime.config.clone());
        interactive::run(&mut runtime).await
    } else {
        tui::run_with_team_grid(&mut runtime, team_name).await
    }
}

/// Run a chat session: set it up once, then hand it to the TUI (or piped loop if unattended).
pub async fn run_interactive_chat(
    config: Config,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    selection: SessionSelection,
    explicit_model: bool,
) -> Result<(), HarnessError> {
    // Web-only: the daemon is the single execution host. Fail fast with a
    // clear message instead of silently building a local agent (the old
    // `setup::prepare` path is deleted; see `setup::web_only`).
    let mut runtime =
        setup::web_only(config, cred_manager, discovery, selection, explicit_model).await?;
    if !runtime.is_attended {
        return piped::run(&mut runtime).await;
    }
    let force_cli = std::env::var("LUNA_UI")
        .map(|v| v.eq_ignore_ascii_case("cli"))
        .unwrap_or(false);
    if force_cli {
        spawn_update_notice(runtime.config.clone());
        interactive::run(&mut runtime).await
    } else {
        tui::run(&mut runtime, None).await
    }
}

/// Run the classic inline scrollback CLI REPL (`luna --cli`).
pub async fn run_inline_chat(
    config: Config,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    selection: SessionSelection,
    explicit_model: bool,
) -> Result<(), HarnessError> {
    let mut runtime =
        setup::web_only(config, cred_manager, discovery, selection, explicit_model).await?;
    if runtime.is_attended {
        spawn_update_notice(runtime.config.clone());
        interactive::run(&mut runtime).await
    } else {
        piped::run(&mut runtime).await
    }
}
