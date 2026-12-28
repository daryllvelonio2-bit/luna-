//! Job-based multi-agent team spaces, shared teammate messaging, and runtime state snapshots.
//!
//! Profiles in a team are strictly **job-based** (role persona + behavior only — no hardcoded
//! project goal/targets baked into a member's profile). All task context lives in the team space
//! (`GOAL.md`, `BOARD.md`, `artifacts/`) and messages sent via `inbox/<member>.jsonl`.
//!
//! Memory is shared by default (`shared_memory: true`): the orchestrator and every member reuse
//! the host installation's memory, notes, and credentials while keeping separate session IDs.
//! Runtime guardrails strip `delegate_task` and orchestrator-only `team_*` control tools from
//! worker members so only the orchestrator coordinates spawns.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::HarnessError;

/// Default reasoning effort for every team member unless overridden explicitly.
pub const DEFAULT_TEAM_REASONING_EFFORT: &str = "high";

/// Default orchestrator member name when not specified.
pub const DEFAULT_ORCHESTRATOR_NAME: &str = "orchestrator";

/// Manifest stored at `<team_dir>/team.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamManifest {
    pub name: String,
    pub team_dir: PathBuf,
    #[serde(default = "default_orchestrator_name")]
    pub orchestrator: String,
    #[serde(default)]
    pub goal_summary: String,
    /// When true (default), orchestrator & workers share the same memory, notes, and credentials.
    #[serde(default = "default_true")]
    pub shared_memory: bool,
    #[serde(default)]
    pub members: Vec<TeamMember>,
    #[serde(default = "default_now_iso")]
    pub created_at: String,
}

fn default_orchestrator_name() -> String {
    DEFAULT_ORCHESTRATOR_NAME.to_string()
}

fn default_true() -> bool {
    true
}

fn default_now_iso() -> String {
    Utc::now().to_rfc3339()
}

fn default_reasoning_effort() -> String {
    DEFAULT_TEAM_REASONING_EFFORT.to_string()
}

/// One reusable, job-based member inside a team.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMember {
    pub name: String,
    pub role: String,
    pub job: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_reasoning_effort")]
    pub reasoning_effort: String,
    #[serde(default)]
    pub is_orchestrator: bool,
}

/// One message exchanged between team members (stored as JSONL in `inbox/` and `messages.jsonl`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMessage {
    pub id: String,
    pub ts: String,
    pub from: String,
    pub to: String,
    #[serde(default = "default_message_kind")]
    pub kind: String,
    pub body: String,
}

fn default_message_kind() -> String {
    "message".to_string()
}

/// Persisted live state snapshot shown in both the TUI and Web team visualization cards.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMemberState {
    pub name: String,
    pub role: String,
    pub job: String,
    pub status: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: String,
    pub is_orchestrator: bool,
    pub session_id: String,
    pub latest_tool_call: Option<String>,
    pub latest_tool_result: Option<String>,
    pub unread_count: usize,
    pub updated_at: String,
}

/// Registry entry under `<config_dir>/teams/<slug>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TeamRegistryEntry {
    name: String,
    team_dir: PathBuf,
    orchestrator: String,
    goal_summary: String,
    member_count: usize,
    created_at: String,
}

/// Normalize a team or member slug to lowercase `[a-z0-9_-]`.
pub fn normalize_team_slug(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Root directory where team registrations live (`~/.luna/teams`, honoring `$LUNA_CONFIG`).
pub fn teams_registry_dir() -> PathBuf {
    let base = crate::config::config_file_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| crate::config::home_dir().join(".luna"));
    base.join("teams")
}

/// Path to the registry JSON pointer for `name`.
pub fn team_registry_path(name: &str) -> PathBuf {
    teams_registry_dir().join(format!("{}.json", normalize_team_slug(name)))
}

