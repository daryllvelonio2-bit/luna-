//! Keyboard and mouse input handlers for the full-screen TUI Settings view.

use colored::Colorize;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use harness_core::{HarnessError, MemoryMode, ThemeMode, ThemeVariant};

use super::super::super::interactive::state::{Env, Flow};
use super::super::actions::{
    apply_memory_mode_choice, apply_update_from_popup, open_memory_cards_submenu,
    open_provider_picker_for, open_settings_voice_menu, show_text_modal, toggle_settings_main_item,
};
use super::super::state::{ActiveModal, ModelTarget, SelectAction, TuiState};
use super::registry::{all_sections, build_page, page_row_at, page_row_count};
use super::{
    build_settings_snapshot, SettingsAction, SettingsFocus, SettingsHitTarget, SettingsSection,
    SettingsState,
};
use crate::commands::chat::commands::{format_settings_summary, handle_settings_command};

/// Handle one keystroke while `ActiveModal::Settings` owns input.
pub(in crate::commands::chat) async fn handle_settings_key(
    env: &mut Env<'_>,
    st: &mut TuiState,
    mut state: SettingsState,
    key: KeyEvent,
) -> Result<Flow, HarnessError> {
    // Ctrl+C quits chat? No, let Esc close settings safely; Ctrl+F focuses search.
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('f' | 'F'))
    {
        state.focus = SettingsFocus::Search;
        st.modal = ActiveModal::Settings(state);
        return Ok(Flow::Continue);
    }

    match state.focus {
        SettingsFocus::Search => {
            match key.code {
                KeyCode::Esc => {
                    if !state.query.is_empty() {
                        state.query.clear();
                        state.selected_row = 0;
                        state.scroll = 0;
                    } else {
                        state.focus = SettingsFocus::Nav;
                    }
                }
                KeyCode::Enter | KeyCode::Down => {
                    state.focus = SettingsFocus::Content;
                    state.selected_row = 0;
                    state.scroll = 0;
                }
                KeyCode::Tab => {
                    state.focus = SettingsFocus::Content;
                }
                KeyCode::BackTab => {
                    state.focus = SettingsFocus::Nav;
                }
                KeyCode::Backspace => {
                    state.query.pop();
                    state.selected_row = 0;
                    state.scroll = 0;
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    state.query.push(c);
                    state.selected_row = 0;
                    state.scroll = 0;
                }
                _ => {}
            }
            st.modal = ActiveModal::Settings(state);
            Ok(Flow::Continue)
        }
        SettingsFocus::Nav => {
            let sections = all_sections();
            let cur_idx = sections
                .iter()
                .position(|&s| s == state.section)
                .unwrap_or(0);
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    st.modal = ActiveModal::None;
                    return Ok(Flow::Continue);
                }
                KeyCode::Char('/') => {
                    state.focus = SettingsFocus::Search;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let next = if cur_idx == 0 {
                        sections.len() - 1
                    } else {
                        cur_idx - 1
                    };
                    state.section = sections[next];
                    state.query.clear();
                    state.selected_row = 0;
                    state.scroll = 0;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    state.section = sections[(cur_idx + 1) % sections.len()];
                    state.query.clear();
                    state.selected_row = 0;
                    state.scroll = 0;
                }
                KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter | KeyCode::Tab => {
                    state.focus = SettingsFocus::Content;
                    state.selected_row = 0;
                    state.scroll = 0;
                }
                _ => {}
            }
            st.modal = ActiveModal::Settings(state);
            Ok(Flow::Continue)
        }
        SettingsFocus::Content => {
            let page = build_page(state.section, &state.snapshot, &state.query);
            let count = page_row_count(&page);
            if count > 0 {
                state.selected_row = state.selected_row.min(count - 1);
            }
            match key.code {
                KeyCode::Esc => {
                    if !state.query.is_empty() {
                        state.query.clear();
                        state.selected_row = 0;
                        state.scroll = 0;
                        state.focus = SettingsFocus::Nav;
                    } else {
                        st.modal = ActiveModal::None;
                        return Ok(Flow::Continue);
                    }
                }
                KeyCode::Char('/') => {
                    state.focus = SettingsFocus::Search;
                }
                KeyCode::BackTab => {
                    state.focus = SettingsFocus::Nav;
                }
                KeyCode::Tab => {
                    state.focus = SettingsFocus::Nav;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if count > 0 {
                        state.selected_row = if state.selected_row == 0 {
                            count - 1
                        } else {
                            state.selected_row - 1
                        };
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if count > 0 {
                        state.selected_row = (state.selected_row + 1) % count;
                    }
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    if let Some(row) = page_row_at(&page, state.selected_row) {
                        if let Some(action) = row.step_action {
                            st.modal = ActiveModal::Settings(state);
                            execute_settings_action(env, st, action).await;
                            return Ok(Flow::Continue);
                        }
                    }
                    state.focus = SettingsFocus::Nav;
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if let Some(row) = page_row_at(&page, state.selected_row) {
                        if let Some(action) = row.step_action {
                            st.modal = ActiveModal::Settings(state);
                            execute_settings_action(env, st, action).await;
                            return Ok(Flow::Continue);
                        }
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if let Some(row) = page_row_at(&page, state.selected_row) {
                        let action = row.action;
                        st.modal = ActiveModal::Settings(state);
                        execute_settings_action(env, st, action).await;
                        return Ok(Flow::Continue);
                    }
                }
                _ => {}
            }
            st.modal = ActiveModal::Settings(state);
            Ok(Flow::Continue)
        }
    }
}

