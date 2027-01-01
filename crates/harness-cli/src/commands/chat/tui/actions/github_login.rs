//! Optional GitHub sign-in UI: the launch/`/connect` popup, the code modal while
//! `gh auth login --web` waits for authorization, and the Settings → Socials entry.

use std::sync::atomic::Ordering;

use colored::Colorize;

use crate::commands::github::{self, GhStatus, LoginEvent};

use super::*;

const POPUP_TITLE: &str = "Log in to GitHub? (optional)";
const LOGIN_ITEM: &str = "Log in with GitHub — opens your browser; enables push/pull, repos, PRs";
const SKIP_ITEM: &str = "Not now — Luna works without it";

/// Show the optional GitHub login chooser. `prompted` distinguishes the
/// launch-time prompt (where "Not now" is remembered) from a manual /connect choice.
pub(crate) fn open_github_login_popup(st: &mut TuiState, prompted: bool) {
    st.modal = ActiveModal::SelectModal {
        title: POPUP_TITLE.to_string(),
        items: vec![LOGIN_ITEM.to_string(), SKIP_ITEM.to_string()],
        selected: 0,
        action: SelectAction::GithubLoginPrompt { prompted },
    };
}

/// Remember "Not now" for automatic launch prompts so Luna stops asking.
pub(crate) fn remember_github_prompt_skip() {
    let layers = harness_core::config::process_layers(crate::commands::config::catalog_defaults());
    if let Ok(layers) = layers {
        if let Err(error) =
            harness_core::config::set_in_file(&layers, "github.login_prompt", "false")
        {
            tracing::warn!("could not persist github.login_prompt=false: {error}");
        }
    }
}

/// Dismiss the popup without logging in. Auto-prompt dismissals are remembered so
/// the launch prompt never nags again; manual choices just close.
pub(crate) fn skip_github_login_prompt(env: &Env<'_>, st: &mut TuiState, prompted: bool) {
    st.modal = ActiveModal::None;
    if prompted {
        remember_github_prompt_skip();
    }
    env.ui.emit_above(&format!(
        "{} GitHub login skipped — it stays optional and can be done anytime with `luna github login`, `/connect`, or Settings → Socials.",
        "•".cyan()
    ));
}

/// Handle the popup's Enter choice: 0 starts login, anything else skips.
pub(crate) async fn run_github_login_choice(
    env: &mut Env<'_>,
    st: &mut TuiState,
    prompted: bool,
    choice: usize,
) {
    if choice != 0 {
        skip_github_login_prompt(env, st, prompted);
        return;
    }
    st.modal = ActiveModal::None;
    start_github_login(env, st, GithubLoginOrigin::Prompt).await;
}

/// Start `gh auth login --web` in the background and show the code modal.
/// Used by the popup, `/connect`, and Settings → Socials → GitHub → Sign in.
pub(crate) async fn start_github_login(
    env: &mut Env<'_>,
    st: &mut TuiState,
    origin: GithubLoginOrigin,
) {
    if st.github_login.is_some() {
        if !matches!(st.modal, ActiveModal::GithubLogin { .. }) {
            st.modal = ActiveModal::GithubLogin {
                code: None,
                url: None,
            };
        }
        return;
    }
    match github::start_login() {
        Ok(handle) => {
            st.github_login = Some(GithubLoginRun {
                events: handle.events,
                cancel: handle.cancel,
                origin,
            });
            st.modal = ActiveModal::GithubLogin {
                code: None,
                url: None,
            };
        }
        Err(message) => {
            env.ui
                .emit_above(&format!("{} {message}", "✖".red().bold()));
        }
    }
}

/// Esc on the code modal: kill the waiting `gh` child and close the modal.
pub(crate) fn cancel_github_login(st: &mut TuiState) {
    if let Some(run) = st.github_login.take() {
        run.cancel.store(true, Ordering::Relaxed);
    }
    if matches!(st.modal, ActiveModal::GithubLogin { .. }) {
        st.modal = ActiveModal::None;
    }
}