/// Initialize the full team space on disk and register it globally so `luna team <name>` finds it.
pub fn init_team_workspace(
    manifest: &TeamManifest,
    goal_md: &str,
    context_md: &str,
) -> Result<PathBuf, HarnessError> {
    let dir = &manifest.team_dir;
    fs::create_dir_all(dir.join("inbox"))?;
    fs::create_dir_all(dir.join("state"))?;
    fs::create_dir_all(dir.join("artifacts"))?;
    fs::create_dir_all(dir.join("profiles"))?;

    let manifest_path = dir.join("team.json");
    fs::write(&manifest_path, serde_json::to_string_pretty(manifest)?)?;

    if !dir.join("GOAL.md").exists() || !goal_md.trim().is_empty() {
        let mut body = format!("# Team Goal: {}\n\n{}\n", manifest.name, goal_md.trim());
        if !context_md.trim().is_empty() {
            body.push_str(&format!(
                "\n## Context & Constraints\n\n{}\n",
                context_md.trim()
            ));
        }
        fs::write(dir.join("GOAL.md"), body)?;
    }

    if !dir.join("BOARD.md").exists() {
        let board = format!(
            "# {} — Shared Task Board\n\n## Pending\n- (Add initial assignments here)\n\n## Active\n\n## Blocked\n\n## Done\n",
            manifest.name
        );
        fs::write(dir.join("BOARD.md"), board)?;
    }

    for member in &manifest.members {
        let member_dir = dir.join("profiles").join(normalize_team_slug(&member.name));
        fs::create_dir_all(&member_dir)?;
        let profile_path = member_dir.join("profile.md");
        if !profile_path.exists() {
            fs::write(profile_path, render_member_profile_md(member))?;
        }

        let inbox_path = dir
            .join("inbox")
            .join(format!("{}.jsonl", normalize_team_slug(&member.name)));
        if !inbox_path.exists() {
            fs::write(inbox_path, "")?;
        }

        let state = default_member_state(manifest, member);
        let state_path = member_state_path(dir, &member.name);
        if !state_path.exists() {
            fs::write(state_path, serde_json::to_string_pretty(&state)?)?;
        }
    }

    register_team(manifest)?;
    Ok(manifest_path)
}

/// Render a strictly **job-based** profile markdown (role persona + behavior only; no task goals).
pub fn render_member_profile_md(member: &TeamMember) -> String {
    if member.is_orchestrator {
        format!(
            "# Profile: {name}\n\n## Persona\nYou are **{name}**, the {role} orchestrating this team. Job: {job}.\nYou are the single point of contact for the user and coordinate your teammates using shared memory, `BOARD.md`, and team messaging tools.\n\n## Behavior\n- Break user requests into clear assignments for the right teammate by job.\n- Keep `BOARD.md` accurate and notify teammates via `team_message`.\n- Synthesize finished work clearly for the user; verify claims before reporting done.\n- Share durable decisions, stack choices, and rationale in shared Memory & Notes.\n",
            name = member.name,
            role = member.role,
            job = member.job,
        )
    } else {
        format!(
            "# Profile: {name}\n\n## Persona\nYou are **{name}**, a specialist **{role}**. Job: {job}.\nYou execute work strictly within your craft and collaborate clearly with your teammates via `team_message`, `team_inbox`, and `team_board`.\n\n## Behavior\n- Stay focused on your role's craft and quality bar; follow assignments from the orchestrator and requests from teammates.\n- Never attempt to spawn or delegate subagents (only the orchestrator delegates).\n- Post concise status updates, handoffs, and findings to teammates via `team_message`.\n- Record durable decisions and discoveries in shared Memory & Notes so the whole team stays aligned.\n",
            name = member.name,
            role = member.role,
            job = member.job,
        )
    }
}

/// Render the teammate roster awareness block injected into every member's system prompt.
/// Lists every teammate's name and job ONLY (no hardcoded goals or task targets).
pub fn render_teammates_prompt(manifest: &TeamManifest, self_name: &str) -> String {
    let self_slug = normalize_team_slug(self_name);
    let is_orch = manifest
        .members
        .iter()
        .find(|m| normalize_team_slug(&m.name) == self_slug)
        .is_some_and(|m| m.is_orchestrator);

    let mut out = format!(
        "TEAM CONTEXT (Team: {} | Team Space: {}):\nYou are part of a collaborative multi-agent team with shared Memory & Notes.\n- Read `{}/GOAL.md` and `{}/BOARD.md` for current team objectives and assignments.\n- Your teammates:\n",
        manifest.name,
        manifest.team_dir.display(),
        manifest.team_dir.display(),
        manifest.team_dir.display(),
    );

    for m in &manifest.members {
        let marker = if normalize_team_slug(&m.name) == self_slug {
            " (you)"
        } else {
            ""
        };
        let kind = if m.is_orchestrator {
            "orchestrator"
        } else {
            "member"
        };
        out.push_str(&format!(
            "  - **{}**{} [{} — {}]: {}\n",
            m.name, marker, kind, m.role, m.job
        ));
    }

    out.push_str(
        "\nTEAM COMMUNICATION:\n- Use `team_message(to, body, kind)` to coordinate directly with any teammate (or `to=\"all\"` to broadcast).\n- Use `team_inbox()` to check messages sent to you.\n- Use `team_board(action, content)` to read or update the shared `BOARD.md`.\n",
    );

    if !is_orch {
        out.push_str(
            "- ROLE BOUNDARY: You are a specialist team member, NOT the orchestrator. You cannot call `delegate_task`, `team_pause`, or `team_kill`.\n",
        );
    } else {
        out.push_str(
            "- ORCHESTRATOR CONTROLS: You coordinate the team using `team_status`, `team_message`, `team_board`, `team_pause`, and `team_kill`.\n",
        );
    }

    out
}