/// Handle a left mouse click inside `ActiveModal::Settings`.
pub(in crate::commands::chat) async fn handle_settings_click(
    env: &mut Env<'_>,
    st: &mut TuiState,
    x: u16,
    y: u16,
) {
    let hit = st
        .settings_hit_boxes
        .iter()
        .rev()
        .find(|hb| {
            x >= hb.rect.x
                && x < hb.rect.x + hb.rect.width
                && y >= hb.rect.y
                && y < hb.rect.y + hb.rect.height
        })
        .map(|hb| hb.target.clone());

    let Some(target) = hit else {
        return;
    };

    match target {
        SettingsHitTarget::Close => {
            st.modal = ActiveModal::None;
        }
        SettingsHitTarget::Search => {
            if let ActiveModal::Settings(ref mut s) = st.modal {
                s.focus = SettingsFocus::Search;
            }
        }
        SettingsHitTarget::Nav(sec) => {
            if let ActiveModal::Settings(ref mut s) = st.modal {
                s.section = sec;
                s.query.clear();
                s.selected_row = 0;
                s.scroll = 0;
                s.focus = SettingsFocus::Nav;
            }
        }
        SettingsHitTarget::RightLink => {
            execute_settings_action(env, st, SettingsAction::ViewSettingsSummary).await;
        }
        SettingsHitTarget::PreviewCard(row_idx, action) => {
            if let ActiveModal::Settings(ref mut s) = st.modal {
                s.focus = SettingsFocus::Content;
                s.selected_row = row_idx;
            }
            execute_settings_action(env, st, action).await;
        }
        SettingsHitTarget::Row(row_idx) => {
            let action = if let ActiveModal::Settings(ref mut s) = st.modal {
                s.focus = SettingsFocus::Content;
                s.selected_row = row_idx;
                let page = build_page(s.section, &s.snapshot, &s.query);
                page_row_at(&page, row_idx).map(|r| r.action)
            } else {
                None
            };
            if let Some(action) = action {
                execute_settings_action(env, st, action).await;
            }
        }
    }
}

