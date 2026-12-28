//! `luna team` CLI & full-screen Ratatui Team Visualization Mode.
//!
//! Usage:
//! - `luna team` / `luna team list` — list registered teams
//! - `luna team register <dir>` — initialize missing subdirs and register `<dir>/team.json`
//! - `luna team delete <name>` — unregister `<name>` (workspace folder kept intact)
//! - `luna team <name> [--web]` — launch the Team Visualization UI (TUI by default, or Web)
//!
//! `luna team <name>` opens the main TUI on the orchestrator session with
//! the team grid open (full-screen modal inside the normal loop). Selecting
//! a card switches to that member's normal session — steer, interrupt,
//! queue, approvals, and slash commands are the chat loop's, unchanged.
//! Turns run on the `luna web` daemon like every session; the daemon binds
//! persona/model/tools per member session on open, and `team_message`
//! wakes recipients through the normal send path (idle start / busy steer).
//! Every member shares Memory, Notes, and credentials, keeps a separate
//! deterministic session (`team_<team>_<member>`), and specialist workers
//! run with `is_team_worker = true`.

use std::path::PathBuf;

use colored::Colorize;

use harness_core::team::{
    delete_registered_team, init_team_workspace, list_registered_teams, load_team,
    load_team_from_dir, member_session_id, DEFAULT_TEAM_REASONING_EFFORT,
};
use harness_core::HarnessError;
use harness_providers::{CredentialManager, ModelDiscovery};
use std::sync::Arc;

/// Entry point for `luna team ...`.
pub async fn run_team_command(
    config: Config,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    args: Vec<String>,
    web: bool,
) -> Result<(), HarnessError> {
    let first = args.first().map(|s| s.trim()).unwrap_or("");
    match first {
        "" | "list" | "ls" => {
            print_team_list();
            return Ok(());
        }
        "register" | "init" => {
            let Some(raw_dir) = args.get(1) else {
                return Err(HarnessError::ConfigurationError(
                    "usage: luna team register <team-dir>".to_string(),
                ));
            };
            let dir = PathBuf::from(raw_dir)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(raw_dir));
            let mut manifest = load_team_from_dir(&dir)?;
            manifest.team_dir = dir.clone();
            if manifest.members.is_empty() {
                return Err(HarnessError::ConfigurationError(format!(
                    "{}/team.json must define at least one member",
                    dir.display()
                )));
            }
            for m in &mut manifest.members {
                if m.reasoning_effort.trim().is_empty() {
                    m.reasoning_effort = DEFAULT_TEAM_REASONING_EFFORT.to_string();
                }
            }
            init_team_workspace(&manifest, "", "")?;
            println!(
                "{} Registered team {} ({} member(s))\n  Folder: {}\n  Launch: {}",
                "✔".green().bold(),
                manifest.name.cyan().bold(),
                manifest.members.len(),
                manifest.team_dir.display(),
                format!("luna team {}", manifest.name).green().bold(),
            );
            return Ok(());
        }
        "delete" | "rm" | "remove" => {
            let Some(name) = args.get(1) else {
                return Err(HarnessError::ConfigurationError(
                    "usage: luna team delete <name>".to_string(),
                ));
            };
            if delete_registered_team(name)? {
                println!(
                    "{} Unregistered team {} (workspace folder preserved on disk).",
                    "✔".green().bold(),
                    name.cyan().bold()
                );
            } else {
                println!("{} Team '{}' was not registered.", "•".dimmed(), name);
            }
            return Ok(());
        }
        "help" | "-h" | "--help" => {
            println!("Usage:");
            println!("  luna team                    List registered teams");
            println!("  luna team list               List registered teams");
            println!("  luna team register <dir>     Initialize and register <dir>/team.json");
            println!("  luna team delete <name>      Unregister a team (keeps folder)");
            println!("  luna team <name>             Open main TUI on the team (grid + normal sessions)");
            println!("  luna team <name> --web       Launch Web server for team UI");
            return Ok(());
        }
        _ => {}
    }

    let manifest = load_team(first)?;
    if web {
        println!(
            "{} Launching Luna Web for team {} (open the Team tab once connected).",
            "•".cyan(),
            manifest.name.cyan().bold()
        );
        let opts = harness_web::WebServerOptions::default();
        return harness_web::run_web_server(config, opts).await;
    }

    // Main TUI on the orchestrator session with the team grid open. All
    // features (steer, interrupt, queue, approvals, slash commands) are the
    // normal chat loop's; the daemon binds each member session on open.
    let orch = manifest
        .members
        .iter()
        .find(|m| m.is_orchestrator)
        .or_else(|| manifest.members.first())
        .cloned()
        .ok_or_else(|| {
            HarnessError::ConfigurationError(format!(
                "team '{}' has no members",
                manifest.name
            ))
        })?;
    let sid = member_session_id(&manifest.name, &orch.name);
    crate::commands::chat::run_team_main_tui(
        config,
        cred_manager,
        discovery,
        crate::commands::sessions::SessionSelection::Resume(sid),
        orch.provider.is_some() || orch.model.is_some(),
        manifest.name.clone(),
    )
    .await
}

fn print_team_list() {
    let teams = list_registered_teams();
    if teams.is_empty() {
        println!(
            "{} No teams registered yet. Start chat and run {} to create one.",
            "•".dimmed(),
            "/team".cyan().bold()
        );
        return;
    }
    println!("Registered teams:");
    for t in teams {
        println!(
            "  {}  {} member(s) · orchestrator: {} · launch: {}\n    {}",
            t.name.cyan().bold(),
            t.members.len(),
            t.orchestrator,
            format!("luna team {}", t.name).green(),
            t.team_dir.display().to_string().dimmed(),
        );
    }
}
