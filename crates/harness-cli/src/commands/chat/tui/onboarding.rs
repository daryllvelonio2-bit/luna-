//! First-run onboarding rendered directly as a TUI experience.
//!
//! Steps run in order: memory core, auto-compact, messaging gateway, notes
//! directory, web access (defaulting to Agent Reach), and optional GitHub auth.
//! Everything is drawn with the TUI palette and borders rather than the legacy
//! line-based CLI onboarding panels.

use colored::Colorize;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use harness_core::config::{self, SearchBackend};
use harness_core::HarnessError;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::interactive::state::Env;
use super::state::{
    ActiveModal, GithubLoginOrigin, GithubLoginRun, OnboardingState, OnboardingStep, TuiState,
};
use super::theme::{
    accent_coral, bg_canvas, bg_elevated, bg_selected, border_subtle, green_ok, red_err, text_dim,
    text_muted, text_primary, yellow_warn,
};
use crate::commands::github::{self, GhStatus};

/// Memory core choices. The first entry is the default.
pub const MEMORY_OPTIONS: [(harness_core::MemoryMode, &str, &str); 2] = [
    (
        harness_core::MemoryMode::Session,
        "Session writer",
        "I save what matters as we talk, before I answer. Every memory is mine to place, and you can tell me to remember something and see it land in the same turn.",
    ),
    (
        harness_core::MemoryMode::Background,
        "Background saver",
        "Separate pass over each finished turn distils the same records afterwards. Replies never wait on a memory write, and my tool calls stay on your task.",
    ),
];

/// Messaging gateway platforms. Index 0 is terminal-only (disabled).
pub const GATEWAY_PLATFORMS: [(&str, &str, &str); 4] = [
    (
        "none",
        "Terminal only (CLI)",
        "Run Luna locally in your terminal. Messaging gateway disabled (default).",
    ),
    (
        "telegram",
        "Telegram Bot",
        "Connect Luna to Telegram via long-polling bot (no public IP or webhook required).",
    ),
    (
        "discord",
        "Discord Bot",
        "Connect Luna to Discord server channels or direct messages using a bot token.",
    ),
    (
        "whatsapp",
        "WhatsApp Cloud",
        "Connect Luna to Meta WhatsApp Cloud API via inbound webhook.",
    ),
];

/// Web access choices. Agent Reach is first and therefore the default.
pub const WEB_OPTIONS: [(SearchBackend, &str, &str); 5] = [
    (
        SearchBackend::AgentReach,
        "Agent Reach (Exa semantic search, free)",
        "Uses Agent Reach / Exa semantic search with zero API key needed. Better snippets and higher reliability than DuckDuckGo; uses the local agent-reach CLI or Exa MCP.",
    ),
    (
        SearchBackend::DuckDuckGo,
        "DuckDuckGo (free, no key)",
        "Searches DuckDuckGo's HTML endpoint. No account, no API key, nothing to sign up for — and no contract either, so the page could change shape without notice.",
    ),
    (
        SearchBackend::Brave,
        "Brave Search API",
        "A documented JSON API with its own index. Needs a key from brave.com/search/api; Luna reads it from an environment variable so it stays out of the config file.",
    ),
    (
        SearchBackend::Tavily,
        "Tavily Search API",
        "Built for agents: each result arrives with extracted page text. Needs a key from tavily.com, read from an environment variable.",
    ),
    (
        SearchBackend::Disabled,
        "No web access",
        "Register neither tool. Luna reads only what you put in front of it — nothing leaves this machine on its behalf.",
    ),
];

impl OnboardingState {
    /// Build the first-run state from the currently resolved config.
    pub fn new(config: &harness_core::Config) -> Self {
        let gateway_platform = GATEWAY_PLATFORMS
            .iter()
            .position(|(key, _, _)| *key == config.gateway.platform)
            .unwrap_or(0);
        let gateway_token = match GATEWAY_PLATFORMS
            .get(gateway_platform)
            .map(|(key, _, _)| *key)
            .unwrap_or("none")
        {
            "telegram" => config.gateway.telegram_bot_token.clone(),
            "discord" => config.gateway.discord_bot_token.clone(),
            "whatsapp" => config.gateway.whatsapp_token.clone(),
            _ => String::new(),
        };
        let notes_dir = if config.paths.notes_dir.as_os_str().is_empty() {
            harness_onboarding::notes_step::default_notes_dir()
                .display()
                .to_string()
        } else {
            config.paths.notes_dir.display().to_string()
        };
        let memory_selected = MEMORY_OPTIONS
            .iter()
            .position(|(mode, _, _)| *mode == config.memory.mode)
            .unwrap_or(0);
        Self {
            step: OnboardingStep::Memory,
            selected: memory_selected,
            editing: false,
            input: String::new(),
            error: None,
            memory: config.memory.mode,
            compact_enabled: config.auto_compact_enabled,
            compact_threshold: config.auto_compact_threshold,
            compact_percent: config
                .auto_compact_percent
                .unwrap_or(harness_core::config::AUTO_COMPACT_DEFAULT_PERCENT),
            compact_turns: config.auto_compact_turns,
            gateway_platform,
            gateway_token,
            notes_dir,
            web_backend: SearchBackend::AgentReach,
            web_api_key_env: String::new(),
            github_login: None,
            github_gh_available: true,
            github_waiting: false,
            github_code: None,
            github_url: None,
        }
    }
}

