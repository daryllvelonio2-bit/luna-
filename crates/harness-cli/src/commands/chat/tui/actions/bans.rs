//! Session-scoped shell command bans (`/ban`, `/unban`, and the transcript right-click menu).

use harness_core::HarnessError;

use super::super::super::interactive::state::Env;
use super::super::state::{ActiveModal, SelectAction, TuiState};

fn normalize_pattern(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if (bytes[0] == b'"' && bytes[trimmed.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[trimmed.len() - 1] == b'\'')
        {
            return trimmed[1..trimmed.len() - 1].trim().to_string();
        }
    }
    trimmed.to_string()
}

async fn current_bans(env: &Env<'_>) -> Vec<String> {
    if let Some(bridge) = &env.web_bridge {
        if let Some(bans) = bridge.fetch_command_bans(env.session_id).await {
            return bans;
        }
    }
    env.command_bans.patterns()
}

pub async fn ban_command(env: &mut Env<'_>, st: &mut TuiState, pattern: &str) {
    let pattern = normalize_pattern(pattern);
    if pattern.is_empty() {
        st.selection_notice = Some((
            "Usage: /ban <command or fragment>".to_string(),
            std::time::Instant::now(),
        ));
        return;
    }
    if let Some(bridge) = &env.web_bridge {
        match bridge.ban_command(env.session_id.as_str(), &pattern).await {
            Ok(_) => {}
            Err(error) => {
                env.ui
                    .set_transient_error(Some(format!("Could not ban command: {error}")));
                return;
            }
        }
    } else {
        env.command_bans.ban(&pattern);
    }
    st.selection_notice = Some((
        format!("Banned command: {pattern}"),
        std::time::Instant::now(),
    ));
}

pub async fn unban_command(env: &mut Env<'_>, st: &mut TuiState, pattern: &str) {
    let pattern = normalize_pattern(pattern);
    if pattern.is_empty() {
        return;
    }
    if let Some(bridge) = &env.web_bridge {
        match bridge
            .unban_command(env.session_id.as_str(), &pattern)
            .await
        {
            Ok(_) => {}
            Err(error) => {
                env.ui
                    .set_transient_error(Some(format!("Could not unban command: {error}")));
                return;
            }
        }
    } else if !env.command_bans.unban(&pattern) {
        st.selection_notice = Some((
            format!("No ban matched: {pattern}"),
            std::time::Instant::now(),
        ));
        return;
    }
    st.selection_notice = Some((
        format!("Unbanned command: {pattern}"),
        std::time::Instant::now(),
    ));
}

/// `/ban` (list, pick one to unban), `/ban <fragment>`, and `/unban <fragment>`.
pub async fn handle_ban_slash(
    env: &mut Env<'_>,
    st: &mut TuiState,
    arg: Option<&str>,
) -> Result<(), HarnessError> {
    match arg {
        Some(raw) if !raw.trim().is_empty() => ban_command(env, st, raw).await,
        _ => {
            let bans = current_bans(env).await;
            if bans.is_empty() {
                st.selection_notice = Some((
                    "No commands are banned in this session.".to_string(),
                    std::time::Instant::now(),
                ));
                return Ok(());
            }
            st.modal = ActiveModal::SelectModal {
                title: "Banned Commands — select to unban".to_string(),
                items: bans.clone(),
                selected: 0,
                action: SelectAction::BanListUnban { bans },
            };
        }
    }
    Ok(())
}

/// Open the right-click menu for a running tool call.
pub async fn open_ban_context_menu(env: &mut Env<'_>, st: &mut TuiState, command: String) {
    let command = command.trim().to_string();
    if command.is_empty() {
        return;
    }
    st.modal = ActiveModal::SelectModal {
        title: "Tool call".to_string(),
        items: vec![format!("Ban command: {command}")],
        selected: 0,
        action: SelectAction::BanToolCommand { command },
    };
    let _ = env;
}
