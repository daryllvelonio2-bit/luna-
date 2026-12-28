//! `luna team` CLI & full-screen Ratatui Team Visualization Mode.
//!
//! Usage:
//! - `luna team` / `luna team list` — list registered teams
//! - `luna team register <dir>` — initialize missing subdirs and register `<dir>/team.json`
//! - `luna team delete <name>` — unregister `<name>` (workspace folder kept intact)
//! - `luna team <name> [--web]` — launch the Team Visualization UI (TUI by default, or Web)
//!
//! In Visualization Mode:
//! - Sharp pitch-black grid of member profile boxes showing role/job, status, provider/model,
//!   thinking effort (`high` default), latest tool call/result, and unread message count.
//! - Floating center input box talks **only to the orchestrator**.
//! - Selecting any member card (`Tab`/arrows + `Enter`, `Ctrl+O`, or clicking the card) opens
//!   that member's full conversation transcript (`Esc` returns to the grid).
//! - `Ctrl+M` (or `m` with empty input) toggles the live `BOARD.md` + `messages.jsonl` feed.
//! - Every member shares Memory, Notes, and credentials with the host install, keeps a separate
//!   deterministic session (`team_<team>_<member>`), and specialist workers run with
//!   `is_team_worker = true` (cannot delegate subagents or run orchestrator-only control tools).

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use colored::Colorize;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use harness_app::runtime::{AppRuntime, AppSessionOptions};
use harness_app::session::SessionSelection;
use harness_core::team::{
    delete_registered_team, init_team_workspace, list_registered_teams, load_team,
    load_team_from_dir, member_session_id, normalize_team_slug, read_all_member_states, read_board,
    read_member_state, read_messages_log, render_member_profile_md, render_teammates_prompt,
    send_team_message, write_member_state, TeamManifest, TeamMember, TeamMemberState,
    DEFAULT_TEAM_REASONING_EFFORT,
};
use harness_core::tools::register_team_tools;
use harness_core::{
    AgentEvent, AgentObserver, Config, HarnessError, ReasoningEffort, Role, SessionStore,
};
use harness_providers::{CredentialManager, ModelDiscovery};

use crate::commands::chat::render::parse_turns_from_history;
use crate::commands::chat::tui::state::TurnMeta;
use crate::commands::chat::ui::TuiLiveSnapshot;
use crate::commands::chat::tui::{detached_tui_state, render_conversation_in, FooterInfo};
use harness_core::ApprovalLevel;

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
            println!("  luna team <name>             Launch TUI team visualization mode");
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

    run_team_tui(config, cred_manager, discovery, manifest).await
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

/// Async updates pushed from background member turn tasks back to the TUI loop.
#[allow(clippy::enum_variant_names)]
enum UiEvent {
    MemberStateUpdated(Box<TeamMemberState>),
    MemberDelta {
        member: String,
        text: String,
    },
    MemberTurnDone {
        member: String,
        reply: Result<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FocusMode {
    Grid,
    MemberChat(usize),
}

struct TeamTuiState {
    manifest: TeamManifest,
    states: Vec<TeamMemberState>,
    selected: usize,
    mode: FocusMode,
    input: String,
    show_board: bool,
    scroll: u16,
    /// Main-TUI state for the open member chat (when in MemberChat mode).
    /// Reused renderer: settled turns + composer card + hint row come from
    /// `chat::tui::render_conversation`, never a bespoke team transcript.
    chat_state: Option<crate::commands::chat::tui::state::TuiState>,
    /// Provider/model/effort for `FooterInfo` while in member chat.
    chat_footer: Option<(String, String, Option<ReasoningEffort>)>,
    streaming: HashMap<String, String>,
    orch_last_reply: String,
    status_banner: Option<String>,
    card_rects: Vec<(Rect, usize)>,
}

impl TeamTuiState {
    fn new(manifest: TeamManifest) -> Self {
        let states = read_all_member_states(&manifest);
        let selected = manifest
            .members
            .iter()
            .position(|m| m.is_orchestrator)
            .unwrap_or(0);
        Self {
            manifest,
            states,
            selected,
            mode: FocusMode::Grid,
            input: String::new(),
            show_board: false,
            scroll: 0,
            chat_state: None,
            chat_footer: None,
            streaming: HashMap::new(),
            orch_last_reply: String::new(),
            status_banner: None,
            card_rects: Vec::new(),
        }
    }

    fn refresh_from_disk(&mut self) {
        self.states = read_all_member_states(&self.manifest);
    }

    fn orchestrator_index(&self) -> usize {
        self.manifest
            .members
            .iter()
            .position(|m| m.is_orchestrator)
            .unwrap_or(0)
    }

    fn apply_state(&mut self, next: TeamMemberState) {
        if let Some(slot) = self
            .states
            .iter_mut()
            .find(|s| normalize_team_slug(&s.name) == normalize_team_slug(&next.name))
        {
            *slot = next;
        }
    }
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, DisableMouseCapture, LeaveAlternateScreen);
    }
}