fn gateway_platform_key(state: &OnboardingState) -> &'static str {
    GATEWAY_PLATFORMS
        .get(state.gateway_platform)
        .map(|(key, _, _)| *key)
        .unwrap_or("none")
}

fn web_selected_index(state: &OnboardingState) -> usize {
    WEB_OPTIONS
        .iter()
        .position(|(backend, _, _)| *backend == state.web_backend)
        .unwrap_or(0)
}

fn auto_compact_row_count(state: &OnboardingState) -> usize {
    if state.compact_enabled {
        5
    } else {
        2
    }
}

fn gateway_row_count(state: &OnboardingState) -> usize {
    if state.gateway_platform == 0 {
        5
    } else {
        6
    }
}

fn web_row_count(state: &OnboardingState) -> usize {
    if state.web_backend.requires_api_key() {
        7
    } else {
        6
    }
}

fn github_row_count(state: &OnboardingState) -> usize {
    if state.github_login.is_some() {
        1
    } else if state.github_gh_available {
        2
    } else {
        1
    }
}

fn current_row_count(state: &OnboardingState) -> usize {
    match state.step {
        OnboardingStep::Memory => MEMORY_OPTIONS.len(),
        OnboardingStep::AutoCompact => auto_compact_row_count(state),
        OnboardingStep::Gateway => gateway_row_count(state),
        OnboardingStep::Notes => 2,
        OnboardingStep::Web => web_row_count(state),
        OnboardingStep::GitHub => github_row_count(state),
    }
}

fn reset_for_step(state: &mut OnboardingState, step: OnboardingStep) {
    state.step = step;
    state.editing = false;
    state.error = None;
    state.input.clear();
    state.selected = match step {
        OnboardingStep::Memory => MEMORY_OPTIONS
            .iter()
            .position(|(mode, _, _)| *mode == state.memory)
            .unwrap_or(0),
        OnboardingStep::Gateway => state.gateway_platform.min(GATEWAY_PLATFORMS.len() - 1),
        OnboardingStep::Web => web_selected_index(state),
        _ => 0,
    };
}

fn start_edit(state: &mut OnboardingState, initial: String) {
    state.editing = true;
    state.input = initial;
    state.error = None;
}

fn parse_threshold_input(raw: &str) -> Result<usize, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if let Some(number) = trimmed.strip_suffix('m') {
        let value = number
            .trim()
            .parse::<f64>()
            .map_err(|_| format!("'{raw}' is not a valid number"))?;
        let tokens = (value * 1_000_000.0).round() as usize;
        if !(config::AUTO_COMPACT_MIN_THRESHOLD..=config::AUTO_COMPACT_MAX_THRESHOLD)
            .contains(&tokens)
        {
            return Err(format!(
                "threshold must be between {} and {} (got {})",
                config::AUTO_COMPACT_MIN_THRESHOLD,
                config::AUTO_COMPACT_MAX_THRESHOLD,
                tokens
            ));
        }
        return Ok(tokens);
    }
    harness_onboarding::compact_step::parse_threshold(raw)
}