/// Register or update a team manifest in the global registry directory.
pub fn register_team(manifest: &TeamManifest) -> Result<(), HarnessError> {
    let dir = teams_registry_dir();
    fs::create_dir_all(&dir)?;
    let entry = TeamRegistryEntry {
        name: manifest.name.clone(),
        team_dir: manifest.team_dir.clone(),
        orchestrator: manifest.orchestrator.clone(),
        goal_summary: manifest.goal_summary.clone(),
        member_count: manifest.members.len(),
        created_at: manifest.created_at.clone(),
    };
    fs::write(
        team_registry_path(&manifest.name),
        serde_json::to_string_pretty(&entry)?,
    )?;
    Ok(())
}

/// List all registered teams sorted by name.
pub fn list_registered_teams() -> Vec<TeamManifest> {
    let dir = teams_registry_dir();
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut teams = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(reg) = serde_json::from_str::<TeamRegistryEntry>(&raw) else {
            continue;
        };
        if let Ok(manifest) = load_team_from_dir(&reg.team_dir) {
            teams.push(manifest);
        }
    }
    teams.sort_by(|a, b| a.name.cmp(&b.name));
    teams
}

/// Load a team manifest by registry name OR by path containing `team.json`.
pub fn load_team(name_or_path: &str) -> Result<TeamManifest, HarnessError> {
    let direct = Path::new(name_or_path);
    if direct.join("team.json").exists() {
        return load_team_from_dir(direct);
    }
    if direct.is_file() && direct.file_name().and_then(|n| n.to_str()) == Some("team.json") {
        return load_team_from_dir(direct.parent().unwrap_or(direct));
    }

    let reg_path = team_registry_path(name_or_path);
    if reg_path.exists() {
        let raw = fs::read_to_string(&reg_path)?;
        let reg: TeamRegistryEntry = serde_json::from_str(&raw)?;
        return load_team_from_dir(&reg.team_dir);
    }

    // Fallback: check current working directory's `team.json` if name matches.
    if let Ok(cwd) = std::env::current_dir() {
        let local = cwd.join("team.json");
        if local.exists() {
            if let Ok(manifest) = load_team_from_dir(&cwd) {
                if normalize_team_slug(&manifest.name) == normalize_team_slug(name_or_path)
                    || normalize_team_slug(&manifest.orchestrator)
                        == normalize_team_slug(name_or_path)
                {
                    return Ok(manifest);
                }
            }
        }
    }

    Err(HarnessError::ConfigurationError(format!(
        "team '{}' not found (run `/team` to create one or `/team list` to inspect registered teams)",
        name_or_path
    )))
}

/// Read `<team_dir>/team.json`.
pub fn load_team_from_dir(team_dir: &Path) -> Result<TeamManifest, HarnessError> {
    let raw = fs::read_to_string(team_dir.join("team.json"))?;
    let mut manifest: TeamManifest = serde_json::from_str(&raw)?;
    if manifest.team_dir.as_os_str().is_empty() {
        manifest.team_dir = team_dir.to_path_buf();
    }
    Ok(manifest)
}

/// Remove a team registration (does NOT delete the user's workspace directory or artifacts).
pub fn delete_registered_team(name: &str) -> Result<bool, HarnessError> {
    let path = team_registry_path(name);
    if !path.exists() {
        return Ok(false);
    }
    fs::remove_file(path)?;
    Ok(true)
}

