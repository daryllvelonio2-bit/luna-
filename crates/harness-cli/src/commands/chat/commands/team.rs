//! `/team` slash command: create, list, inspect, or unregister job-based multi-agent teams.
//!
//! Invoking `/team` (or `/team <what you need>`) triggers the `teamwork-creation` skill so Luna
//! interviews the user, designs reusable job-based profiles (no hardcoded task goals inside profiles),
//! ensures every member knows their teammates and messaging tools, defaults thinking effort to
//! `high`, writes `<team_dir>`, registers the team, and outputs `luna team <name>`.

use colored::Colorize;

use harness_core::team::{
    delete_registered_team, list_registered_teams, load_team, DEFAULT_TEAM_REASONING_EFFORT,
};
use harness_core::HarnessError;

use crate::commands::chat::ui::ChatUi;

use super::dispatch::SlashOutcome;

pub(crate) const TEAM_SKILL_NAME: &str = "teamwork-creation";

/// Build the user-turn prompt that activates the `teamwork-creation` skill.
pub(crate) fn build_team_creation_prompt(user_request: Option<&str>) -> String {
    let request = user_request.unwrap_or("").trim();
    let request_block = if request.is_empty() {
        "The user invoked `/team` to create a new multi-agent team. Start the interactive setup workflow from the skill (ask for team space directory, goal/context, recommended job-based roster, and any provider/model preferences with thinking defaulting to `high`).".to_string()
    } else {
        format!(
            "The user invoked `/team {request}`.\nUse this context to propose a tailored team setup, confirm the team space directory and any missing details, and create the team once approved."
        )
    };
    format!(
        "Load and follow the `{TEAM_SKILL_NAME}` skill (`skill_view(name=\"{TEAM_SKILL_NAME}\")`) to design and create a Luna multi-agent team.\n\n\
         Hard requirements:\n\
         - Profiles under `profiles/<member>/profile.md` must be strictly **job-based** (role persona + behavior only, NO hardcoded project goals/targets).\n\
         - Every member MUST know they have teammates, each teammate's role/job, and how to communicate via `team_message`, `team_inbox`, and `team_board`.\n\
         - Specialist members cannot delegate subagents (only the orchestrator coordinates/delegates).\n\
         - Default `reasoning_effort` to `\"{DEFAULT_TEAM_REASONING_EFFORT}\"` for every member unless the user explicitly asks otherwise.\n\
         - Set `shared_memory: true` so the whole team shares Memory & Notes while keeping separate sessions.\n\
         - Once approved, write `<team_dir>/team.json`, `GOAL.md`, `BOARD.md`, and `profiles/<member>/profile.md`, then run `luna team register \"<team_dir>\"` and give the user the launch command `luna team <name>`.\n\n\
         {request_block}"
    )
}

pub(crate) fn handle_team_command(
    ui: &ChatUi,
    arg: Option<&str>,
) -> Result<SlashOutcome, HarnessError> {
    let raw = arg.unwrap_or("").trim();
    let mut parts = raw.splitn(2, char::is_whitespace);
    let sub = parts.next().unwrap_or("").to_ascii_lowercase();
    let rest = parts.next().map(str::trim).filter(|s| !s.is_empty());

    match sub.as_str() {
        "list" | "ls" => {
            list_teams(ui);
            Ok(SlashOutcome::Continue)
        }
        "show" | "open" | "status" | "info" => {
            let Some(name) = rest else {
                ui.emit_above(&format!(
                    "{} Usage: {}",
                    "•".cyan(),
                    "/team show <name>".yellow()
                ));
                return Ok(SlashOutcome::Continue);
            };
            show_team(ui, name);
            Ok(SlashOutcome::Continue)
        }
        "delete" | "remove" | "rm" => {
            let Some(name) = rest else {
                ui.emit_above(&format!(
                    "{} Usage: {}",
                    "•".cyan(),
                    "/team delete <name>".yellow()
                ));
                return Ok(SlashOutcome::Continue);
            };
            match delete_registered_team(name) {
                Ok(true) => ui.emit_above(&format!(
                    "{} Unregistered team {} (workspace folder kept intact on disk).",
                    "✔".green().bold(),
                    name.cyan().bold()
                )),
                Ok(false) => ui.emit_above(&format!(
                    "{} Team '{}' is not registered.",
                    "•".dimmed(),
                    name
                )),
                Err(err) => ui.emit_above(&format!(
                    "{} Failed to unregister team '{}': {}",
                    "✖".red().bold(),
                    name,
                    err
                )),
            }
            Ok(SlashOutcome::Continue)
        }
        "create" | "new" => {
            let prompt = build_team_creation_prompt(rest);
            let display = match rest {
                Some(r) => format!("/team create {r}"),
                None => "/team create".to_string(),
            };
            Ok(SlashOutcome::Turn { prompt, display })
        }
        "" => Ok(SlashOutcome::Turn {
            prompt: build_team_creation_prompt(None),
            display: "/team".to_string(),
        }),
        _ => Ok(SlashOutcome::Turn {
            prompt: build_team_creation_prompt(Some(raw)),
            display: format!("/team {raw}"),
        }),
    }
}

fn list_teams(ui: &ChatUi) {
    let teams = list_registered_teams();
    if teams.is_empty() {
        ui.emit_above(&format!(
            "{} No teams registered yet. Create one with {}",
            "•".dimmed(),
            "/team".cyan().bold()
        ));
        return;
    }
    let mut out = String::from("\nRegistered teams:\n");
    for team in teams {
        out.push_str(&format!(
            "  {}  {} member(s) · orchestrator: {} · launch: {}\n    {}\n",
            team.name.cyan().bold(),
            team.members.len(),
            team.orchestrator,
            format!("luna team {}", team.name).green(),
            team.team_dir.display().to_string().dimmed(),
        ));
    }
    ui.emit_above(&out);
}

fn show_team(ui: &ChatUi, name: &str) {
    let manifest = match load_team(name) {
        Ok(m) => m,
        Err(err) => {
            ui.emit_above(&format!("{} {}", "✖".red().bold(), err));
            return;
        }
    };
    let mut out = format!(
        "\nTeam: {}\nFolder: {}\nShared memory: {}\nLaunch: {}\n\nMembers:\n",
        manifest.name.cyan().bold(),
        manifest.team_dir.display(),
        if manifest.shared_memory { "yes" } else { "no" },
        format!("luna team {}", manifest.name).green().bold(),
    );
    for m in &manifest.members {
        let tag = if m.is_orchestrator {
            "orchestrator"
        } else {
            "member"
        };
        let model = match (&m.provider, &m.model) {
            (Some(p), Some(md)) => format!("{p}/{md}"),
            (Some(p), None) => format!("{p}/(default)"),
            (None, Some(md)) => format!("(default)/{md}"),
            (None, None) => "(inherit default)".to_string(),
        };
        out.push_str(&format!(
            "  {} [{} · {}] · {} · thinking: {}\n    {}\n",
            m.name.bold(),
            tag,
            m.role,
            model.dimmed(),
            m.reasoning_effort,
            m.job.dimmed(),
        ));
    }
    ui.emit_above(&out);
}