fn load_member_profile_text(manifest: &TeamManifest, member: &TeamMember) -> (String, String) {
    let path = manifest
        .team_dir
        .join("profiles")
        .join(normalize_team_slug(&member.name))
        .join("profile.md");
    let raw = std::fs::read_to_string(path).unwrap_or_else(|_| render_member_profile_md(member));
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

async fn ensure_member_runtime(
    runtimes: &mut HashMap<String, Arc<Mutex<AppRuntime>>>,
    manifest: &TeamManifest,
    member: &TeamMember,
    base_config: &Config,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    ui_tx: mpsc::UnboundedSender<UiEvent>,
) -> Result<Arc<Mutex<AppRuntime>>, HarnessError> {
    let key = normalize_team_slug(&member.name);
    if let Some(existing) = runtimes.get(&key) {
        return Ok(existing.clone());
    }

    let mut cfg = base_config.clone();
    // Apply per-member model overrides while preserving shared memory/notes/credentials.
    let explicit_model = member.provider.is_some() || member.model.is_some();
    if let Some(ref p) = member.provider {
        if !p.trim().is_empty() {
            cfg.model.provider = p.clone();
        }
    }
    if let Some(ref m) = member.model {
        if !m.trim().is_empty() {
            cfg.model.default = m.clone();
        }
    }
    let effort =
        ReasoningEffort::from_str_loose(&member.reasoning_effort).unwrap_or(ReasoningEffort::High);

    let (persona, behavior) = load_member_profile_text(manifest, member);
    let team_ctx = render_teammates_prompt(manifest, &member.name);
    let manifest_for_tools = manifest.clone();
    let member_name_for_tools = member.name.clone();
    let is_orch = member.is_orchestrator;

    let extra_tools: harness_app::runtime::ExtraToolRegistrar = Arc::new(move |registry| {
        let m = manifest_for_tools.clone();
        let name = member_name_for_tools.clone();
        Box::pin(async move {
            let reg_dyn: Arc<dyn harness_core::ToolRegistry> = registry;
            register_team_tools(&reg_dyn, m, name, is_orch).await
        })
    });

    let options = AppSessionOptions {
        interactive: false,
        explicit_model,
        system_prompt_prefix: None,
        extra_tools: Some(extra_tools),
        approval_mode_override: None,
        shared_store: None,
        shared_subagent_registry: None,
        command_bans: None,
        is_team_worker: !member.is_orchestrator,
        team_context: Some(team_ctx),
        profile_persona: Some(persona),
        profile_behavior: Some(behavior),
    };

    let manifest_obs = manifest.clone();
    let member_obs = member.clone();
    let observer: AgentObserver = Arc::new(move |event| match event {
        AgentEvent::ContentDelta(chunk) => {
            let _ = ui_tx.send(UiEvent::MemberDelta {
                member: member_obs.name.clone(),
                text: chunk.clone(),
            });
        }
        AgentEvent::ToolExecuting { name, arguments } => {
            let mut st = read_member_state(&manifest_obs, &member_obs);
            st.status = "running".to_string();
            let args_preview = truncate_single_line(&arguments.to_string(), 96);
            st.latest_tool_call = Some(format!("{name}({args_preview})"));
            st.updated_at = Utc::now().to_rfc3339();
            let _ = write_member_state(&manifest_obs.team_dir, &st);
            let _ = ui_tx.send(UiEvent::MemberStateUpdated(Box::new(st)));
        }
        AgentEvent::ToolExecuted {
            name,
            output,
            is_error,
            ..
        } => {
            let mut st = read_member_state(&manifest_obs, &member_obs);
            let status_tag = if is_error { "err" } else { "ok" };
            st.latest_tool_result = Some(format!(
                "[{status_tag}] {name}: {}",
                truncate_single_line(&output, 96)
            ));
            st.updated_at = Utc::now().to_rfc3339();
            let _ = write_member_state(&manifest_obs.team_dir, &st);
            let _ = ui_tx.send(UiEvent::MemberStateUpdated(Box::new(st)));
        }
        _ => {}
    });

    let sid = member_session_id(&manifest.name, &member.name);
    let runtime = AppRuntime::prepare(
        cfg,
        cred_manager.clone(),
        discovery.clone(),
        SessionSelection::Resume(sid),
        options,
        Some(observer),
    )
    .await?;

    runtime
        .agent
        .lock()
        .await
        .set_reasoning_effort(Some(effort));

    let arc = Arc::new(Mutex::new(runtime));
    runtimes.insert(key, arc.clone());
    Ok(arc)
}

/// Load the member's settled turns for the main TUI renderer (same
/// `replay_display` + `parse_turns_from_history` path as `init_tui_state`).
async fn load_member_turns(
    runtime: &Arc<Mutex<AppRuntime>>,
) -> Vec<crate::commands::chat::render::TurnRecord> {
    let (store, sid) = {
        let rt = runtime.lock().await;
        (rt.store.clone(), rt.session_id.clone())
    };
    let Ok(outcome) = store.replay_display(&sid, 200, None).await else {
        return Vec::new();
    };
    parse_turns_from_history(&outcome.history)
}

fn spawn_member_turn(
    runtime: Arc<Mutex<AppRuntime>>,
    manifest: TeamManifest,
    member: TeamMember,
    prompt: String,
    ui_tx: mpsc::UnboundedSender<UiEvent>,
) {
    tokio::spawn(async move {
        let mut st = read_member_state(&manifest, &member);
        st.status = "running".to_string();
        st.updated_at = Utc::now().to_rfc3339();
        let _ = write_member_state(&manifest.team_dir, &st);
        let _ = ui_tx.send(UiEvent::MemberStateUpdated(Box::new(st)));

        let agent = {
            let rt = runtime.lock().await;
            rt.agent.clone()
        };
        let cancel = CancellationToken::new();
        let result = {
            let ag = agent.lock().await;
            ag.run_turn(&prompt, cancel).await
        };

        let mut st = read_member_state(&manifest, &member);
        st.status = match &result {
            Ok(_) => "idle".to_string(),
            Err(_) => "error".to_string(),
        };
        st.updated_at = Utc::now().to_rfc3339();
        let _ = write_member_state(&manifest.team_dir, &st);
        let _ = ui_tx.send(UiEvent::MemberStateUpdated(Box::new(st)));

        let reply = match result {
            Ok(outcome) => Ok(outcome.reply),
            Err(err) => Err(err.to_string()),
        };
        let _ = ui_tx.send(UiEvent::MemberTurnDone {
            member: member.name,
            reply,
        });
    });
}

async fn run_team_tui(
    config: Config,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    manifest: TeamManifest,
) -> Result<(), HarnessError> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let _guard = TerminalGuard;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state = TeamTuiState::new(manifest.clone());
    let mut runtimes: HashMap<String, Arc<Mutex<AppRuntime>>> = HashMap::new();
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiEvent>();
    let mut last_refresh = Instant::now();

    loop {
        while let Ok(evt) = ui_rx.try_recv() {
            match evt {
                UiEvent::MemberStateUpdated(next) => state.apply_state(*next),
                UiEvent::MemberDelta { member, text } => {
                    state.streaming.entry(member).or_default().push_str(&text);
                }
                UiEvent::MemberTurnDone { member, reply } => {
                    state.streaming.remove(&member);
                    let orch_name = state
                        .manifest
                        .members
                        .get(state.orchestrator_index())
                        .map(|m| m.name.as_str())
                        .unwrap_or("");
                    match reply {
                        Ok(text) => {
                            if member == orch_name {
                                state.orch_last_reply = text.clone();
                            }
                        }
                        Err(err) => {
                            state.status_banner = Some(format!("{member} error: {err}"));
                        }
                    }
                    state.refresh_from_disk();
                    // Reload settled turns so the main renderer shows the
                    // finished turn (main cards), not a bespoke chat line.
                    if let FocusMode::MemberChat(idx) = state.mode {
                        if state
                            .manifest
                            .members
                            .get(idx)
                            .map(|m| m.name.as_str())
                            == Some(member.as_str())
                        {
                            if let Some(rt) = runtimes
                                .get(&normalize_team_slug(&member))
                                .cloned()
                            {
                                let turns = load_member_turns(&rt).await;
                                apply_turns_to_chat(&mut state, turns);
                            }
                        }
                    }
                }
            }
        }

        if last_refresh.elapsed() >= Duration::from_secs(1) {
            state.refresh_from_disk();
            // Stay in sync with Web turns while the member chat is open:
            // same session store, reloaded on the existing 1s tick.
            if let FocusMode::MemberChat(idx) = state.mode {
                if let Some(member) = state.manifest.members.get(idx).cloned() {
                    if let Some(rt) = runtimes.get(&normalize_team_slug(&member.name)).cloned() {
                        let turns = load_member_turns(&rt).await;
                        apply_turns_to_chat(&mut state, turns);
                    }
                }
            }
            last_refresh = Instant::now();
        }

        terminal.draw(|f| draw_team_ui(f, &mut state))?;

        if event::poll(Duration::from_millis(60))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('c')
                    {
                        break;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('m')
                    {
                        state.show_board = !state.show_board;
                        continue;
                    }

                    if state.show_board {
                        match key.code {
                            KeyCode::Esc | KeyCode::Char('m') | KeyCode::Char('q') => {
                                state.show_board = false;
                            }
                            KeyCode::Down | KeyCode::Char('j') => {
                                state.scroll = state.scroll.saturating_add(1);
                            }
                            KeyCode::Up | KeyCode::Char('k') => {
                                state.scroll = state.scroll.saturating_sub(1);
                            }
                            _ => {}
                        }
                        continue;
                    }

                    match state.mode {
                        FocusMode::Grid => match key.code {
                            KeyCode::Esc => {
                                if !state.input.is_empty() {
                                    state.input.clear();
                                } else {
                                    break;
                                }
                            }
                            KeyCode::Tab | KeyCode::Right => {
                                if !state.manifest.members.is_empty() {
                                    state.selected =
                                        (state.selected + 1) % state.manifest.members.len();
                                }
                            }
                            KeyCode::BackTab | KeyCode::Left => {
                                if !state.manifest.members.is_empty() {
                                    state.selected =
                                        (state.selected + state.manifest.members.len() - 1)
                                            % state.manifest.members.len();
                                }
                            }
                            KeyCode::Down => {
                                if !state.manifest.members.is_empty() {
                                    state.selected =
                                        (state.selected + 2).min(state.manifest.members.len() - 1);
                                }
                            }
                            KeyCode::Up => {
                                state.selected = state.selected.saturating_sub(2);
                            }
                            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                let idx = state.selected;
                                open_member_chat(
                                    &mut state,
                                    idx,
                                    &mut runtimes,
                                    &config,
                                    &cred_manager,
                                    &discovery,
                                    &ui_tx,
                                )
                                .await;
                            }
                            KeyCode::Char('m') if state.input.is_empty() => {
                                state.show_board = true;
                                state.scroll = 0;
                            }
                            KeyCode::Char('q') if state.input.is_empty() => break,
                            KeyCode::Backspace => {
                                state.input.pop();
                            }
                            KeyCode::Char(c) => {
                                state.input.push(c);
                            }
                            KeyCode::Enter => {
                                let text = state.input.trim().to_string();
                                if text.is_empty() {
                                    let idx = state.selected;
                                    open_member_chat(
                                        &mut state,
                                        idx,
                                        &mut runtimes,
                                        &config,
                                        &cred_manager,
                                        &discovery,
                                        &ui_tx,
                                    )
                                    .await;
                                } else {
                                    state.input.clear();
                                    let orch_idx = state.orchestrator_index();
                                    if let Some(member) =
                                        state.manifest.members.get(orch_idx).cloned()
                                    {
                                        match ensure_member_runtime(
                                            &mut runtimes,
                                            &state.manifest,
                                            &member,
                                            &config,
                                            &cred_manager,
                                            &discovery,
                                            ui_tx.clone(),
                                        )
                                        .await
                                        {
                                            Ok(rt) => {
                                                let _ = send_team_message(
                                                    &state.manifest,
                                                    "user",
                                                    &member.name,
                                                    "user",
                                                    &text,
                                                );
                                                state.status_banner = Some(format!(
                                                    "Sent to orchestrator {}",
                                                    member.name
                                                ));
                                                spawn_member_turn(
                                                    rt,
                                                    state.manifest.clone(),
                                                    member,
                                                    text,
                                                    ui_tx.clone(),
                                                );
                                            }
                                            Err(err) => {
                                                state.status_banner = Some(format!(
                                                    "Failed to start orchestrator: {err}"
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        },
                        FocusMode::MemberChat(idx) => match key.code {
                            KeyCode::Esc => {
                                state.mode = FocusMode::Grid;
                                state.input.clear();
                                state.chat_state = None;
                                state.chat_footer = None;
                                state.refresh_from_disk();
                            }
                            KeyCode::Up => {
                                if let Some(st) = state.chat_state.as_mut() {
                                    st.scroll_transcript_up(2);
                                }
                            }
                            KeyCode::Down => {
                                if let Some(st) = state.chat_state.as_mut() {
                                    st.scroll_transcript_down(2);
                                }
                            }
                            KeyCode::Backspace => {
                                if let Some(st) = state.chat_state.as_mut() {
                                    st.composer.backspace();
                                }
                                state.input.pop();
                            }
                            KeyCode::Char(c) => {
                                if let Some(st) = state.chat_state.as_mut() {
                                    st.composer.insert_char(c);
                                }
                                state.input.push(c);
                            }
                            KeyCode::Enter => {
                                let text = state.input.trim().to_string();
                                if !text.is_empty() {
                                    state.input.clear();
                                    if let Some(st) = state.chat_state.as_mut() {
                                        st.composer.text.clear();
                                        st.composer.cursor = 0;
                                    }
                                    if let Some(member) = state.manifest.members.get(idx).cloned() {
                                        match ensure_member_runtime(
                                            &mut runtimes,
                                            &state.manifest,
                                            &member,
                                            &config,
                                            &cred_manager,
                                            &discovery,
                                            ui_tx.clone(),
                                        )
                                        .await
                                        {
                                            Ok(rt) => spawn_member_turn(
                                                rt,
                                                state.manifest.clone(),
                                                member,
                                                text,
                                                ui_tx.clone(),
                                            ),
                                            Err(err) => {
                                                state.status_banner =
                                                    Some(format!("Start failed: {err}"));
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        },
                    }
                }
                Event::Mouse(mouse)
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && state.mode == FocusMode::Grid
                        && !state.show_board =>
                {
                    let x = mouse.column;
                    let y = mouse.row;
                    if let Some((_, idx)) = state
                        .card_rects
                        .iter()
                        .find(|(rect, _)| {
                            x >= rect.x
                                && x < rect.x + rect.width
                                && y >= rect.y
                                && y < rect.y + rect.height
                        })
                        .copied()
                    {
                        state.selected = idx;
                        open_member_chat(
                            &mut state,
                            idx,
                            &mut runtimes,
                            &config,
                            &cred_manager,
                            &discovery,
                            &ui_tx,
                        )
                        .await;
                    }
                }
                _ => {}
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn open_member_chat(
    state: &mut TeamTuiState,
    idx: usize,
    runtimes: &mut HashMap<String, Arc<Mutex<AppRuntime>>>,
    config: &Config,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    ui_tx: &mpsc::UnboundedSender<UiEvent>,
) {
    let Some(member) = state.manifest.members.get(idx).cloned() else {
        return;
    };
    state.selected = idx;
    state.mode = FocusMode::MemberChat(idx);
    state.input.clear();
    state.scroll = 0;
    match ensure_member_runtime(
        runtimes,
        &state.manifest,
        &member,
        config,
        cred_manager,
        discovery,
        ui_tx.clone(),
    )
    .await
    {
        Ok(rt) => {
            let (template_agent, provider, model, effort) = {
                let guard = rt.lock().await;
                let ag = guard.agent.lock().await;
                let effort = ag.reasoning_effort();
                // Reuse the member agent as the template (fork shape matches
                // `init_tui_state`); the renderer only reads settled turns.
                let tmpl = ag.fork_for_session(
                    ag.provider().clone(),
                    harness_core::SessionBinding {
                        store: guard.store.clone(),
                        session_id: guard.session_id.clone(),
                        resume_max_messages: guard.config.session.resume_max_messages,
                    },
                    Arc::new(|_| {}),
                    effort,
                    ag.config().context_window,
                );
                (
                    Arc::new(tmpl),
                    guard.current_provider.clone(),
                    guard.current_model.clone(),
                    effort,
                )
            };
            let cwd = crate::commands::chat::tui::theme::shorten_cwd(
                &config.paths.workspace_root,
            );
            let mut chat = detached_tui_state(config, template_agent, cwd.clone());
            chat.cwd_label = cwd;
            chat.reasoning_effort = effort;
            state.chat_state = Some(chat);
            state.chat_footer = Some((provider, model, effort));
            let turns = load_member_turns(&rt).await;
            apply_turns_to_chat(state, turns);
        }
        Err(err) => {
            state.status_banner = Some(format!("Failed to open {}: {err}", member.name));
        }
    }
}

/// Push reloaded settled turns into the detached main-TUI state the member
/// chat renders. Keeps the settled cache append-only when possible.
fn apply_turns_to_chat(
    state: &mut TeamTuiState,
    turns: Vec<crate::commands::chat::render::TurnRecord>,
) {
    let Some(chat) = state.chat_state.as_mut() else {
        return;
    };
    let model = state
        .chat_footer
        .as_ref()
        .map(|(_, m, _)| m.clone())
        .unwrap_or_default();
    let same_len = chat.turns.len() == turns.len();
    chat.turn_meta = turns
        .iter()
        .map(|_| TurnMeta {
            mode: "Build".to_string(),
            model: model.clone(),
            output_tokens: None,
            stats: None,
        })
        .collect();
    chat.turns = turns;
    if !same_len {
        chat.settled_cache = Default::default();
    }
}

fn draw_team_ui(f: &mut Frame, state: &mut TeamTuiState) {
    let area = f.area();
    // Pitch-black background matching the Memory visualization aesthetic.
    f.render_widget(
        Block::default().style(Style::default().bg(Color::Rgb(0, 0, 0)).fg(Color::White)),
        area,
    );

    match state.mode {
        FocusMode::Grid => draw_grid_view(f, area, state),
        FocusMode::MemberChat(idx) => draw_member_chat_view(f, area, state, idx),
    }

    if state.show_board {
        draw_board_overlay(f, area, &state.manifest, state.scroll);
    }
}

fn draw_grid_view(f: &mut Frame, area: Rect, state: &mut TeamTuiState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(area);

    let header_text = format!(
        " LUNA TEAM · {}  │  {} member(s)  │  shared memory  │  thinking: high",
        state.manifest.name.to_uppercase(),
        state.manifest.members.len()
    );
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            header_text,
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "   [Tab/Arrows select · Enter/Click open chat · m board/log · q quit]",
            Style::default().fg(Color::Rgb(138, 138, 148)),
        ),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Rgb(42, 42, 48))),
    );
    f.render_widget(header, chunks[0]);

    // Grid of member profile boxes.
    state.card_rects.clear();
    let count = state.states.len();
    if count > 0 {
        let cols = if area.width >= 132 && count >= 3 {
            3
        } else if count >= 2 {
            2
        } else {
            1
        };
        let rows = count.div_ceil(cols);
        let row_constraints = vec![Constraint::Ratio(1, rows as u32); rows];
        let row_areas = Layout::default()
            .direction(Direction::Vertical)
            .constraints(row_constraints)
            .split(chunks[1]);

        for r in 0..rows {
            let col_constraints = vec![Constraint::Ratio(1, cols as u32); cols];
            let col_areas = Layout::default()
                .direction(Direction::Horizontal)
                .constraints(col_constraints)
                .split(row_areas[r]);
            for (c, rect) in col_areas.iter().enumerate() {
                let idx = r * cols + c;
                if let Some(member) = state.states.get(idx) {
                    let is_selected = idx == state.selected;
                    let border_color = if is_selected {
                        Color::Rgb(245, 245, 245)
                    } else if member.is_orchestrator {
                        Color::Rgb(110, 148, 255)
                    } else if member.status == "running" {
                        Color::Rgb(60, 200, 120)
                    } else {
                        Color::Rgb(48, 48, 56)
                    };
                    let badge = if member.is_orchestrator {
                        "ORCHESTRATOR"
                    } else {
                        "MEMBER"
                    };
                    let model_label = format!(
                        "{}/{} · {}",
                        member.provider.as_deref().unwrap_or("default"),
                        member.model.as_deref().unwrap_or("default"),
                        member.reasoning_effort
                    );
                    let status_color = match member.status.as_str() {
                        "running" => Color::Rgb(64, 214, 130),
                        "paused" => Color::Rgb(234, 179, 8),
                        "stopped" | "error" => Color::Rgb(244, 63, 94),
                        _ => Color::Rgb(156, 163, 175),
                    };
                    let unread = if member.unread_count > 0 {
                        format!(" · {} unread", member.unread_count)
                    } else {
                        String::new()
                    };
                    let tool_call = member
                        .latest_tool_call
                        .as_deref()
                        .unwrap_or("— no tool call yet");
                    let tool_res = member
                        .latest_tool_result
                        .as_deref()
                        .unwrap_or("— no result yet");

                    let lines = vec![
                        Line::from(vec![
                            Span::styled(
                                format!("[{badge}] "),
                                Style::default().fg(if member.is_orchestrator {
                                    Color::Rgb(120, 160, 255)
                                } else {
                                    Color::Rgb(140, 140, 152)
                                }),
                            ),
                            Span::styled(
                                &member.name,
                                Style::default()
                                    .fg(Color::White)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("  {}  ", member.status.to_uppercase()),
                                Style::default().fg(status_color),
                            ),
                            Span::styled(unread, Style::default().fg(Color::Rgb(234, 179, 8))),
                        ]),
                        Line::from(Span::styled(
                            format!("{} — {}", member.role, member.job),
                            Style::default().fg(Color::Rgb(210, 210, 218)),
                        )),
                        Line::from(Span::styled(
                            model_label,
                            Style::default().fg(Color::Rgb(115, 115, 128)),
                        )),
                        Line::from(""),
                        Line::from(vec![
                            Span::styled("CALL  ", Style::default().fg(Color::Rgb(100, 100, 114))),
                            Span::styled(
                                truncate_single_line(
                                    tool_call,
                                    rect.width.saturating_sub(10) as usize,
                                ),
                                Style::default().fg(Color::Rgb(190, 210, 255)),
                            ),
                        ]),
                        Line::from(vec![
                            Span::styled("RES   ", Style::default().fg(Color::Rgb(100, 100, 114))),
                            Span::styled(
                                truncate_single_line(
                                    tool_res,
                                    rect.width.saturating_sub(10) as usize,
                                ),
                                Style::default().fg(Color::Rgb(155, 225, 175)),
                            ),
                        ]),
                    ];
                    let card = Paragraph::new(lines).wrap(Wrap { trim: true }).block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(border_color))
                            .style(Style::default().bg(Color::Rgb(6, 6, 8))),
                    );
                    f.render_widget(card, *rect);
                    state.card_rects.push((*rect, idx));
                }
            }
        }
    }

    // Floating center input box communicating ONLY with the orchestrator.
    let box_w = area.width.saturating_sub(16).clamp(42, 86);
    let box_h = if state.orch_last_reply.is_empty() {
        3
    } else {
        5
    };
    let box_x = area.x + area.width.saturating_sub(box_w) / 2;
    let box_y = area.y + area.height.saturating_sub(box_h) / 2;
    let float_rect = Rect::new(box_x, box_y, box_w, box_h);
    f.render_widget(Clear, float_rect);

    let orch_name = state
        .manifest
        .members
        .get(state.orchestrator_index())
        .map(|m| m.name.as_str())
        .unwrap_or("orchestrator");
    let mut float_lines = Vec::new();
    if !state.orch_last_reply.is_empty() {
        float_lines.push(Line::from(Span::styled(
            format!(
                " {orch_name}: {}",
                truncate_single_line(&state.orch_last_reply, box_w.saturating_sub(18) as usize)
            ),
            Style::default().fg(Color::Rgb(156, 163, 175)),
        )));
    }
    let prompt_display = if state.input.is_empty() {
        format!(" › Message orchestrator ({orch_name}) — Enter with empty opens selected card")
    } else {
        format!(" › {}▌", state.input)
    };
    float_lines.push(Line::from(Span::styled(
        prompt_display,
        Style::default().fg(if state.input.is_empty() {
            Color::Rgb(130, 130, 144)
        } else {
            Color::White
        }),
    )));

    let float_box = Paragraph::new(float_lines).wrap(Wrap { trim: true }).block(
        Block::default()
            .title(Span::styled(
                format!(" ORCHESTRATOR: {orch_name} "),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::White))
            .style(Style::default().bg(Color::Rgb(0, 0, 0))),
    );
    f.render_widget(float_box, float_rect);

    let footer_msg = state.status_banner.as_deref().unwrap_or(
        "Orchestrator input floats in center · Clicking any profile opens its full conversation",
    );
    let footer = Paragraph::new(Line::from(Span::styled(
        format!(" {footer_msg}"),
        Style::default().fg(Color::Rgb(120, 120, 134)),
    )));
    f.render_widget(footer, chunks[2]);
}

fn draw_member_chat_view(f: &mut Frame, area: Rect, state: &mut TeamTuiState, idx: usize) {
    let Some(member) = state.manifest.members.get(idx).cloned() else {
        return;
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(6)])
        .split(area);

    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            format!(" {} [{}]", member.name, member.role),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  ·  session: {}  ·  thinking: {}  ·  [Esc back to team grid]",
                member_session_id(&state.manifest.name, &member.name),
                member.reasoning_effort
            ),
            Style::default().fg(Color::Rgb(138, 138, 148)),
        ),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Rgb(64, 64, 72))),
    );
    f.render_widget(header, chunks[0]);

    let Some(chat) = state.chat_state.as_mut() else {
        let empty = Paragraph::new(Line::from(Span::styled(
            "No messages in this member's conversation yet. Send a message below.",
            Style::default().fg(Color::Rgb(130, 130, 144)),
        )))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Rgb(42, 42, 48))),
        );
        f.render_widget(empty, chunks[1]);
        return;
    };
    let (provider, model, effort) = state
        .chat_footer
        .clone()
        .unwrap_or_else(|| (String::new(), String::new(), None));
    let snap = TuiLiveSnapshot {
        content: state
            .streaming
            .get(&member.name)
            .cloned()
            .unwrap_or_default(),
        ..Default::default()
    };
    let info = FooterInfo {
        provider: &provider,
        model: &model,
        reasoning_effort: effort,
        approval_level: ApprovalLevel::Ask,
        bypass_armed: None,
        session_id: &member_session_id(&state.manifest.name, &member.name),
        in_flight_tools: &[],
        features: Default::default(),
    };
    render_conversation_in(f, chunks[1], chat, &snap, &info);
}