/// One member's daemon-side binding: which team/member a `team_*` session
/// belongs to, plus the prompt/tool inputs that session needs. Resolved from
/// the session id alone so any host (TUI, Web, exec) gets the same binding.
#[derive(Debug, Clone)]
pub struct TeamSessionBinding {
    pub manifest: TeamManifest,
    pub member: TeamMember,
    pub persona: String,
    pub behavior: String,
    pub team_context: String,
}

/// Split a member's `profile.md` into (persona, behavior); falls back to the
/// generated profile text when the file or a section is missing.
pub fn load_member_profile_sections(
    manifest: &TeamManifest,
    member: &TeamMember,
) -> (String, String) {
    let path = manifest
        .team_dir
        .join("profiles")
        .join(normalize_team_slug(&member.name))
        .join("profile.md");
    let raw = fs::read_to_string(path).unwrap_or_else(|_| render_member_profile_md(member));
    let mut persona = String::new();
    let mut behavior = String::new();
    let mut section = "";
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("## Persona") {
            section = "persona";
            continue;
        }
        if trimmed.eq_ignore_ascii_case("## Behavior") {
            section = "behavior";
            continue;
        }
        match section {
            "persona" => {
                persona.push_str(line);
                persona.push('\n');
            }
            "behavior" => {
                behavior.push_str(line);
                behavior.push('\n');
            }
            _ => {}
        }
    }
    if persona.trim().is_empty() {
        persona = format!(
            "You are {}, a {}. Job: {}.",
            member.name, member.role, member.job
        );
    }
    if behavior.trim().is_empty() {
        behavior = render_member_profile_md(member);
    }
    (persona.trim().to_string(), behavior.trim().to_string())
}

/// Resolve a `team_<team>_<member>` session id to its team binding.
/// Returns `None` for non-team sessions and unknown teams/members.
pub fn team_binding_for_session(session_id: &str) -> Option<TeamSessionBinding> {
    let rest = session_id.strip_prefix("team_")?;
    for manifest in list_registered_teams() {
        let prefix = format!("{}_", normalize_team_slug(&manifest.name));
        let Some(member_slug) = rest.strip_prefix(&prefix) else {
            continue;
        };
        let member = manifest
            .members
            .iter()
            .find(|m| normalize_team_slug(&m.name) == member_slug)?
            .clone();
        let (persona, behavior) = load_member_profile_sections(&manifest, &member);
        let team_context = render_teammates_prompt(&manifest, &member.name);
        return Some(TeamSessionBinding {
            manifest,
            member,
            persona,
            behavior,
            team_context,
        });
    }
    None
}

/// Deterministic session id for one team member so restarts resume the exact member conversation.
pub fn member_session_id(team_name: &str, member_name: &str) -> String {
    format!(
        "team_{}_{}",
        normalize_team_slug(team_name),
        normalize_team_slug(member_name)
    )
}

pub fn member_state_path(team_dir: &Path, member_name: &str) -> PathBuf {
    team_dir
        .join("state")
        .join(format!("{}.json", normalize_team_slug(member_name)))
}

pub fn default_member_state(manifest: &TeamManifest, member: &TeamMember) -> TeamMemberState {
    TeamMemberState {
        name: member.name.clone(),
        role: member.role.clone(),
        job: member.job.clone(),
        status: "idle".to_string(),
        provider: member.provider.clone(),
        model: member.model.clone(),
        reasoning_effort: if member.reasoning_effort.trim().is_empty() {
            DEFAULT_TEAM_REASONING_EFFORT.to_string()
        } else {
            member.reasoning_effort.clone()
        },
        is_orchestrator: member.is_orchestrator,
        session_id: member_session_id(&manifest.name, &member.name),
        latest_tool_call: None,
        latest_tool_result: None,
        unread_count: unread_count(&manifest.team_dir, &member.name),
        updated_at: Utc::now().to_rfc3339(),
    }
}

pub fn write_member_state(team_dir: &Path, state: &TeamMemberState) -> Result<(), HarnessError> {
    let dir = team_dir.join("state");
    fs::create_dir_all(&dir)?;
    fs::write(
        member_state_path(team_dir, &state.name),
        serde_json::to_string_pretty(state)?,
    )?;
    Ok(())
}