fn format_threshold(tokens: usize) -> String {
    if tokens % 1_000_000 == 0 {
        format!("{}M", tokens / 1_000_000)
    } else if tokens % 1_000 == 0 {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

fn commit_edit(state: &mut OnboardingState) {
    match state.step {
        OnboardingStep::AutoCompact => {
            let value = state.input.trim().to_string();
            let result: Result<(), String> = match state.selected {
                1 => match parse_threshold_input(&value) {
                    Ok(parsed) => {
                        state.compact_threshold = parsed;
                        Ok(())
                    }
                    Err(error) => Err(error),
                },
                2 => match harness_onboarding::compact_step::parse_percent(&value) {
                    Ok(parsed) => {
                        state.compact_percent = parsed;
                        Ok(())
                    }
                    Err(error) => Err(error),
                },
                3 => match harness_onboarding::compact_step::parse_turns(&value) {
                    Ok(parsed) => {
                        state.compact_turns = parsed;
                        Ok(())
                    }
                    Err(error) => Err(error),
                },
                _ => Ok(()),
            };
            match result {
                Ok(()) => {
                    state.editing = false;
                    state.error = None;
                }
                Err(error) => state.error = Some(error),
            }
        }
        OnboardingStep::Gateway => {
            state.gateway_token = state.input.trim().to_string();
            state.editing = false;
            state.error = None;
        }
        OnboardingStep::Notes => {
            let path = harness_onboarding::notes_step::parse_path(&state.input);
            match harness_onboarding::notes_step::validate_dir(&path) {
                Ok(()) => {
                    state.notes_dir = path.display().to_string();
                    state.editing = false;
                    state.error = None;
                }
                Err(error) => state.error = Some(error),
            }
        }
        OnboardingStep::Web => {
            let trimmed = state.input.trim();
            state.web_api_key_env = if trimmed.is_empty() {
                state.web_backend.default_api_key_env().to_string()
            } else {
                trimmed.to_string()
            };
            state.editing = false;
            state.error = None;
        }
        _ => {
            state.editing = false;
        }
    }
}

async fn refresh_github_status(state: &mut OnboardingState) {
    match github::status().await {
        GhStatus::LoggedIn { login } => {
            state.github_login = Some(login);
            state.github_gh_available = true;
        }
        GhStatus::LoggedOut => {
            state.github_login = None;
            state.github_gh_available = true;
        }
        GhStatus::NotInstalled => {
            state.github_login = None;
            state.github_gh_available = false;
        }
    }
}

async fn advance_to_next(state: &mut OnboardingState) {
    if let Some(next) = state.step.next() {
        reset_for_step(state, next);
        if next == OnboardingStep::GitHub {
            refresh_github_status(state).await;
        }
    }
}

fn start_onboarding_github_login(state: &mut OnboardingState, st: &mut TuiState) {
    if st.github_login.is_some() {
        state.github_waiting = true;
        return;
    }
    match github::start_login() {
        Ok(handle) => {
            st.github_login = Some(GithubLoginRun {
                events: handle.events,
                cancel: handle.cancel,
                origin: GithubLoginOrigin::Onboarding,
            });
            state.github_waiting = true;
            state.github_code = None;
            state.github_url = None;
            state.error = None;
        }
        Err(message) => {
            state.error = Some(message);
        }
    }
}

/// Persist the onboarding selections, update the live config, and close the flow.
/// Returns `true` when persistence succeeded and the modal can close.
pub(in crate::commands::chat) async fn finish_onboarding(
    env: &mut Env<'_>,
    st: &mut TuiState,
    state: &mut OnboardingState,
    skip: bool,
) -> bool {
    // Stop any login child left waiting.
    if let Some(run) = st.github_login.take() {
        run.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    state.github_waiting = false;
    state.github_code = None;
    state.github_url = None;

    let memory = state.memory;
    let mut notes_path = harness_onboarding::notes_step::parse_path(&state.notes_dir);
    if let Err(error) = harness_onboarding::notes_step::validate_dir(&notes_path) {
        if skip {
            notes_path = harness_onboarding::notes_step::default_notes_dir();
            if let Err(default_error) = harness_onboarding::notes_step::validate_dir(&notes_path) {
                state.error = Some(default_error);
                return false;
            }
        } else {
            reset_for_step(state, OnboardingStep::Notes);
            state.selected = 0;
            state.error = Some(error);
            return false;
        }
    }

    let auto_compact = harness_onboarding::AutoCompactSelection {
        enabled: state.compact_enabled,
        threshold: state.compact_threshold,
        percent: state.compact_percent,
        turns: state.compact_turns,
    };
    let platform = gateway_platform_key(state);
    let gateway = harness_onboarding::GatewaySelection {
        enabled: platform != "none",
        platform: platform.to_string(),
        token: if state.gateway_token.trim().is_empty() {
            None
        } else {
            Some(state.gateway_token.trim().to_string())
        },
    };
    let backend = state.web_backend;
    let web = harness_onboarding::WebSelection {
        enabled: backend != SearchBackend::Disabled,
        backend,
        api_key_env: if backend.requires_api_key() {
            let name = state.web_api_key_env.trim();
            Some(if name.is_empty() {
                backend.default_api_key_env().to_string()
            } else {
                name.to_string()
            })
        } else {
            None
        },
    };

    let layers = match config::process_layers(crate::commands::config::catalog_defaults()) {
        Ok(layers) => layers,
        Err(error) => {
            state.error = Some(format!("Could not load config: {error}"));
            return false;
        }
    };
    if let Err(error) = harness_onboarding::persist_tui_onboarding(
        &layers,
        memory,
        &notes_path,
        &auto_compact,
        &gateway,
        &web,
    ) {
        state.error = Some(format!("Could not save setup: {error}"));
        return false;
    }

    // Reflect the choices immediately in the live session config.
    env.config.memory.mode = memory;
    env.config.paths.notes_dir = notes_path.clone();
    env.config.auto_compact_enabled = auto_compact.enabled;
    env.config.auto_compact_threshold = auto_compact.threshold;
    env.config.auto_compact_percent = Some(auto_compact.percent);
    env.config.auto_compact_turns = auto_compact.turns;
    env.config.gateway.enabled = gateway.enabled;
    env.config.gateway.platform = gateway.platform.clone();
    if let Some(token) = &gateway.token {
        match platform {
            "telegram" => env.config.gateway.telegram_bot_token = token.clone(),
            "discord" => env.config.gateway.discord_bot_token = token.clone(),
            "whatsapp" => env.config.gateway.whatsapp_token = token.clone(),
            _ => {}
        }
    }
    env.config.tools.web.enabled = web.enabled;
    env.config.tools.web.search_backend = web.backend;
    env.config.tools.web.search_api_key_env = web.api_key_env.clone().unwrap_or_default();
    env.config.first_run = false;

    st.modal = ActiveModal::None;
    let memory_label = match memory {
        harness_core::MemoryMode::Session => "Session writer",
        harness_core::MemoryMode::Background => "Background saver",
    };
    let compact_label = if auto_compact.enabled {
        format!(
            "Enabled (threshold {}, compact {}%)",
            format_threshold(auto_compact.threshold),
            auto_compact.percent
        )
    } else {
        "Disabled".to_string()
    };
    let gateway_label = if gateway.enabled {
        gateway.platform.clone()
    } else {
        "Terminal only".to_string()
    };
    let web_label = if web.enabled {
        web.backend.as_str().to_string()
    } else {
        "off".to_string()
    };
    let github_label = match &state.github_login {
        Some(login) => format!("@{login}"),
        None => "skipped (optional)".to_string(),
    };
    env.ui.emit_above(&format!(
        "{} Setup complete — memory: {} · auto-compact: {} · gateway: {} · notes: {} · web: {} · GitHub: {}",
        "✔".green().bold(),
        memory_label,
        compact_label,
        gateway_label,
        notes_path.display(),
        web_label,
        github_label
    ));
    true
}

/// Called by the GitHub login event handler after a successful onboarding sign-in.
pub(in crate::commands::chat) async fn complete_onboarding(env: &mut Env<'_>, st: &mut TuiState) {
    let mut state = match std::mem::replace(&mut st.modal, ActiveModal::None) {
        ActiveModal::Onboarding(state) => *state,
        other => {
            st.modal = other;
            return;
        }
    };
    if !finish_onboarding(env, st, &mut state, false).await {
        st.modal = ActiveModal::Onboarding(Box::new(state));
    }
}

/// Handle one key press inside the full-screen onboarding flow.
/// Returns `true` while the onboarding modal should stay open.
pub(in crate::commands::chat) async fn handle_onboarding_key(
    env: &mut Env<'_>,
    st: &mut TuiState,
    state: &mut OnboardingState,
    key: KeyEvent,
) -> Result<bool, HarnessError> {
    if state.github_waiting {
        match key.code {
            KeyCode::Enter => {
                if let Some(url) = &state.github_url {
                    github::open_browser(url);
                }
            }
            KeyCode::Esc => {
                if let Some(run) = st.github_login.take() {
                    run.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                state.github_waiting = false;
                state.github_code = None;
                state.github_url = None;
                state.error = None;
            }
            _ => {}
        }
        return Ok(true);
    }

    if state.editing {
        match key.code {
            KeyCode::Esc => {
                state.editing = false;
                state.input.clear();
                state.error = None;
            }
            KeyCode::Enter => commit_edit(state),
            KeyCode::Backspace => {
                state.input.pop();
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                state.input.push(c);
            }
            _ => {}
        }
        return Ok(true);
    }

    match key.code {
        KeyCode::Esc => {
            let done = finish_onboarding(env, st, state, true).await;
            return Ok(!done);
        }
        KeyCode::Left => {
            if let Some(prev) = state.step.prev() {
                reset_for_step(state, prev);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            let count = current_row_count(state);
            if count > 0 {
                state.selected = if state.selected == 0 {
                    count - 1
                } else {
                    state.selected - 1
                };
                state.error = None;
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let count = current_row_count(state);
            if count > 0 {
                state.selected = (state.selected + 1) % count;
                state.error = None;
            }
        }
        KeyCode::Char(' ') => {
            if state.step == OnboardingStep::AutoCompact && state.selected == 0 {
                state.compact_enabled = !state.compact_enabled;
                let count = auto_compact_row_count(state);
                if state.selected >= count {
                    state.selected = count - 1;
                }
                state.error = None;
            }
        }
        KeyCode::Enter => {
            if activate_selected(env, st, state).await {
                return Ok(false);
            }
        }
        _ => {}
    }
    Ok(true)
}

async fn activate_selected(
    env: &mut Env<'_>,
    st: &mut TuiState,
    state: &mut OnboardingState,
) -> bool {
    match state.step {
        OnboardingStep::Memory => {
            if let Some((mode, _, _)) = MEMORY_OPTIONS.get(state.selected) {
                state.memory = *mode;
                advance_to_next(state).await;
            }
            false
        }
        OnboardingStep::AutoCompact => {
            if state.selected == 0 {
                state.compact_enabled = !state.compact_enabled;
                let count = auto_compact_row_count(state);
                if state.selected >= count {
                    state.selected = count - 1;
                }
                state.error = None;
            } else if !state.compact_enabled {
                advance_to_next(state).await;
            } else {
                match state.selected {
                    1 => start_edit(state, state.compact_threshold.to_string()),
                    2 => start_edit(state, state.compact_percent.to_string()),
                    3 => start_edit(state, state.compact_turns.to_string()),
                    4 => advance_to_next(state).await,
                    _ => {}
                }
            }
            false
        }
        OnboardingStep::Gateway => {
            let continue_idx = gateway_row_count(state) - 1;
            if state.selected < GATEWAY_PLATFORMS.len() {
                state.gateway_platform = state.selected;
                state.error = None;
            } else if state.selected == continue_idx {
                advance_to_next(state).await;
            } else if state.gateway_platform != 0 && state.selected == 4 {
                start_edit(state, state.gateway_token.clone());
            }
            false
        }
        OnboardingStep::Notes => {
            if state.selected == 0 {
                let initial = if state.notes_dir.trim().is_empty() {
                    harness_onboarding::notes_step::default_notes_dir()
                        .display()
                        .to_string()
                } else {
                    state.notes_dir.clone()
                };
                start_edit(state, initial);
            } else {
                let path = harness_onboarding::notes_step::parse_path(&state.notes_dir);
                match harness_onboarding::notes_step::validate_dir(&path) {
                    Ok(()) => {
                        state.notes_dir = path.display().to_string();
                        state.error = None;
                        advance_to_next(state).await;
                    }
                    Err(error) => state.error = Some(error),
                }
            }
            false
        }
        OnboardingStep::Web => {
            let continue_idx = web_row_count(state) - 1;
            if state.selected < WEB_OPTIONS.len() {
                let (backend, _, _) = WEB_OPTIONS[state.selected];
                state.web_backend = backend;
                if backend.requires_api_key() {
                    let default_env = backend.default_api_key_env();
                    let is_known_default = WEB_OPTIONS.iter().any(|(other, _, _)| {
                        other.requires_api_key()
                            && other.default_api_key_env() == state.web_api_key_env
                    });
                    if state.web_api_key_env.trim().is_empty() || is_known_default {
                        state.web_api_key_env = default_env.to_string();
                    }
                } else {
                    state.web_api_key_env.clear();
                }
                state.error = None;
            } else if state.selected == continue_idx {
                if state.web_backend.requires_api_key() && state.web_api_key_env.trim().is_empty() {
                    state.web_api_key_env = state.web_backend.default_api_key_env().to_string();
                }
                advance_to_next(state).await;
            } else if state.selected == 5 && state.web_backend.requires_api_key() {
                let initial = if state.web_api_key_env.trim().is_empty() {
                    state.web_backend.default_api_key_env().to_string()
                } else {
                    state.web_api_key_env.clone()
                };
                start_edit(state, initial);
            }
            false
        }
        OnboardingStep::GitHub => {
            if state.github_login.is_some() {
                return finish_onboarding(env, st, state, false).await;
            }
            if state.github_gh_available {
                match state.selected {
                    0 => start_onboarding_github_login(state, st),
                    1 => return finish_onboarding(env, st, state, false).await,
                    _ => {}
                }
            } else {
                return finish_onboarding(env, st, state, false).await;
            }
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(12);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.width() + 1 + word.width() <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn push_wrapped(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    width: usize,
    indent: usize,
    fg: Color,
    bg: Color,
) {
    let available = width.saturating_sub(indent).max(12);
    for part in wrap_words(text, available) {
        lines.push(Line::from(Span::styled(
            format!("{}{}", " ".repeat(indent), part),
            Style::default().fg(fg).bg(bg),
        )));
    }
}

fn option_line(label: &str, selected: bool, width: usize, badge: Option<&str>) -> Line<'static> {
    let bg = if selected {
        bg_selected()
    } else {
        bg_elevated()
    };
    let marker_bg = bg;
    let marker = if selected { " ▸ " } else { "   " };
    let marker_style = Style::default()
        .fg(if selected { accent_coral() } else { text_dim() })
        .bg(marker_bg)
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default()
        .fg(text_primary())
        .bg(bg)
        .add_modifier(if selected {
            Modifier::BOLD
        } else {
            Modifier::empty()
        });
    let mut spans = vec![
        Span::styled(marker.to_string(), marker_style),
        Span::styled(label.to_string(), label_style),
    ];
    let mut used = 3 + label.width();
    if let Some(badge) = badge {
        let badge_text = format!("  {badge}");
        used += badge_text.width();
        spans.push(Span::styled(
            badge_text,
            Style::default()
                .fg(if selected { accent_coral() } else { text_dim() })
                .bg(bg),
        ));
    }
    if width > used {
        spans.push(Span::styled(
            " ".repeat(width - used),
            Style::default().bg(bg),
        ));
    }
    Line::from(spans)
}

fn field_line(
    label: &str,
    value: &str,
    selected: bool,
    editing: bool,
    width: usize,
) -> Line<'static> {
    let bg = if selected {
        bg_selected()
    } else {
        bg_elevated()
    };
    let marker = if selected { " ▸ " } else { "   " };
    let marker_style = Style::default()
        .fg(if selected { accent_coral() } else { text_dim() })
        .bg(bg)
        .add_modifier(Modifier::BOLD);
    let label_text = format!("{label:<24}");
    let label_style = Style::default().fg(text_muted()).bg(bg);
    let value_style = Style::default()
        .fg(if editing {
            accent_coral()
        } else {
            text_primary()
        })
        .bg(bg)
        .add_modifier(if editing || selected {
            Modifier::BOLD
        } else {
            Modifier::empty()
        });
    let mut spans = vec![
        Span::styled(marker.to_string(), marker_style),
        Span::styled(label_text.clone(), label_style),
        Span::styled(value.to_string(), value_style),
    ];
    let used = 3 + label_text.width() + value.width();
    if width > used {
        spans.push(Span::styled(
            " ".repeat(width - used),
            Style::default().bg(bg),
        ));
    }
    Line::from(spans)
}

/// Draw the full-screen first-run onboarding card.
pub(crate) fn render_onboarding_screen(frame: &mut Frame, area: Rect, state: &OnboardingState) {
    let canvas = bg_canvas();
    let card_bg = bg_elevated();
    frame.render_widget(Block::default().style(Style::default().bg(canvas)), area);

    if area.width < 48 || area.height < 14 {
        let msg = "Resize the terminal to continue setup (Esc to skip)";
        let x = area.x + area.width.saturating_sub(msg.len() as u16) / 2;
        let y = area.y + area.height / 2;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                msg,
                Style::default().fg(text_primary()).bg(canvas),
            ))),
            Rect::new(x, y, msg.len() as u16, 1),
        );
        return;
    }

    let card_w = area.width.saturating_sub(4).min(96);
    let card_h = area.height.saturating_sub(2).min(34);
    let x = area.x + area.width.saturating_sub(card_w) / 2;
    let y = area.y + area.height.saturating_sub(card_h) / 2;
    let card = Rect::new(x, y, card_w, card_h);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_subtle()).bg(card_bg))
        .style(Style::default().bg(card_bg));
    let inner = block.inner(card);
    frame.render_widget(block, card);
    if inner.width < 24 || inner.height < 6 {
        return;
    }
    let width = inner.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    let left_text = " 🌙  Luna setup";
    let right_text = format!(
        "Step {} of {} ",
        state.step.index() + 1,
        OnboardingStep::ALL.len()
    );
    let pad = width.saturating_sub(left_text.width() + right_text.width());
    lines.push(Line::from(vec![
        Span::styled(
            left_text.to_string(),
            Style::default()
                .fg(accent_coral())
                .bg(card_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ".repeat(pad), Style::default().bg(card_bg)),
        Span::styled(right_text, Style::default().fg(text_muted()).bg(card_bg)),
    ]));

    let mut progress = vec![Span::styled(" ", Style::default().bg(card_bg))];
    for (index, step) in OnboardingStep::ALL.iter().enumerate() {
        let current = *step == state.step;
        let done = index < state.step.index();
        let (glyph, color) = if current {
            ("●", accent_coral())
        } else if done {
            ("✓", green_ok())
        } else {
            ("○", text_dim())
        };
        progress.push(Span::styled(
            glyph.to_string(),
            Style::default()
                .fg(color)
                .bg(card_bg)
                .add_modifier(if current {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ));
        if index + 1 < OnboardingStep::ALL.len() {
            progress.push(Span::styled("  ", Style::default().bg(card_bg)));
        }
    }
    progress.push(Span::styled("   ", Style::default().bg(card_bg)));
    progress.push(Span::styled(
        state.step.label().to_string(),
        Style::default()
            .fg(text_primary())
            .bg(card_bg)
            .add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::from(progress));
    lines.push(Line::from(Span::styled(
        "─".repeat(width),
        Style::default().fg(border_subtle()).bg(card_bg),
    )));
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        format!(" {} ", state.step.label()),
        Style::default()
            .fg(accent_coral())
            .bg(card_bg)
            .add_modifier(Modifier::BOLD),
    )));
    push_wrapped(
        &mut lines,
        state.step.caption(),
        width,
        1,
        text_muted(),
        card_bg,
    );
    lines.push(Line::default());

    match state.step {
        OnboardingStep::Memory => {
            for (index, (mode, name, detail)) in MEMORY_OPTIONS.iter().enumerate() {
                let selected = index == state.selected;
                let badge = if index == 0 {
                    Some("default")
                } else if *mode == state.memory {
                    Some("current")
                } else {
                    None
                };
                lines.push(option_line(name, selected, width, badge));
                if selected {
                    push_wrapped(&mut lines, detail, width, 5, text_muted(), card_bg);
                    lines.push(Line::default());
                }
            }
        }
        OnboardingStep::AutoCompact => {
            let toggle = if state.compact_enabled {
                "Auto-compaction   [enabled]"
            } else {
                "Auto-compaction   [disabled]"
            };
            lines.push(option_line(
                toggle,
                state.selected == 0,
                width,
                Some("space toggles"),
            ));
            if state.compact_enabled {
                let threshold = if state.selected == 1 && state.editing {
                    format!("{}▏", state.input)
                } else {
                    format_threshold(state.compact_threshold)
                };
                lines.push(field_line(
                    "Token threshold",
                    &threshold,
                    state.selected == 1,
                    state.selected == 1 && state.editing,
                    width,
                ));
                let percent = if state.selected == 2 && state.editing {
                    format!("{}▏", state.input)
                } else {
                    format!("{}%", state.compact_percent)
                };
                lines.push(field_line(
                    "Context to compact",
                    &percent,
                    state.selected == 2,
                    state.selected == 2 && state.editing,
                    width,
                ));
                let turns = if state.selected == 3 && state.editing {
                    format!("{}▏", state.input)
                } else {
                    state.compact_turns.to_string()
                };
                lines.push(field_line(
                    "Recent turns kept",
                    &turns,
                    state.selected == 3,
                    state.selected == 3 && state.editing,
                    width,
                ));
                lines.push(option_line("→ Continue", state.selected == 4, width, None));
                let detail = match state.selected {
                    0 => "When transcript tokens cross the threshold, older turns are folded into a summary and the newest turns stay verbatim.",
                    1 => "Trigger point in tokens (100k–1M). Accepts values like 500k or 1M.",
                    2 => "Percentage of transcript context folded into the summary (1–90%).",
                    3 => "Number of newest turns kept verbatim in each fold.",
                    4 => "Continue to the messaging gateway.",
                    _ => "",
                };
                push_wrapped(&mut lines, detail, width, 1, text_muted(), card_bg);
            } else {
                lines.push(option_line("→ Continue", state.selected == 1, width, None));
                push_wrapped(
                    &mut lines,
                    "Context runs unbounded without automatic turn compaction.",
                    width,
                    1,
                    text_muted(),
                    card_bg,
                );
            }
        }
        OnboardingStep::Gateway => {
            for (index, (_, name, detail)) in GATEWAY_PLATFORMS.iter().enumerate() {
                let selected = index == state.selected;
                lines.push(option_line(
                    name,
                    selected,
                    width,
                    if index == 0 { Some("default") } else { None },
                ));
                if selected {
                    push_wrapped(&mut lines, detail, width, 5, text_muted(), card_bg);
                }
            }
            if state.gateway_platform != 0 {
                let token_row = state.selected == 4;
                let token = if token_row && state.editing {
                    format!("{}▏", state.input)
                } else if state.gateway_token.is_empty() {
                    "(not set — optional)".to_string()
                } else {
                    "••••••••".to_string()
                };
                lines.push(field_line(
                    "Bot token",
                    &token,
                    token_row,
                    token_row && state.editing,
                    width,
                ));
                if token_row {
                    push_wrapped(
                        &mut lines,
                        "You can leave this blank and configure it later.",
                        width,
                        5,
                        text_muted(),
                        card_bg,
                    );
                }
            }
            let continue_idx = gateway_row_count(state) - 1;
            lines.push(option_line(
                "→ Continue",
                state.selected == continue_idx,
                width,
                None,
            ));
        }
        OnboardingStep::Notes => {
            let path_row = state.selected == 0;
            let path_text = if path_row && state.editing {
                format!("{}▏", state.input)
            } else if state.notes_dir.trim().is_empty() {
                "(default) ~/.luna/notes".to_string()
            } else {
                state.notes_dir.clone()
            };
            lines.push(field_line(
                "Directory",
                &path_text,
                path_row,
                path_row && state.editing,
                width,
            ));
            lines.push(option_line("→ Continue", state.selected == 1, width, None));
            push_wrapped(
                &mut lines,
                "Notes are stored as standalone .md files with YAML front-matter metadata. The folder is created if missing.",
                width,
                1,
                text_muted(),
                card_bg,
            );
        }
        OnboardingStep::Web => {
            for (index, (_, name, detail)) in WEB_OPTIONS.iter().enumerate() {
                let selected = index == state.selected;
                lines.push(option_line(
                    name,
                    selected,
                    width,
                    if index == 0 { Some("default") } else { None },
                ));
                if selected {
                    push_wrapped(&mut lines, detail, width, 5, text_muted(), card_bg);
                }
            }
            if state.web_backend.requires_api_key() {
                let key_row = state.selected == 5;
                let default_env = state.web_backend.default_api_key_env();
                let value = if key_row && state.editing {
                    format!("{}▏", state.input)
                } else if state.web_api_key_env.trim().is_empty() {
                    format!("(default) {default_env}")
                } else {
                    state.web_api_key_env.clone()
                };
                lines.push(field_line(
                    "API key env var",
                    &value,
                    key_row,
                    key_row && state.editing,
                    width,
                ));
                let env_name = if state.web_api_key_env.trim().is_empty() {
                    default_env
                } else {
                    state.web_api_key_env.trim()
                };
                let present = std::env::var(env_name)
                    .map(|item| !item.trim().is_empty())
                    .unwrap_or(false);
                let notice = if present {
                    format!("${env_name} is set — web_search will use it.")
                } else {
                    format!(
                        "Set ${env_name} in your environment before using web_search; the key itself is never written to config."
                    )
                };
                push_wrapped(
                    &mut lines,
                    &notice,
                    width,
                    5,
                    if present { green_ok() } else { yellow_warn() },
                    card_bg,
                );
            }
            let continue_idx = web_row_count(state) - 1;
            lines.push(option_line(
                "→ Continue",
                state.selected == continue_idx,
                width,
                None,
            ));
        }
        OnboardingStep::GitHub => {
            if let Some(login) = &state.github_login {
                push_wrapped(
                    &mut lines,
                    &format!("Signed in as @{login}."),
                    width,
                    1,
                    green_ok(),
                    card_bg,
                );
                lines.push(Line::default());
                lines.push(option_line("→ Continue", state.selected == 0, width, None));
            } else if state.github_waiting {
                lines.push(Line::from(Span::styled(
                    " Waiting for browser authorization…",
                    Style::default()
                        .fg(yellow_warn())
                        .bg(card_bg)
                        .add_modifier(Modifier::BOLD),
                )));
                lines.push(Line::default());
                let url_text = state
                    .github_url
                    .clone()
                    .unwrap_or_else(|| github::DEVICE_LOGIN_URL.to_string());
                push_wrapped(
                    &mut lines,
                    &format!("1. Open: {url_text}"),
                    width,
                    1,
                    text_primary(),
                    card_bg,
                );
                let code_text = state
                    .github_code
                    .clone()
                    .unwrap_or_else(|| "Starting…".to_string());
                push_wrapped(
                    &mut lines,
                    &format!("2. Enter code: {code_text}"),
                    width,
                    1,
                    accent_coral(),
                    card_bg,
                );
                lines.push(Line::default());
                push_wrapped(
                    &mut lines,
                    "Press Enter to reopen the browser, or Esc to cancel sign-in.",
                    width,
                    1,
                    text_muted(),
                    card_bg,
                );
            } else if state.github_gh_available {
                lines.push(option_line(
                    "Sign in with GitHub",
                    state.selected == 0,
                    width,
                    None,
                ));
                if state.selected == 0 {
                    push_wrapped(
                        &mut lines,
                        "Opens your browser and shows a one-time code here. Enables git push/pull, repositories, PRs, and GitHub tools.",
                        width,
                        5,
                        text_muted(),
                        card_bg,
                    );
                }
                lines.push(option_line(
                    "Skip for now",
                    state.selected == 1,
                    width,
                    None,
                ));
                if state.selected == 1 {
                    push_wrapped(
                        &mut lines,
                        "Optional — Luna works without GitHub. You can sign in later from Settings → Socials.",
                        width,
                        5,
                        text_muted(),
                        card_bg,
                    );
                }
            } else {
                push_wrapped(
                    &mut lines,
                    "GitHub CLI (gh) is not installed on this machine.",
                    width,
                    1,
                    yellow_warn(),
                    card_bg,
                );
                push_wrapped(
                    &mut lines,
                    "Install it from https://cli.github.com, then sign in later from Settings → Socials or `/connect`.",
                    width,
                    1,
                    text_muted(),
                    card_bg,
                );
                lines.push(Line::default());
                lines.push(option_line(
                    "Skip for now",
                    state.selected == 0,
                    width,
                    None,
                ));
            }
        }
    }

    if let Some(error) = &state.error {
        lines.push(Line::default());
        push_wrapped(
            &mut lines,
            &format!("✖ {error}"),
            width,
            1,
            red_err(),
            card_bg,
        );
    }
    lines.push(Line::default());
    let hint = if state.github_waiting {
        " enter open browser · esc cancel login"
    } else if state.editing {
        " enter save · esc cancel edit · backspace delete"
    } else {
        " ↑↓ move · enter select/continue/edit · ← back · esc skip setup"
    };
    lines.push(Line::from(Span::styled(
        hint.to_string(),
        Style::default().fg(text_dim()).bg(card_bg),
    )));

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(card_bg)),
        inner,
    );
}