/// Apply one settings action and keep `ActiveModal::Settings` updated in place
/// (unless the action intentionally opens a sub-picker or closes Settings).
pub(in crate::commands::chat) async fn execute_settings_action(
    env: &mut Env<'_>,
    st: &mut TuiState,
    action: SettingsAction,
) {
    // Remember current view state so actions that delegate to legacy helpers
    // restore the exact section, focus, search query, and scroll offset.
    let saved = match &st.modal {
        ActiveModal::Settings(s) => Some((
            s.section,
            s.focus,
            s.query.clone(),
            s.selected_row,
            s.scroll,
        )),
        _ => None,
    };

    let restore =
        |env: &Env<'_>,
         st: &mut TuiState,
         saved: Option<(SettingsSection, SettingsFocus, String, usize, usize)>| {
            if let Some((section, focus, query, selected_row, scroll)) = saved {
                let mut next =
                    SettingsState::new(section, selected_row, build_settings_snapshot(env, st));
                next.focus = focus;
                next.query = query;
                next.scroll = scroll;
                st.modal = ActiveModal::Settings(next);
            }
        };

    match action {
        SettingsAction::None => {}
        SettingsAction::SetTheme(mode) => {
            let arg = format!("theme {}", mode.label());
            apply_display_arg(env, st, &arg, true).await;
            restore(env, st, saved);
        }
        SettingsAction::CycleTheme => {
            let next = match env.config.display.theme {
                ThemeMode::Dark => ThemeMode::Light,
                ThemeMode::Light => ThemeMode::Transparent,
                ThemeMode::Transparent => ThemeMode::Dark,
            };
            let arg = format!("theme {}", next.label());
            apply_display_arg(env, st, &arg, true).await;
            restore(env, st, saved);
        }
        SettingsAction::CycleThemeVariant => {
            let next = match env.config.display.theme_variant {
                ThemeVariant::Default => ThemeVariant::Colourful,
                ThemeVariant::Colourful => ThemeVariant::Default,
            };
            let arg = format!("theme-variant {}", next.label());
            apply_display_arg(env, st, &arg, true).await;
            restore(env, st, saved);
        }
        SettingsAction::CycleBlockLimit => {
            toggle_settings_main_item(env, st, 1).await;
            restore(env, st, saved);
        }
        SettingsAction::OpenBlockLimitPicker => {
            let items: Vec<String> =
                std::iter::once("Uncapped / Display everything (default)".to_string())
                    .chain((1..=10).map(|n| {
                        if n == 1 {
                            "1 line".to_string()
                        } else {
                            format!("{n} lines")
                        }
                    }))
                    .collect();
            let selected = env.config.display.block_limit.unwrap_or(0);
            st.modal = ActiveModal::SelectModal {
                title: "Select Display Block Limit".to_string(),
                items,
                selected,
                action: SelectAction::SettingsBlockLimit,
            };
        }
        SettingsAction::ToggleAutoCollapse => {
            toggle_settings_main_item(env, st, 2).await;
            restore(env, st, saved);
        }
        SettingsAction::ToggleAutoHideThinking => {
            toggle_settings_main_item(env, st, 3).await;
            restore(env, st, saved);
        }
        SettingsAction::ToggleMcp => {
            toggle_settings_main_item(env, st, 4).await;
            restore(env, st, saved);
        }
        SettingsAction::ToggleSkills => {
            toggle_settings_main_item(env, st, 5).await;
            restore(env, st, saved);
        }
        SettingsAction::ToggleMemory => {
            toggle_settings_main_item(env, st, 6).await;
            restore(env, st, saved);
        }
        SettingsAction::ToggleNotes => {
            toggle_settings_main_item(env, st, 7).await;
            restore(env, st, saved);
        }
        SettingsAction::ToggleMemoryMode => {
            let next_mode = if env.config.memory.mode.is_background() {
                MemoryMode::Session
            } else {
                MemoryMode::Background
            };
            if let Err(err) = apply_memory_mode_choice(env, next_mode).await {
                env.ui
                    .set_transient_error(Some(format!("Memory saver switch failed: {err}")));
            }
            restore(env, st, saved);
        }
        SettingsAction::CycleMemoryCards => {
            let values = [4usize, 6, 9, 12, 18, 24, 32];
            let idx = values
                .iter()
                .position(|&v| v == env.config.memory.cards_per_turn)
                .unwrap_or(3);
            let next = values[(idx + 1) % values.len()];
            super::super::actions::apply_memory_cards_choice(env, st, next).await;
            restore(env, st, saved);
        }
        SettingsAction::OpenMemoryCardsPicker => {
            open_memory_cards_submenu(env, st);
        }
        SettingsAction::OpenApprovalModelPicker => {
            open_provider_picker_for(env, st, ModelTarget::Approval).await;
        }
        SettingsAction::OpenImageFallbackPicker => {
            open_provider_picker_for(env, st, ModelTarget::ImageFallback).await;
        }
        SettingsAction::ToggleVoiceEnabled => {
            toggle_settings_main_item(env, st, 12).await;
            restore(env, st, saved);
        }
        SettingsAction::OpenVoiceMenu => {
            open_settings_voice_menu(env, st, 0);
        }
        SettingsAction::ToggleVoiceAutoSend => {
            let arg = if env.config.voice.auto_send {
                "voice auto-send off"
            } else {
                "voice auto-send on"
            };
            apply_display_arg(env, st, arg, false).await;
            restore(env, st, saved);
        }
        SettingsAction::ToggleVoiceBargeIn => {
            let arg = if env.config.voice.enable_barge_in {
                "voice barge off"
            } else {
                "voice barge on"
            };
            apply_display_arg(env, st, arg, false).await;
            restore(env, st, saved);
        }
        SettingsAction::CycleApprovalLevel => {
            toggle_settings_main_item(env, st, 13).await;
            restore(env, st, saved);
        }
        SettingsAction::CheckOrDownloadUpdate => {
            if let Some(status) = st.update_status.clone() {
                apply_update_from_popup(env, st, &status).await;
            } else {
                st.modal = ActiveModal::None;
                let config_clone = env.config.clone();
                env.ui
                    .emit_above(&format!("{} Checking for updates…", "•".cyan()));
                match crate::commands::update::force_check(&config_clone).await {
                    Ok(Some(status)) => {
                        let label = status.latest_label();
                        st.update_status = Some(status.clone());
                        st.modal = ActiveModal::UpdateAvailable {
                            status,
                            expanded: false,
                            selected: 0,
                            scroll: 0,
                        };
                        env.ui
                            .emit_above(&format!("{} Update available: {}", "•".cyan(), label));
                    }
                    Ok(None) => {
                        env.ui.emit_above(&format!(
                            "{} Luna is already up to date ({}).",
                            "✔".green().bold(),
                            crate::commands::update::CURRENT_DISPLAY
                        ));
                    }
                    Err(e) => {
                        env.ui
                            .set_transient_error(Some(format!("Update check failed: {e}")));
                    }
                }
            }
        }
        SettingsAction::ViewSettingsSummary => {
            let summary = format_settings_summary(env.config, Some(env.feature_toggles));
            show_text_modal(st, "Current CLI Settings", &summary);
        }
    }
}

async fn apply_display_arg(env: &mut Env<'_>, st: &mut TuiState, arg: &str, refresh_theme: bool) {
    if let Err(error) = handle_settings_command(
        None,
        &env.ui,
        env.config,
        &env.display_settings,
        &mut st.process_expanded,
        Some(arg),
    )
    .await
    {
        env.ui
            .set_transient_error(Some(format!("Settings failed: {error}")));
    } else if refresh_theme {
        super::super::theme::set_active_theme(
            env.config.display.theme,
            env.config.display.theme_variant,
        );
        st.settled_cache.clear();
        st.live_content_cache = Default::default();
        st.live_reasoning_cache = Default::default();
        st.active_item_cache.clear();
    }
}