pub fn read_member_state(manifest: &TeamManifest, member: &TeamMember) -> TeamMemberState {
    let path = member_state_path(&manifest.team_dir, &member.name);
    let mut state = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<TeamMemberState>(&raw).ok())
        .unwrap_or_else(|| default_member_state(manifest, member));
    state.unread_count = unread_count(&manifest.team_dir, &member.name);
    state
}

pub fn read_all_member_states(manifest: &TeamManifest) -> Vec<TeamMemberState> {
    manifest
        .members
        .iter()
        .map(|m| read_member_state(manifest, m))
        .collect()
}

/// Append a JSON line to an inbox file and the unified chronological `messages.jsonl` feed.
pub fn send_team_message(
    manifest: &TeamManifest,
    from: &str,
    to: &str,
    kind: &str,
    body: &str,
) -> Result<TeamMessage, HarnessError> {
    let inbox_dir = manifest.team_dir.join("inbox");
    fs::create_dir_all(&inbox_dir)?;

    let msg = TeamMessage {
        id: format!("msg_{}", &Uuid::new_v4().to_string()[..8]),
        ts: Utc::now().to_rfc3339(),
        from: from.trim().to_string(),
        to: to.trim().to_string(),
        kind: if kind.trim().is_empty() {
            "message".to_string()
        } else {
            kind.trim().to_string()
        },
        body: body.trim().to_string(),
    };
    let line = serde_json::to_string(&msg)?;

    // Unified team feed
    append_jsonl(&manifest.team_dir.join("messages.jsonl"), &line)?;

    // Route to recipient inbox(es)
    let to_norm = normalize_team_slug(to);
    if to_norm == "all" {
        let from_norm = normalize_team_slug(from);
        for m in &manifest.members {
            if normalize_team_slug(&m.name) != from_norm {
                append_jsonl(
                    &inbox_dir.join(format!("{}.jsonl", normalize_team_slug(&m.name))),
                    &line,
                )?;
            }
        }
    } else {
        append_jsonl(&inbox_dir.join(format!("{to_norm}.jsonl")), &line)?;
    }

    Ok(msg)
}

fn append_jsonl(path: &Path, line: &str) -> Result<(), HarnessError> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{line}")?;
    Ok(())
}

/// Read messages currently waiting in `member`'s inbox (and optionally clear them once consumed).
pub fn read_team_inbox(
    team_dir: &Path,
    member: &str,
    clear: bool,
) -> Result<Vec<TeamMessage>, HarnessError> {
    let path = team_dir
        .join("inbox")
        .join(format!("{}.jsonl", normalize_team_slug(member)));
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = fs::File::open(&path)?;
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        if let Ok(msg) = serde_json::from_str::<TeamMessage>(&line) {
            out.push(msg);
        }
    }
    if clear && !out.is_empty() {
        fs::write(&path, "")?;
    }
    Ok(out)
}

pub fn unread_count(team_dir: &Path, member: &str) -> usize {
    let path = team_dir
        .join("inbox")
        .join(format!("{}.jsonl", normalize_team_slug(member)));
    let Ok(raw) = fs::read_to_string(path) else {
        return 0;
    };
    raw.lines().filter(|l| !l.trim().is_empty()).count()
}

/// Read the latest `limit` messages across the whole team (`messages.jsonl`).
pub fn read_messages_log(team_dir: &Path, limit: usize) -> Vec<TeamMessage> {
    let path = team_dir.join("messages.jsonl");
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out: Vec<TeamMessage> = raw
        .lines()
        .filter_map(|l| serde_json::from_str::<TeamMessage>(l).ok())
        .collect();
    if out.len() > limit {
        out = out.split_off(out.len() - limit);
    }
    out
}

/// Read the shared task board (`BOARD.md`).
pub fn read_board(team_dir: &Path) -> String {
    fs::read_to_string(team_dir.join("BOARD.md")).unwrap_or_default()
}

/// Write or append the shared task board (`BOARD.md`).
pub fn write_board(team_dir: &Path, content: &str, append: bool) -> Result<(), HarnessError> {
    let path = team_dir.join("BOARD.md");
    if append {
        let mut cur = fs::read_to_string(&path).unwrap_or_default();
        if !cur.ends_with('\n') && !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(content.trim_end());
        cur.push('\n');
        fs::write(path, cur)?;
    } else {
        fs::write(path, content)?;
    }
    Ok(())
}