fn draw_board_overlay(f: &mut Frame, area: Rect, manifest: &TeamManifest, scroll: u16) {
    let w = area.width.saturating_sub(8).min(110);
    let h = area.height.saturating_sub(6).min(36);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    );
    f.render_widget(Clear, rect);

    let board = read_board(&manifest.team_dir);
    let messages = read_messages_log(&manifest.team_dir, 40);
    let mut lines = vec![Line::from(Span::styled(
        "══ BOARD.md ══",
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    ))];
    for line in board.lines() {
        lines.push(Line::from(Span::styled(
            line.to_string(),
            Style::default().fg(Color::Rgb(210, 210, 218)),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "══ RECENT TEAM MESSAGES ══",
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    )));
    if messages.is_empty() {
        lines.push(Line::from(Span::styled(
            "(no messages exchanged yet)",
            Style::default().fg(Color::Rgb(130, 130, 144)),
        )));
    } else {
        for msg in messages {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("[{}] ", msg.kind),
                    Style::default().fg(Color::Rgb(120, 160, 255)),
                ),
                Span::styled(
                    format!("{} -> {}: ", msg.from, msg.to),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(msg.body, Style::default().fg(Color::Rgb(210, 210, 218))),
            ]));
        }
    }

    let overlay = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0))
        .block(
            Block::default()
                .title(" TEAM BOARD & MESSAGES (Esc/m to close · Up/Down scroll) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::White))
                .style(Style::default().bg(Color::Rgb(0, 0, 0))),
        );
    f.render_widget(overlay, rect);
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let single = text.replace(['\n', '\r'], " ");
    let trimmed = single.trim();
    if max_chars <= 3 || trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars - 1).collect();
    format!("{prefix}…")
}