/// Event-loop handler for messages from the background login thread.
pub(crate) async fn handle_github_login_event(
    env: &mut Env<'_>,
    st: &mut TuiState,
    event: Option<LoginEvent>,
) {
    match event {
        Some(LoginEvent::Code { code, url }) => {
            if let ActiveModal::Onboarding(onboarding) = &mut st.modal {
                onboarding.github_code = Some(code);
                onboarding.github_url = Some(url);
                return;
            }
            if let ActiveModal::GithubLogin {
                code: current_code,
                url: current_url,
                ..
            } = &mut st.modal
            {
                *current_code = Some(code);
                *current_url = Some(url);
            }
        }
        Some(LoginEvent::Done(result)) => {
            let origin = st
                .github_login
                .take()
                .map(|run| run.origin)
                .unwrap_or(GithubLoginOrigin::Prompt);
            if origin == GithubLoginOrigin::Onboarding {
                if let ActiveModal::Onboarding(mut onboarding) =
                    std::mem::replace(&mut st.modal, ActiveModal::None)
                {
                    onboarding.github_waiting = false;
                    onboarding.github_code = None;
                    onboarding.github_url = None;
                    match &result {
                        Ok(status) => {
                            report_login_result(env, status);
                            if let GhStatus::LoggedIn { login } = status {
                                onboarding.github_login = Some(login.clone());
                            }
                            st.modal = ActiveModal::Onboarding(onboarding);
                            crate::commands::chat::tui::onboarding::complete_onboarding(env, st)
                                .await;
                        }
                        Err(message) => {
                            if message != "cancelled" {
                                onboarding.error = Some(message.clone());
                            }
                            st.modal = ActiveModal::Onboarding(onboarding);
                        }
                    }
                }
                return;
            }
            if matches!(st.modal, ActiveModal::GithubLogin { .. }) {
                st.modal = ActiveModal::None;
            }
            match &result {
                Ok(status) => report_login_result(env, status),
                Err(message) if message == "cancelled" => {}
                Err(message) => {
                    env.ui.emit_above(&format!(
                        "{} GitHub login failed: {message}",
                        "✖".red().bold()
                    ));
                }
            }
            if origin == GithubLoginOrigin::Settings {
                let snap =
                    crate::commands::chat::tui::settings_view::build_settings_snapshot_async(
                        env, st,
                    )
                    .await;
                let mut state = crate::commands::chat::tui::settings_view::SettingsState::new(
                    crate::commands::chat::tui::settings_view::SettingsSection::Socials,
                    0,
                    snap,
                );
                state.focus = crate::commands::chat::tui::settings_view::SettingsFocus::Content;
                st.modal = ActiveModal::Settings(state);
            }
        }
        None => {
            st.github_login = None;
            if let ActiveModal::Onboarding(onboarding) = &mut st.modal {
                onboarding.github_waiting = false;
                onboarding.github_code = None;
                onboarding.github_url = None;
                return;
            }
            if matches!(st.modal, ActiveModal::GithubLogin { .. }) {
                st.modal = ActiveModal::None;
            }
        }
    }
}

/// Emit the post-login confirmation line.
pub(crate) fn report_login_result(env: &Env<'_>, status: &GhStatus) {
    match status {
        GhStatus::LoggedIn { login } => {
            env.ui.emit_above(&format!(
                "{} Logged in to GitHub as {} — git push/pull, repositories, PRs, and faster GitHub API calls are ready.",
                "✔".green().bold(),
                format!("@{login}").bold()
            ));
        }
        GhStatus::LoggedOut => {
            env.ui.emit_above(&format!(
                "{} GitHub still reports no login.",
                "✖".red().bold()
            ));
        }
        GhStatus::NotInstalled => {
            env.ui.emit_above(&format!(
                "{} GitHub CLI (gh) is not installed.",
                "✖".red().bold()
            ));
        }
    }
}
