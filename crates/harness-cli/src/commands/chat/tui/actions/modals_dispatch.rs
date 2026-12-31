//! modals_dispatch

use colored::Colorize;

use super::*;

/// Install the release a popup offered, from the TUI event loop: close the
/// popup, clear the notice, and run the same headless check-and-install the
/// `/update` command uses (which re-fetches and verifies the exact tag).
/// Mirrors the `/update` arm's notices.
pub(crate) async fn apply_update_from_popup(
    env: &mut Env<'_>,
    st: &mut TuiState,
    status: &crate::commands::update::UpdateStatus,
) {
    st.modal = ActiveModal::None;
    if st
        .update_status
        .as_ref()
        .is_some_and(|s| s.latest_tag == status.latest_tag)
    {
        st.update_status = None;
    }
    let config_clone = env.config.clone();
    env.ui.emit_above(&format!(
        "{} Updating to {}…",
        "•".cyan(),
        status.latest_label()
    ));
    match crate::commands::update::run_update_headless(&config_clone, false).await {
        Ok(Some((from, to))) => {
            env.ui.emit_above(&format!(
                "{} Successfully updated from {} to {}! Restart luna to apply.",
                "✔".green().bold(),
                from,
                to
            ));
        }
        Ok(None) => {
            env.ui.emit_above(&format!(
                "{} No update installed (already up to date or dismissed) ({}).",
                "•".cyan(),
                crate::commands::update::CURRENT_DISPLAY
            ));
        }
        Err(e) => {
            env.ui
                .emit_above(&format!("{} Update failed: {}", "✖".red().bold(), e));
        }
    }
}

/// Step 2 of the bypass setup: the USB guide. Luna needs the phone over ADB once to
/// turn on Wireless debugging and switch it to TCP; after Done, the flow enables
/// `adb tcpip` on the USB device, connects to its Wi-Fi address, and verifies.
fn open_bypass_usb_guide(st: &mut TuiState) {
    st.modal = ActiveModal::GuideModal {
        title: "OpenCode Free Bypass — connect by USB".to_string(),
        lines: vec![
            "Connect your phone to this computer with a USB data cable.".to_string(),
            String::new(),
            "1. Plug the cable in and unlock the phone.".to_string(),
            "2. If prompted, allow USB debugging on the phone.".to_string(),
            "3. Make sure the phone is on the same Wi-Fi (wireless debugging needs it).".to_string(),
            String::new(),
            "Then press Done: Luna enables Wireless debugging over the USB connection, connects to the phone over Wi-Fi, and verifies the toggle path — no address to type.".to_string(),
        ],
        action: SelectAction::BypassGuideDone,
    };
}

/// Step 2b: after Done on the USB guide — switch the (first) USB device to TCP/IP,
/// connect to its Wi-Fi address, persist that serial, connect+verify, and arm. Any
/// failure reports exactly where it stopped instead of a generic failure.
async fn run_bypass_usb_to_tcp(env: &mut Env<'_>, st: &mut TuiState) {
    st.modal = ActiveModal::None;
    let Some(bridge) = &env.web_bridge else {
        env.ui.emit_above(&format!(
            "{} Bypass not configured/working — no luna web daemon connected (web-only mode required).",
            "✖".red().bold()
        ));
        return;
    };
    env.ui.emit_above(&format!(
        "{} Setting up wireless debugging over USB…",
        "•".cyan()
    ));
    match bridge.enable_bypass_tcpip().await {
        Ok(state) if state.get("connected").and_then(|v| v.as_bool()) == Some(true) => {
            let tcp_serial = state
                .get("device_serial")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let detail = state
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            env.ui.emit_above(&format!(
                "{} Wireless debugging on — {detail}",
                "✔".green().bold()
            ));
            if tcp_serial.trim().is_empty() {
                open_bypass_device_picker(env, st).await;
            } else {
                // Done does NOT arm by itself: show the detected device for
                // confirmation first (persist/connect/arm only on Confirm).
                open_bypass_confirm(env, st, &tcp_serial).await;
            }
        }
        Ok(state) => {
            let detail = state
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or("no USB device responded");
            env.ui.emit_above(&format!(
                "{} Bypass not configured/working — {detail}. Pick a connected device below, or reconnect the USB cable (allow debugging on the phone) and press Done again.",
                "✖".red().bold()
            ));
            // Automatic USB→TCP setup could not complete. Fall back to the device
            // picker so the user can choose an already-connected device (or manual
            // entry) instead of having to restart the command.
            open_bypass_device_picker(env, st).await;
        }
        Err(error) => {
            env.ui.emit_above(&format!(
                "{} Bypass not configured/working — {error}. Pick a connected device below, or reconnect the USB cable and try again.",
                "✖".red().bold()
            ));
            open_bypass_device_picker(env, st).await;
        }
    }
}

/// Step 3 of the bypass setup: pick from the devices adb already sees (the phone the
/// user is connected to), with manual entry as the trailing fallback row. No bridge
/// (direct/CLI mode) or an empty list goes straight to manual entry.
async fn open_bypass_device_picker(env: &mut Env<'_>, st: &mut TuiState) {
    let mut serials: Vec<String> = Vec::new();
    if let Some(bridge) = &env.web_bridge {
        if let Ok(state) = bridge.list_bypass_devices().await {
            if let Some(devices) = state.get("devices").and_then(|d| d.as_array()) {
                for device in devices {
                    if let Some(serial) = device.get("serial").and_then(|s| s.as_str()) {
                        let state_label = device
                            .get("state")
                            .and_then(|s| s.as_str())
                            .unwrap_or_default();
                        let tcp = device.get("tcp").and_then(|v| v.as_bool()).unwrap_or(false);
                        let kind = if tcp { "tcp" } else { "usb" };
                        serials.push(format!("{serial}  ({kind}, {state_label})"));
                    }
                }
            }
        }
    }
    if serials.is_empty() {
        open_bypass_adb_input(env, st);
        return;
    }
    // Rows carry display labels; keep the bare serials alongside for the handler.
    let bare: Vec<String> = serials
        .iter()
        .map(|row| {
            row.split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    serials.push("Type a different address…".to_string());
    st.modal = ActiveModal::SelectModal {
        title: "OpenCode Free Bypass — pick your device".to_string(),
        items: serials,
        selected: 0,
        action: SelectAction::BypassPickDevice { serials: bare },
    };
}

/// Show the detected device's details for confirmation before anything is
/// persisted or armed. Confirm (choice 0 of `BypassConfirmDevice`) runs
/// persist+connect+arm; Cancel/Esc aborts with no side effects.
async fn open_bypass_confirm(env: &mut Env<'_>, st: &mut TuiState, serial: &str) {
    let serial = serial.trim().to_string();
    if serial.is_empty() {
        open_bypass_adb_input(env, st);
        return;
    }
    // Read-only inspection: daemon when bridged (the daemon owns adb there),
    // local adb in direct mode.
    let mut manufacturer: Option<String> = None;
    let mut model: Option<String> = None;
    let mut state_label: Option<String> = None;
    let mut tcp: Option<bool> = None;
    let mut mobile_data_on: Option<bool> = None;
    if let Some(bridge) = &env.web_bridge {
        if let Ok(info) = bridge.inspect_bypass_device(&serial).await {
            manufacturer = info
                .get("manufacturer")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            model = info
                .get("model")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            state_label = info
                .get("state")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            tcp = info.get("tcp").and_then(|v| v.as_bool());
            mobile_data_on = info.get("mobile_data_on").and_then(|v| v.as_bool());
        }
    } else {
        let info = harness_providers::ip_segment::adb_inspect_device(
            &env.config.usage.ip_reset.adb_path,
            &serial,
        )
        .await;
        manufacturer = info.manufacturer;
        model = info.model;
        state_label = Some(info.state);
        tcp = Some(info.tcp);
        mobile_data_on = info.mobile_data_on;
    }
    let name = match (manufacturer.as_deref(), model.as_deref()) {
        (Some(m), Some(d)) => format!("{m} {d}"),
        (Some(m), None) => m.to_string(),
        (None, Some(d)) => d.to_string(),
        (None, None) => "unknown".to_string(),
    };
    let kind = match tcp {
        Some(true) => "wireless (TCP)",
        Some(false) => "USB",
        None => "unknown",
    };
    let mobile = match mobile_data_on {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown",
    };
    let lines = vec![
        "Detected device — is this the phone to use for bypass?".to_string(),
        String::new(),
        format!("  Name:           {name}"),
        format!("  Serial/endpoint: {serial}"),
        format!(
            "  Connection:     {kind}{}",
            state_label
                .as_deref()
                .map(|s| format!(" ({s})"))
                .unwrap_or_default()
        ),
        format!("  Mobile data:    {mobile}"),
        String::new(),
        "Confirm saves this device, connects over ADB, and arms the bypass. Cancel changes nothing.".to_string(),
    ];
    st.modal = ActiveModal::ConfirmModal {
        title: "OpenCode Free Bypass — confirm device".to_string(),
        lines,
        selected: 0,
        action: SelectAction::BypassConfirmDevice { serial },
    };
}

/// Persist `serial` as the configured bypass device (file + live config), then run
/// the connect+verify step.
async fn persist_and_connect_bypass(env: &mut Env<'_>, st: &mut TuiState, serial: &str) {
    if serial != env.config.usage.ip_reset.device_serial {
        env.config.usage.ip_reset.device_serial = serial.to_string();
        let layers =
            harness_core::config::process_layers(crate::commands::config::catalog_defaults())
                .expect("process layers");
        let _ = harness_core::config::set_in_file(&layers, "usage.ip_reset.device_serial", serial);
    }
    run_bypass_connect(env, st, serial).await;
}

/// Step 2 fallback: ask for the device's ADB-over-TCP address (pre-filled hint from
/// config; Enter accepts the configured serial).
fn open_bypass_adb_input(env: &Env<'_>, st: &mut TuiState) {
    let configured = env.config.usage.ip_reset.device_serial.clone();
    st.modal = ActiveModal::InputModal {
        title: "OpenCode Free Bypass — ADB connect".to_string(),
        prompt: "Device address for `adb connect` (IP:port)".to_string(),
        value: String::new(),
        placeholder: Some(if configured.is_empty() {
            "<phone-lan-ip>:5555".to_string()
        } else {
            configured
        }),
        secret: false,
        action: InputAction::BypassAdbAddress,
    };
}

/// Step 4: connect + verify against the daemon, then report exactly one of the two
/// outcomes — "Bypass setup working" or "Bypass not configured/working" — and arm the
/// daemon flag only on success.
async fn run_bypass_connect(env: &mut Env<'_>, st: &mut TuiState, serial: &str) {
    st.modal = ActiveModal::None;
    // Direct/CLI mode (no daemon bridge): verify locally and arm this process.
    if env.web_bridge.is_none() {
        let outcome = harness_providers::ip_segment::adb_connect_and_verify(
            &env.config.usage.ip_reset.adb_path,
            serial,
        )
        .await;
        if outcome.connected {
            harness_core::quota_recovery::global_bypass().set_armed(true);
            env.ui.emit_above(&format!(
                "{} Bypass setup working — {}. Armed in this process.",
                "✔".green().bold(),
                outcome.detail
            ));
        } else {
            env.ui.emit_above(&format!(
                "{} Bypass not configured/working — {}. Check the phone is connected (allow debugging), then run /opencode-free-bypass again.",
                "✖".red().bold(),
                outcome.detail
            ));
        }
        return;
    }
    let outcome = match &env.web_bridge {
        Some(bridge) => bridge.connect_bypass_device(serial).await,
        None => Err("no luna web daemon connected (web-only mode required)".to_string()),
    };
    match outcome {
        Ok(state) if state.get("connected").and_then(|v| v.as_bool()) == Some(true) => {
            if let Some(resolved) = state
                .get("device_serial")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                env.config.usage.ip_reset.device_serial = resolved.to_string();
            }
            let detail = state
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            env.ui.emit_above(&format!(
                "{} Bypass setup working — {detail}. Arming now.",
                "✔".green().bold()
            ));
            // Arm in the daemon (where recovery runs) — explicit set, never
            // toggle: setup must end armed regardless of prior probe state.
            if let Some(bridge) = &env.web_bridge {
                match bridge.set_opencode_free_bypass(true).await {
                    Ok(state) if state.get("armed").and_then(|v| v.as_bool()) == Some(true) => {
                        env.ui.emit_above(&format!(
                            "{} /opencode-free-bypass armed in luna web daemon — the next Zen free-limit hit will toggle data and continue automatically.",
                            "•".cyan()
                        ));
                    }
                    Ok(_) => {
                        env.ui.emit_above(&format!(
                            "{} Bypass connected but the daemon reports it disarmed — run /opencode-free-bypass again to arm.",
                            "•".yellow().bold()
                        ));
                    }
                    Err(error) => {
                        env.ui.emit_above(&format!(
                            "{} Bypass setup working, but arming in the daemon failed: {error}",
                            "✖".red().bold()
                        ));
                    }
                }
            }
        }
        Ok(state) => {
            let detail = state
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or("device did not answer");
            env.ui.emit_above(&format!(
                "{} Bypass not configured/working — {detail}. Check the phone is on the same network with wireless debugging on, then run /opencode-free-bypass again.",
                "✖".red().bold()
            ));
        }
        Err(error) => {
            env.ui.emit_above(&format!(
                "{} Bypass not configured/working — {error}.",
                "✖".red().bold()
            ));
        }
    }
}

pub async fn run_select_action(
    env: &mut Env<'_>,
    st: &mut TuiState,
    action: SelectAction,
    choice: usize,
) {
    match action {
        SelectAction::BanToolCommand { command } => {
            st.modal = ActiveModal::None;
            super::bans::ban_command(env, st, &command).await;
        }
        SelectAction::HeldMessageMenu { key } => {
            super::queued::run_held_message_menu_choice(env, st, key, choice).await;
        }
        SelectAction::HeldMessageEditConfirm { key } => {
            super::queued::run_held_edit_confirm(env, st, key, choice).await;
        }
        SelectAction::BanListUnban { bans } => {
            st.modal = ActiveModal::None;
            if let Some(command) = bans.get(choice) {
                super::bans::unban_command(env, st, command).await;
            }
        }
        SelectAction::SettingsMain => match choice {
            0 => {
                let items: Vec<String> = [
                    harness_core::ThemeMode::Dark,
                    harness_core::ThemeMode::Light,
                    harness_core::ThemeMode::Transparent,
                ]
                .iter()
                .map(|mode| mode.description().to_string())
                .collect();
                let selected = env.config.display.theme.index();
                st.modal = ActiveModal::SelectModal {
                    title: "Select Theme".to_string(),
                    items,
                    selected,
                    action: SelectAction::SettingsTheme,
                };
            }
            1 => {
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
            2..=8 => toggle_settings_main_item(env, st, choice).await,
            9 => open_memory_cards_submenu(env, st),
            10 => open_provider_picker_for(env, st, ModelTarget::Approval).await,
            11 => open_provider_picker_for(env, st, ModelTarget::ImageFallback).await,
            12 => open_settings_voice_menu(env, st, 0),
            13 => toggle_settings_main_item(env, st, 13).await,
            14 => {
                // The update row: morphs Check → Download in place.
                if let Some(status) = st.update_status.clone() {
                    apply_update_from_popup(env, st, &status).await;
                } else {
                    // Explicit check: close the menu, force a fresh lookup, and
                    // open the popup only when something newer exists.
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
                            env.ui.emit_above(&format!(
                                "{} Update available: {}",
                                "•".cyan(),
                                label
                            ));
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
            _ => {
                let summary = format_settings_summary(env.config, Some(env.feature_toggles));
                show_text_modal(st, "Current CLI Settings", &summary);
            }
        },
        SelectAction::SettingsVoice => match choice {
            1 => open_settings_voice_list_menu(env, st),
            7 => open_settings_menu(env, st, 12),
            _ => {
                let prev_provider = env.config.voice.provider.clone();
                let arg = match choice {
                    0 => {
                        if env.config.voice.enabled {
                            "voice off"
                        } else {
                            "voice on"
                        }
                    }
                    2 => {
                        if env.config.voice.auto_send {
                            "voice auto-send off"
                        } else {
                            "voice auto-send on"
                        }
                    }
                    3 => "voice gemini",
                    4 => "voice antigravity",
                    5 => "voice openai",
                    6 => "voice groq",
                    7 => {
                        if env.config.voice.enable_barge_in {
                            "voice barge off"
                        } else {
                            "voice barge on"
                        }
                    }
                    _ => "voice show",
                };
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
                } else {
                    st.voice_auto_send = env.config.voice.auto_send;
                    let provider_changed = env.config.voice.provider != prev_provider;
                    if env.config.voice.enabled && (!st.voice_active || provider_changed) {
                        activate_voice(env, st).await;
                    } else if !env.config.voice.enabled && st.voice_active {
                        deactivate_voice(env, st).await;
                    }
                }
                open_settings_voice_menu(env, st, choice);
            }
        },
        SelectAction::SettingsVoiceList => {
            let catalog = crate::commands::voice::available_voices();
            if choice == catalog.len() {
                st.modal = ActiveModal::InputModal {
                    title: "Custom Voice ID".to_string(),
                    prompt: "Enter any voice ID (e.g. voice_..., ja-JP-NanamiNeural, Aoede):"
                        .to_string(),
                    value: env.config.voice.voice_name.clone(),
                    placeholder: None,
                    secret: false,
                    action: InputAction::VoiceCustomName,
                };
                return;
            }
            if choice > catalog.len() {
                open_settings_voice_menu(env, st, 1);
                return;
            }
            if let Some(entry) = catalog.get(choice) {
                let arg = format!("voice name {}", entry.id);
                if let Err(error) = handle_settings_command(
                    None,
                    &env.ui,
                    env.config,
                    &env.display_settings,
                    &mut st.process_expanded,
                    Some(&arg),
                )
                .await
                {
                    env.ui
                        .set_transient_error(Some(format!("Settings failed: {error}")));
                } else {
                    crate::commands::voice::live_tts::drop_live_tts_session();
                    st.voice_speech_queue.interrupt();
                }
            }
            open_settings_voice_menu(env, st, 1);
        }
        SelectAction::SettingsTheme => {
            let arg = format!(
                "theme {}",
                harness_core::ThemeMode::from_index(choice).label()
            );
            if let Err(error) = handle_settings_command(
                None,
                &env.ui,
                env.config,
                &env.display_settings,
                &mut st.process_expanded,
                Some(arg.as_str()),
            )
            .await
            {
                env.ui
                    .set_transient_error(Some(format!("Settings failed: {error}")));
            } else {
                crate::commands::chat::tui::theme::set_active_theme(
                    env.config.display.theme,
                    env.config.display.theme_variant,
                );
                st.settled_cache.clear();
                st.live_content_cache = Default::default();
                st.live_reasoning_cache = Default::default();
                st.active_item_cache.clear();
                // Second step: pick the colour variant for the chosen mode.
                let items: Vec<String> = harness_core::ThemeVariant::all()
                    .iter()
                    .map(|v| v.description().to_string())
                    .collect();
                let selected = env.config.display.theme_variant.index();
                st.modal = ActiveModal::SelectModal {
                    title: "Select Theme Variant".to_string(),
                    items,
                    selected,
                    action: SelectAction::SettingsThemeVariant,
                };
            }
        }
        SelectAction::SettingsThemeVariant => {
            let arg = format!(
                "theme-variant {}",
                harness_core::ThemeVariant::from_index(choice).label()
            );
            if let Err(error) = handle_settings_command(
                None,
                &env.ui,
                env.config,
                &env.display_settings,
                &mut st.process_expanded,
                Some(arg.as_str()),
            )
            .await
            {
                env.ui
                    .set_transient_error(Some(format!("Settings failed: {error}")));
            } else {
                crate::commands::chat::tui::theme::set_active_theme(
                    env.config.display.theme,
                    env.config.display.theme_variant,
                );
                st.settled_cache.clear();
                st.live_content_cache = Default::default();
                st.live_reasoning_cache = Default::default();
                st.active_item_cache.clear();
                open_settings_menu(env, st, 0);
            }
        }
        SelectAction::SettingsBlockLimit => {
            let arg = if choice == 0 {
                "limit all".to_string()
            } else {
                format!("limit {choice}")
            };
            if let Err(error) = handle_settings_command(
                None,
                &env.ui,
                env.config,
                &env.display_settings,
                &mut st.process_expanded,
                Some(&arg),
            )
            .await
            {
                env.ui
                    .set_transient_error(Some(format!("Settings failed: {error}")));
            }
        }
        SelectAction::SettingsMemoryCards => {
            let values = [4usize, 6, 9, 12, 18, 24, 32];
            if choice == values.len() {
                // "← Back to CLI Settings"
                open_settings_menu(env, st, 9);
                return;
            }
            if let Some(&n) = values.get(choice) {
                apply_memory_cards_choice(env, st, n).await;
                open_memory_cards_menu(env, st, choice);
            }
        }
        SelectAction::DirScope { path } => {
            let is_global = choice == 1;
            if let Err(error) =
                apply_dir_choice(&env.ui, env.config, &env.agent, &path, is_global).await
            {
                env.ui
                    .set_transient_error(Some(format!("Workspace change failed: {error}")));
            }
        }
        SelectAction::ModelScope {
            target,
            provider,
            model,
        } => {
            let is_global = choice == 1;
            let result = match target {
                ModelTarget::Default { .. } => {
                    apply_default_target(env, st, &provider, &model, is_global).await
                }
                ModelTarget::BgModel { .. } => {
                    apply_bg_model_target(env, st, &provider, &model, is_global).await
                }
                _ => Ok(()),
            };
            if let Err(error) = result {
                env.ui
                    .set_transient_error(Some(format!("Model switch failed: {error}")));
            }
        }
        SelectAction::BypassGuideDone => {
            run_bypass_usb_to_tcp(env, st).await;
        }
        SelectAction::BypassPickDevice { serials } => {
            if choice < serials.len() {
                let serial = serials[choice].clone();
                open_bypass_confirm(env, st, &serial).await;
            } else {
                open_bypass_adb_input(env, st);
            }
        }
        SelectAction::BypassConfirmDevice { serial } => {
            if choice == 0 {
                persist_and_connect_bypass(env, st, &serial).await;
            } else {
                st.modal = ActiveModal::None;
                env.ui.emit_above(&format!(
                    "{} Bypass setup cancelled — nothing saved, bypass not armed.",
                    "•".cyan()
                ));
            }
        }
        SelectAction::BypassMenu { armed } => match choice {
            0 => {
                if armed {
                    if let Some(bridge) = env.web_bridge.as_ref() {
                        let _ = bridge.set_opencode_free_bypass(false).await;
                    } else {
                        harness_core::quota_recovery::global_bypass().set_armed(false);
                    }
                    st.modal = ActiveModal::None;
                    env.ui.emit_above(&format!(
                        "{} {} disarmed — free-limit hits fail the turn as before.",
                        "•".cyan(),
                        "/opencode-free-bypass".bold()
                    ));
                } else {
                    st.modal = ActiveModal::SelectModal {
                        title: "OpenCode Free Bypass".to_string(),
                        items: vec!["Yes — I am using mobile data".to_string(), "No".to_string()],
                        selected: 0,
                        action: SelectAction::BypassUsesMobileData,
                    };
                }
            }
            1 => {
                let options = vec![3_u64, 5, 8, 10, 15, 20, 30];
                let current = env.config.usage.ip_reset.post_reset_timeout_secs.max(1);
                let selected = options.iter().position(|&s| s == current).unwrap_or(3);
                let items = options
                    .iter()
                    .map(|&s| {
                        if s == current {
                            format!("{s}s (current)")
                        } else {
                            format!("{s}s")
                        }
                    })
                    .collect();
                st.modal = ActiveModal::SelectModal {
                    title: "Post-reset wait timeout".to_string(),
                    items,
                    selected,
                    action: SelectAction::BypassTimeoutPicker { options },
                };
            }
            _ => {
                st.modal = ActiveModal::SelectModal {
                    title: "OpenCode Free Bypass".to_string(),
                    items: vec!["Yes — I am using mobile data".to_string(), "No".to_string()],
                    selected: 0,
                    action: SelectAction::BypassUsesMobileData,
                };
            }
        },
        SelectAction::BypassTimeoutPicker { options } => {
            if let Some(&secs) = options.get(choice) {
                env.config.usage.ip_reset.post_reset_timeout_secs = secs;
                harness_core::quota_recovery::set_post_reset_timeout_secs(secs);
                if let Some(bridge) = env.web_bridge.as_ref() {
                    if let Err(err) = bridge.set_opencode_free_bypass_timeout(secs).await {
                        env.ui.set_transient_error(Some(format!(
                            "Failed to save bypass timeout: {err}"
                        )));
                    } else {
                        env.ui.emit_above(&format!(
                            "{} Post-reset wait timeout set to {}s.",
                            "•".cyan(),
                            secs
                        ));
                    }
                } else {
                    let path = harness_core::config::config_file_path();
                    if let Ok(yaml) = serde_yaml::to_string(env.config) {
                        let _ = std::fs::write(path, yaml);
                    }
                    env.ui.emit_above(&format!(
                        "{} Post-reset wait timeout set to {}s.",
                        "•".cyan(),
                        secs
                    ));
                }
            }
            st.modal = ActiveModal::None;
        }
        SelectAction::BypassUsesMobileData => match choice {
            // 0 = Yes: USB guide first (Done enables wireless debugging over USB).
            0 => open_bypass_usb_guide(st),
            // 1 = No: the feature needs mobile data to mint a fresh IP — stop here.
            _ => {
                st.modal = ActiveModal::TextModal {
                    title: "OpenCode Free Bypass".to_string(),
                    lines: vec![
                        "You need data to use this feature.".to_string(),
                        String::new(),
                        "The bypass works by toggling mobile data off for 0.5s and back on, which mints a fresh public IP and a fresh free-tier bucket.".to_string(),
                        "Turn mobile data on, then run /opencode-free-bypass again.".to_string(),
                    ],
                    scroll: 0,
                };
            }
        },
        SelectAction::DecisionGate => {
            // Rows are built from what is missing, so resolve them against the same gate.
            let (needs_model, needs_instructions) = super::decision_gate::gate_needs(st);
            let mut index = 0usize;
            let mut chose = false;
            if needs_model {
                if choice == index {
                    super::open_connect_menu(st);
                    chose = true;
                }
                index += 1;
                if !chose && choice == index {
                    super::open_provider_picker_for(env, st, ModelTarget::Approval).await;
                    chose = true;
                }
                index += 1;
            }
            if !chose && needs_instructions && choice == index {
                super::instructions::open_instruction_add_method(st);
                chose = true;
            }
            if !chose {
                // Every other row (and Esc) is cancel: give the text back.
                super::decision_gate::cancel_decision_gate(st);
            }
        }
        SelectAction::ConnectMenu => match choice {
            0 => open_connect_add_provider(env, st).await,
            1 => {
                let text = list_keys_text(&env.cred_manager).await;
                show_text_modal(st, "Connected Providers", &text);
            }
            2 => open_connect_priority_provider(env, st).await,
            3 => open_connect_remove_provider(env, st).await,
            4 => {
                let result =
                    crate::commands::chat::connect::import_antigravity(&env.ui, &env.cred_manager)
                        .await;
                finish_connect_action(env, st, result).await;
            }
            5 => {
                let result =
                    crate::commands::chat::connect::import_opencode(&env.ui, &env.cred_manager)
                        .await;
                finish_connect_action(env, st, result).await;
            }
            6 => {
                let result =
                    crate::commands::chat::connect::import_codex(&env.ui, &env.cred_manager).await;
                finish_connect_action(env, st, result).await;
            }
            7 => open_connect_strategy_provider(env, st).await,
            8 => open_connect_reset_cooldowns(env, st).await,
            _ => {}
        },
        SelectAction::ConnectAddProvider { ids } => {
            if let Some(provider) = ids.get(choice) {
                if provider == "custom" {
                    st.modal = ActiveModal::InputModal {
                        title: "Add Custom Provider — Name".to_string(),
                        prompt: "Custom provider name (e.g. coarena, vllm, local)".to_string(),
                        value: String::new(),
                        placeholder: None,
                        secret: false,
                        action: InputAction::CustomProviderName,
                    };
                } else {
                    st.modal = ActiveModal::InputModal {
                        title: "Add Provider — Label".to_string(),
                        prompt: format!("Credential label (blank uses '{provider}-primary')"),
                        value: String::new(),
                        placeholder: None,
                        secret: false,
                        action: InputAction::ApiKeyLabel {
                            provider: provider.clone(),
                        },
                    };
                }
            }
        }
        SelectAction::ConnectRemoveProvider { ids } => {
            if let Some(provider) = ids.get(choice) {
                open_connect_remove_credential(env, st, provider.clone()).await;
            }
        }
        SelectAction::ConnectRemoveCredential { provider, ids } => {
            let Some(id) = ids.get(choice) else {
                return;
            };
            match env.cred_manager.remove_credential(&provider, id).await {
                Ok(true) => {
                    env.ui
                        .emit_above(&format!("✔ Credential removed from {provider}"));
                    let ui_bg = env.ui.clone();
                    let prov_bg = env.current_provider.clone();
                    let mod_bg = env.current_model.clone();
                    let cred_bg = env.cred_manager.clone();
                    let sid_bg = env.session_id.clone();
                    tokio::spawn(async move {
                        refresh_antigravity_status_if_needed(
                            &ui_bg,
                            &prov_bg,
                            &mod_bg,
                            &cred_bg,
                            Some(&sid_bg),
                        )
                        .await;
                    });
                }
                Ok(false) => env
                    .ui
                    .set_transient_error(Some("Credential not found".to_string())),
                Err(error) => env
                    .ui
                    .set_transient_error(Some(format!("Remove failed: {error}"))),
            }
            open_connect_menu(st);
        }
        SelectAction::ConnectPriorityProvider { ids } => {
            if let Some(provider) = ids.get(choice) {
                open_connect_priority_credential(env, st, provider.clone()).await;
            }
        }
        SelectAction::ConnectPriorityCredential { provider, ids } => {
            let Some(id) = ids.get(choice).cloned() else {
                return;
            };
            let creds = env.cred_manager.get_credentials(&provider).await;
            let label = creds
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.label.clone())
                .unwrap_or_else(|| id.clone());

            let has_override = env
                .cred_manager
                .get_session_priority_credential(env.session_id, &provider)
                .is_some();

            let mut items = vec![
                "This session only".to_string(),
                "Globally (default for all sessions)".to_string(),
            ];
            if has_override {
                items.push("Clear session priority (use global default)".to_string());
            }

            st.modal = ActiveModal::SelectModal {
                title: format!("Prioritize {label} ({provider}) for"),
                items,
                selected: 0,
                action: SelectAction::ConnectPriorityScope {
                    provider,
                    id,
                    has_override,
                },
            };
        }
        SelectAction::ConnectPriorityScope {
            provider,
            id,
            has_override,
        } => {
            match choice {
                0 => {
                    // This session only. Persist before touching memory so a rejected write
                    // cannot leave a pin that vanishes on restart.
                    match env
                        .store
                        .set_credential_priority(env.session_id, &provider, &id)
                        .await
                    {
                        Ok(()) => {
                            env.cred_manager.set_session_priority_credential(
                                env.session_id,
                                &provider,
                                &id,
                            );
                            env.ui.emit_above(&format!(
                                "✔ Priority credential set for this session ({provider})"
                            ));
                            let ui_bg = env.ui.clone();
                            let prov_bg = env.current_provider.clone();
                            let mod_bg = env.current_model.clone();
                            let cred_bg = env.cred_manager.clone();
                            let sid_bg = env.session_id.clone();
                            tokio::spawn(async move {
                                refresh_antigravity_status_if_needed(
                                    &ui_bg,
                                    &prov_bg,
                                    &mod_bg,
                                    &cred_bg,
                                    Some(&sid_bg),
                                )
                                .await;
                            });
                        }
                        Err(error) => env.ui.set_transient_error(Some(format!(
                            "Priority failed for this session: {error}"
                        ))),
                    }
                }
                1 => {
                    // Globally (all sessions)
                    match env
                        .cred_manager
                        .set_priority_credential(&provider, &id)
                        .await
                    {
                        Ok(true) => {
                            env.cred_manager
                                .clear_session_priority_credential(env.session_id, &provider);
                            let _ = env
                                .store
                                .clear_credential_priority(env.session_id, &provider)
                                .await;
                            let current = env.cred_manager.get_rotation_strategy(&provider).await;
                            if current != RotationStrategy::FillFirst
                                && current != RotationStrategy::Never
                            {
                                let _ = env
                                    .cred_manager
                                    .set_rotation_strategy(&provider, RotationStrategy::FillFirst)
                                    .await;
                            }
                            env.ui.emit_above(&format!(
                                "✔ Priority credential set globally for {provider}"
                            ));
                            let ui_bg = env.ui.clone();
                            let prov_bg = env.current_provider.clone();
                            let mod_bg = env.current_model.clone();
                            let cred_bg = env.cred_manager.clone();
                            let sid_bg = env.session_id.clone();
                            tokio::spawn(async move {
                                refresh_antigravity_status_if_needed(
                                    &ui_bg,
                                    &prov_bg,
                                    &mod_bg,
                                    &cred_bg,
                                    Some(&sid_bg),
                                )
                                .await;
                            });
                        }
                        Ok(false) => env.ui.set_transient_error(Some(
                            "Failed to set priority credential".to_string(),
                        )),
                        Err(error) => env
                            .ui
                            .set_transient_error(Some(format!("Priority failed: {error}"))),
                    }
                }
                2 if has_override => {
                    // Clear session priority
                    match env
                        .store
                        .clear_credential_priority(env.session_id, &provider)
                        .await
                    {
                        Ok(()) => {
                            env.cred_manager
                                .clear_session_priority_credential(env.session_id, &provider);
                            env.ui.emit_above(&format!(
                                "✔ Cleared session priority override for {provider} (following global default)"
                            ));
                            let ui_bg = env.ui.clone();
                            let prov_bg = env.current_provider.clone();
                            let mod_bg = env.current_model.clone();
                            let cred_bg = env.cred_manager.clone();
                            let sid_bg = env.session_id.clone();
                            tokio::spawn(async move {
                                refresh_antigravity_status_if_needed(
                                    &ui_bg,
                                    &prov_bg,
                                    &mod_bg,
                                    &cred_bg,
                                    Some(&sid_bg),
                                )
                                .await;
                            });
                        }
                        Err(error) => env.ui.set_transient_error(Some(format!(
                            "Clearing the session priority failed: {error}"
                        ))),
                    }
                }
                _ => {}
            }
            open_connect_menu(st);
        }
        SelectAction::ConnectStrategyProvider { ids } => {
            if let Some(provider) = ids.get(choice) {
                open_connect_strategy(st, provider.clone());
            }
        }
        SelectAction::ConnectStrategy { provider } => {
            let strategies = connect_strategies();
            let Some((label, strategy)) = strategies.get(choice) else {
                return;
            };
            match env
                .cred_manager
                .set_rotation_strategy(&provider, *strategy)
                .await
            {
                Ok(()) => {
                    let name = label.split(' ').next().unwrap_or("");
                    env.ui
                        .emit_above(&format!("✔ Rotation strategy for {provider} set to {name}"));
                }
                Err(error) => env
                    .ui
                    .set_transient_error(Some(format!("Strategy failed: {error}"))),
            }
            open_connect_menu(st);
        }
        SelectAction::ConnectResetCooldowns { ids } => {
            let target = if choice == 0 {
                None
            } else {
                let Some(provider) = ids.get(choice - 1) else {
                    return;
                };
                Some(provider.clone())
            };
            match env.cred_manager.reset_cooldowns(target.as_deref()).await {
                Ok(count) => {
                    env.ui
                        .emit_above(&format!("✔ {count} credential(s) re-enabled"));
                    let ui_bg = env.ui.clone();
                    let prov_bg = env.current_provider.clone();
                    let mod_bg = env.current_model.clone();
                    let cred_bg = env.cred_manager.clone();
                    let sid_bg = env.session_id.clone();
                    tokio::spawn(async move {
                        refresh_antigravity_status_if_needed(
                            &ui_bg,
                            &prov_bg,
                            &mod_bg,
                            &cred_bg,
                            Some(&sid_bg),
                        )
                        .await;
                    });
                }
                Err(error) => env
                    .ui
                    .set_transient_error(Some(format!("Reset failed: {error}"))),
            }
            open_connect_menu(st);
        }
        SelectAction::SubagentList
        | SelectAction::SubagentSlotMenu { .. }
        | SelectAction::SubagentMoveTarget { .. } => {
            super::subagent_fallbacks::run_subagent_select_action(env, st, action, choice).await;
        }
        SelectAction::ProfileDeleteConfirm { name } => {
            if choice == 0 {
                match crate::commands::profile::delete_profile(
                    &name,
                    &env.config.paths.profiles_dir,
                ) {
                    Ok(()) => env.ui.emit_above(&format!("✔ Deleted {name}")),
                    Err(error) => env
                        .ui
                        .set_transient_error(Some(format!("Delete failed: {error}"))),
                }
            } else {
                env.ui.emit_above("Cancelled.");
            }
        }
        SelectAction::SkillPinSelect { skills } => {
            if let Some(skill) = skills.get(choice) {
                st.modal = ActiveModal::SelectModal {
                    title: format!("Pin '{}'", skill),
                    items: vec![
                        "Pin to this session only".to_string(),
                        "Pin globally (all sessions)".to_string(),
                    ],
                    selected: 0,
                    action: SelectAction::SkillPinScope {
                        skill: skill.clone(),
                    },
                };
            }
        }
        SelectAction::SkillPinScope { skill } => {
            let is_global = choice == 1;
            if is_global {
                if !env
                    .config
                    .agent
                    .pinned_skills
                    .iter()
                    .any(|s| harness_plugins::names_match(s, &skill))
                {
                    env.config.agent.pinned_skills.push(skill.clone());
                    let path = harness_core::config::config_file_path();
                    if let Ok(yaml) = serde_yaml::to_string(env.config) {
                        if let Err(error) = std::fs::write(path, yaml) {
                            tracing::warn!("could not persist global skill pin: {error}");
                        }
                    }
                }
                env.ui
                    .emit_above(&format!("✔ Pinned '{}' globally.", skill));
            } else {
                let mut session_pinned = env
                    .store
                    .get_pinned_skills(env.session_id)
                    .await
                    .unwrap_or_default();
                if !session_pinned
                    .iter()
                    .any(|s| harness_plugins::names_match(s, &skill))
                {
                    session_pinned.push(skill.clone());
                }
                let _ = env
                    .store
                    .set_pinned_skills(env.session_id, &session_pinned)
                    .await;
                st.session_pinned_skills = session_pinned;
                env.ui
                    .emit_above(&format!("✔ Pinned '{}' to this session.", skill));
            }

            // Refresh active agent
            let session_pinned = env
                .store
                .get_pinned_skills(env.session_id)
                .await
                .unwrap_or_default();
            let mut combined = session_pinned;
            for g in &env.config.agent.pinned_skills {
                if !combined.iter().any(|s| harness_plugins::names_match(s, g)) {
                    combined.push(g.clone());
                }
            }
            let skills_slice: &[harness_plugins::Skill] =
                env.skills_arc.as_deref().map(Vec::as_slice).unwrap_or(&[]);
            let resolved = harness_plugins::resolve_pinned_instructions(
                &combined,
                skills_slice,
                Some(&env.config.paths.skills_dir),
            );
            let mut ag = env.agent.lock().await;
            ag.set_pinned_skills(combined);
            ag.set_pinned_skill_instructions(resolved);
        }
        SelectAction::ProfileCreateProviders { name, summary } => {
            let copy_providers = choice == 0;
            match create_profile(env, &name, summary, copy_providers) {
                Ok(dest) => {
                    env.ui.emit_above(&format!("✔ Created {}", dest.display()));
                    env.ui.emit_above(&format!(
                        "Open the new profile with `luna {name}` or `{name}`."
                    ));
                }
                Err(error) => env
                    .ui
                    .set_transient_error(Some(format!("Create failed: {error}"))),
            }
        }
        SelectAction::MemoryProject { projects } => {
            if choice == 0 {
                st.memory_project_filter = None;
                env.agent.lock().await.set_memory_project_filter(None);
            } else if choice <= projects.len() {
                let project = projects[choice - 1].clone();
                st.memory_project_filter = Some(project.clone());
                env.agent
                    .lock()
                    .await
                    .set_memory_project_filter(Some(project.clone()));
            } else {
                st.modal = ActiveModal::InputModal {
                    title: "Filter Memory by Project".to_string(),
                    prompt: "Project name / slug (blank resets to all projects)".to_string(),
                    value: st.memory_project_filter.clone().unwrap_or_default(),
                    placeholder: None,
                    secret: false,
                    action: InputAction::MemoryCustomProject,
                };
            }
        }
        SelectAction::EditOrchestrator { names } => {
            if let Some(name) = names.get(choice).cloned() {
                if let Some(orch) = env.config.orchestrators.get(&name).cloned() {
                    // The picker return path (`restore_orchestrator_editor_from_draft`) reuses this
                    // snapshot, so the create path and this arm are the only two refresh points.
                    super::orchestrator::refresh_orchestrator_usage(env, st).await;
                    super::orchestrator::open_orchestrator_editor(st, name, orch, 0, true);
                }
            }
        }
        SelectAction::UseOrchestrator { names } => {
            if let Some(name) = names.get(choice).cloned() {
                if let Err(e) = super::orchestrator::apply_orchestrator(env, st, &name).await {
                    env.ui.set_transient_error(Some(e.to_string()));
                }
            }
        }
        SelectAction::InstructionsList { ids } => {
            if choice < ids.len() {
                super::instructions::open_instruction_item_menu(env.config, st, &ids[choice]);
            } else {
                super::instructions::open_instruction_add_method(st);
            }
        }
        SelectAction::InstructionsAddMethod => match choice {
            0 => super::instructions::open_instruction_create_input(st, String::new()),
            1 => super::instructions::open_instruction_ask_bg_model_input(st),
            _ => {}
        },
        SelectAction::InstructionItemMenu { id } => match choice {
            0 => {
                if let Err(e) = super::instructions::toggle_instruction(env, &id).await {
                    env.ui.set_transient_error(Some(e.to_string()));
                }
                super::instructions::open_instructions_list(env.config, st);
            }
            1 => {
                let initial = super::instructions::load_instructions(env.config)
                    .into_iter()
                    .find(|i| i.id == id)
                    .map(|i| i.body)
                    .unwrap_or_default();
                super::instructions::open_instruction_edit_input(st, id, initial);
            }
            2 => {
                let current = super::instructions::load_instructions(env.config)
                    .into_iter()
                    .find(|i| i.id == id)
                    .map(|i| i.body)
                    .unwrap_or_default();
                match super::instructions::suggest_instruction_with_bg_model(env, &current).await {
                    Ok(suggested) => {
                        super::instructions::open_instruction_edit_input(st, id, suggested);
                    }
                    Err(e) => {
                        env.ui
                            .set_transient_error(Some(format!("bg-model error: {e}")));
                        super::instructions::open_instruction_edit_input(st, id, current);
                    }
                }
            }
            3 => {
                if let Err(e) = super::instructions::delete_instruction(env, &id).await {
                    env.ui.set_transient_error(Some(e.to_string()));
                }
                super::instructions::open_instructions_list(env.config, st);
            }
            _ => {}
        },
    }
}

pub(crate) async fn finish_connect_action(
    env: &mut Env<'_>,
    st: &mut TuiState,
    result: Result<(), HarnessError>,
) {
    if let Err(error) = result {
        env.ui
            .set_transient_error(Some(format!("Provider setup failed: {error}")));
    }
    let ui_bg = env.ui.clone();
    let prov_bg = env.current_provider.clone();
    let mod_bg = env.current_model.clone();
    let cred_bg = env.cred_manager.clone();
    let sid_bg = env.session_id.clone();
    tokio::spawn(async move {
        refresh_antigravity_status_if_needed(&ui_bg, &prov_bg, &mod_bg, &cred_bg, Some(&sid_bg))
            .await;
    });
    open_connect_menu(st);
}

pub(crate) fn create_profile(
    env: &Env<'_>,
    name: &str,
    summary: String,
    copy_providers: bool,
) -> Result<std::path::PathBuf, HarnessError> {
    let seed = harness_core::profiles::default_profile()?;
    crate::commands::profile::create_profile_with(
        &env.config.paths.profiles_dir,
        env.config,
        name,
        summary,
        seed.persona,
        seed.behavior,
        copy_providers,
        &[],
        &[],
        None,
        None,
    )
}

/// Execute a value submitted from an [`ActiveModal::InputModal`].
pub async fn run_input_action(
    env: &mut Env<'_>,
    st: &mut TuiState,
    action: InputAction,
    value: String,
) {
    match action {
        InputAction::BypassAdbAddress => {
            let serial = value.trim().to_string();
            let serial = if serial.is_empty() {
                env.config.usage.ip_reset.device_serial.clone()
            } else {
                serial
            };
            if serial.is_empty() {
                env.ui.emit_above(&format!(
                    "{} Bypass not configured/working — no device address given.",
                    "✖".red().bold()
                ));
                return;
            }
            // Confirm first: persist/connect/arm only after the user verifies
            // the inspected device in the confirmation popup.
            open_bypass_confirm(env, st, &serial).await;
        }
        InputAction::DirPath { scope } => {
            let path = value.trim();
            if path.is_empty() {
                env.ui.emit_above("Workspace unchanged");
                return;
            }
            let expanded = harness_core::config::expand_tilde(path);
            if !std::path::PathBuf::from(expanded).is_dir() {
                env.ui
                    .set_transient_error(Some(format!("Directory not found: {path}")));
                open_dir_input(st, scope);
                return;
            }
            match scope {
                Some(is_global) => {
                    if let Err(error) =
                        apply_dir_choice(&env.ui, env.config, &env.agent, path, is_global).await
                    {
                        env.ui
                            .set_transient_error(Some(format!("Workspace change failed: {error}")));
                    }
                }
                None => open_dir_scope(st, path.to_string()),
            }
        }
        InputAction::ApiKeyLabel { provider } => {
            let label = if value.trim().is_empty() {
                format!("{provider}-primary")
            } else {
                value.trim().to_string()
            };
            st.modal = ActiveModal::InputModal {
                title: "Add Provider — API Key".to_string(),
                prompt: format!("API key for {provider} (masked)"),
                value: String::new(),
                placeholder: None,
                secret: true,
                action: InputAction::ApiKeySecret { provider, label },
            };
        }
        InputAction::ApiKeySecret { provider, label } => {
            if value.is_empty() {
                env.ui.emit_above("No key entered — nothing added");
                open_connect_menu(st);
                return;
            }
            match env
                .cred_manager
                .add_credential(&provider, &label, &value, true)
                .await
            {
                Ok(id) => env.ui.emit_above(&format!(
                    "✔ Credential '{label}' added for {provider} ({id})"
                )),
                Err(error) => env
                    .ui
                    .set_transient_error(Some(format!("Add credential failed: {error}"))),
            }
            let ui_bg = env.ui.clone();
            let prov_bg = env.current_provider.clone();
            let mod_bg = env.current_model.clone();
            let cred_bg = env.cred_manager.clone();
            let sid_bg = env.session_id.clone();
            tokio::spawn(async move {
                refresh_antigravity_status_if_needed(
                    &ui_bg,
                    &prov_bg,
                    &mod_bg,
                    &cred_bg,
                    Some(&sid_bg),
                )
                .await;
            });
            st.provider_items = build_provider_items(
                env.cred_manager.clone(),
                Some(&env.config.providers),
                env.current_provider,
            )
            .await;
            open_connect_menu(st);
        }
        InputAction::CustomProviderName => {
            let name = value.trim().to_lowercase();
            if name.is_empty() {
                env.ui.emit_above("No provider name entered — cancelled");
                open_connect_menu(st);
                return;
            }
            if !name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
            {
                env.ui.set_transient_error(Some(
                    "Provider name may only contain alphanumeric characters, hyphens, and underscores"
                        .to_string(),
                ));
                st.modal = ActiveModal::InputModal {
                    title: "Add Custom Provider — Name".to_string(),
                    prompt: "Invalid characters. Use alphanumeric, hyphen, underscore:".to_string(),
                    value: name,
                    placeholder: None,
                    secret: false,
                    action: InputAction::CustomProviderName,
                };
                return;
            }
            st.modal = ActiveModal::InputModal {
                title: format!("Add Custom Provider [{name}] — Endpoint"),
                prompt: format!("Base URL endpoint for {name} (e.g. https://api.example.com/v1)"),
                value: "http://localhost:8000/v1".to_string(),
                placeholder: None,
                secret: false,
                action: InputAction::CustomProviderEndpoint { provider: name },
            };
        }
        InputAction::CustomProviderEndpoint { provider } => {
            let endpoint = value.trim().to_string();
            if endpoint.is_empty() {
                env.ui.emit_above("No endpoint entered — cancelled");
                open_connect_menu(st);
                return;
            }
            st.modal = ActiveModal::InputModal {
                title: format!("Add Custom Provider [{provider}] — API Key"),
                prompt: format!("API key for {provider} (masked, leave blank if unauthenticated)"),
                value: String::new(),
                placeholder: None,
                secret: true,
                action: InputAction::CustomProviderApiKey { provider, endpoint },
            };
        }
        InputAction::CustomProviderApiKey { provider, endpoint } => {
            let key = if value.trim().is_empty() {
                "none".to_string()
            } else {
                value.trim().to_string()
            };
            let label = format!("{provider}-primary");

            let layers =
                harness_core::config::process_layers(crate::commands::config::catalog_defaults());
            if let Ok(ref layers) = layers {
                if let Err(err) = harness_core::config::set_in_file(
                    layers,
                    &format!("providers.{provider}.base_url"),
                    &endpoint,
                ) {
                    tracing::warn!(
                        "Failed to persist custom provider base_url to config file: {err}"
                    );
                }
            }

            let override_cfg = harness_core::config::ProviderOverride {
                base_url: Some(endpoint.clone()),
                models_endpoint: None,
                timeout_secs: None,
                context_window: None,
            };
            env.config
                .providers
                .insert(provider.clone(), override_cfg.clone());
            env.discovery.set_override(&provider, override_cfg);

            match env
                .cred_manager
                .add_credential(&provider, &label, &key, true)
                .await
            {
                Ok(id) => {
                    env.ui.emit_above(&format!(
                        "✔ Custom provider '{provider}' ({endpoint}) created with credential '{label}' ({id})"
                    ));
                }
                Err(error) => {
                    env.ui
                        .set_transient_error(Some(format!("Add credential failed: {error}")));
                }
            }

            st.provider_items = build_provider_items(
                env.cred_manager.clone(),
                Some(&env.config.providers),
                env.current_provider,
            )
            .await;

            open_connect_menu(st);
        }
        InputAction::CreateOrchestrator => {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                super::orchestrator::open_orchestrator_create(env, st, Some(trimmed.to_string()))
                    .await;
            }
        }
        InputAction::AutoCompactThreshold => {
            match harness_onboarding::compact_step::parse_threshold(&value) {
                Ok(threshold) => {
                    let (_, _, current_percent) = env.agent.lock().await.auto_compact_settings();
                    open_auto_compact_percent(st, threshold, current_percent);
                }
                Err(message) => {
                    let typed = value;
                    env.ui.set_transient_error(Some(message.clone()));
                    st.modal = ActiveModal::InputModal {
                        title: "Auto-compact — Threshold".to_string(),
                        prompt: format!("{message}. Blank keeps the default"),
                        value: typed,
                        placeholder: None,
                        secret: false,
                        action: InputAction::AutoCompactThreshold,
                    };
                }
            }
        }
        InputAction::AutoCompactPercent { threshold } => {
            match harness_onboarding::compact_step::parse_percent(&value) {
                Ok(percent) => {
                    if let Err(error) =
                        apply_auto_compact_values(&env.ui, &env.agent, threshold, percent).await
                    {
                        env.ui.set_transient_error(Some(format!(
                            "Auto-compact update failed: {error}"
                        )));
                    }
                }
                Err(message) => {
                    let typed = value;
                    env.ui.set_transient_error(Some(message.clone()));
                    st.modal = ActiveModal::InputModal {
                        title: "Auto-compact — Percentage".to_string(),
                        prompt: format!("{message}. Enter 1–100"),
                        value: typed,
                        placeholder: None,
                        secret: false,
                        action: InputAction::AutoCompactPercent { threshold },
                    };
                }
            }
        }
        InputAction::ProfileCreateName => {
            let name = value.trim().to_lowercase();
            if let Err(error) = harness_core::profiles::validate_name(&name) {
                env.ui
                    .set_transient_error(Some(format!("Invalid name: {error}")));
                st.modal = ActiveModal::InputModal {
                    title: "Create Profile — Name".to_string(),
                    prompt: "Lowercase letters, digits and '-'".to_string(),
                    value,
                    placeholder: None,
                    secret: false,
                    action: InputAction::ProfileCreateName,
                };
                return;
            }
            open_profile_create_summary(st, name);
        }
        InputAction::ProfileCreateSummary { name } => {
            let summary = if value.trim().is_empty() {
                "Custom profile".to_string()
            } else {
                value.trim().to_string()
            };
            open_profile_create_providers(st, name, summary);
        }
        InputAction::MemoryCustomProject => {
            let trimmed = value.trim();
            if trimmed.is_empty()
                || matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "reset" | "all" | "default" | "clear"
                )
            {
                st.memory_project_filter = None;
                env.agent.lock().await.set_memory_project_filter(None);
            } else {
                let project = trimmed.to_string();
                st.memory_project_filter = Some(project.clone());
                env.agent
                    .lock()
                    .await
                    .set_memory_project_filter(Some(project.clone()));
            }
        }
        InputAction::VoiceCustomName => {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                let arg = format!("voice name {trimmed}");
                if let Err(error) = handle_settings_command(
                    None,
                    &env.ui,
                    env.config,
                    &env.display_settings,
                    &mut st.process_expanded,
                    Some(&arg),
                )
                .await
                {
                    env.ui
                        .set_transient_error(Some(format!("Settings failed: {error}")));
                } else {
                    crate::commands::voice::live_tts::drop_live_tts_session();
                    st.voice_speech_queue.interrupt();
                }
            }
            open_settings_voice_menu(env, st, 1);
        }
        InputAction::InstructionCreate => {
            if let Err(e) = super::instructions::upsert_instruction(env, None, value).await {
                env.ui.set_transient_error(Some(e.to_string()));
            }
            // A held `auto` gate releases on the first active instruction.
            if st.decision_gate.is_some() && super::decision_gate::flush_decision_gate(env, st) {
                return;
            }
            super::instructions::open_instructions_list(env.config, st);
        }
        InputAction::InstructionEdit { id } => {
            if let Err(e) = super::instructions::upsert_instruction(env, Some(id), value).await {
                env.ui.set_transient_error(Some(e.to_string()));
            }
            super::instructions::open_instructions_list(env.config, st);
        }
        InputAction::DrawerSendSubagent { id, mode } => {
            let text = value.trim().to_string();
            if !text.is_empty() {
                // Waiting-message card, same design as a main-turn redirect:
                // push the message into the live turn with the cyan
                // `↳ redirecting now` tag (`result_formatted` -> tag), so it
                // shows capped at block_limit instead of a transient box.
                // Card text stays the raw message; the tag carries status.
                env.in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(crate::commands::chat::render::TurnProcessItem::user_message(&text));
                st.jump_to_latest();
                let outcome = match mode.as_str() {
                    "queue" => env.delegate_tool.queue_message(&id, &text).await,
                    "interrupt" => env.delegate_tool.interrupt(&id, &text).await,
                    _ => env.delegate_tool.steer(&id, &text).await,
                };
                let stamp = |status: &str| {
                    let mut tools = env
                        .in_flight_tools
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(item) = tools
                        .iter_mut()
                        .rev()
                        .find(|it| it.is_user_message() && it.output == text)
                    {
                        item.result_formatted = status.to_string();
                    }
                };
                match outcome {
                    Some(harness_core::tools::delegate::SubagentControlOutcome::SteeredNow) => {
                        stamp("↳ redirecting now");
                        env.ui.emit_above(&format!("Subagent [{id}]: steered now"))
                    }
                    Some(harness_core::tools::delegate::SubagentControlOutcome::Interrupted) => {
                        stamp("↳ interrupting with message");
                        env.ui.emit_above(&format!("Subagent [{id}]: interrupted"))
                    }
                    Some(
                        harness_core::tools::delegate::SubagentControlOutcome::ResumedWithMessage,
                    ) => {
                        stamp("↳ redirecting now");
                        env.ui
                            .emit_above(&format!("Subagent [{id}]: woke with your message"))
                    }
                    Some(harness_core::tools::delegate::SubagentControlOutcome::Queued) => {
                        // Queue = held until the subagent turn finishes (its
                        // own channel), unlike steer (next call) / interrupt
                        // (cut now). Tag says so explicitly.
                        if mode == "queue" {
                            stamp("⏸ held until the subagent finishes");
                        } else {
                            stamp("⏸ held until the running tool finishes");
                        }
                        env.ui.emit_above(&format!("Subagent [{id}]: queued"))
                    }
                    Some(_) => {
                        stamp("↳ redirecting now");
                        env.ui.emit_above(&format!("Subagent [{id}]: updated"))
                    }
                    None => {
                        stamp("↳ redirecting now");
                        env.ui.set_transient_error(Some(format!(
                            "Subagent [{id}] could not be reached (killed or missing channel)"
                        )))
                    }
                }
            }
        }
        InputAction::DrawerSendJob { id } => {
            let text = value.trim().to_string();
            if !text.is_empty() {
                if let Err(e) = env.bg_queue.send_input(&id, &text) {
                    env.ui
                        .set_transient_error(Some(format!("Send to job failed: {e}")));
                } else {
                    env.ui.emit_above(&format!("Sent input to job [{id}]"));
                }
            }
        }
        InputAction::InstructionAskBgModel => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                super::instructions::open_instructions_list(env.config, st);
                return;
            }
            match super::instructions::suggest_instruction_with_bg_model(env, trimmed).await {
                Ok(suggested) => {
                    super::instructions::open_instruction_create_input(st, suggested);
                }
                Err(e) => {
                    env.ui
                        .set_transient_error(Some(format!("bg-model error: {e}")));
                    super::instructions::open_instruction_create_input(st, trimmed.to_string());
                }
            }
        }
    }
}

pub(crate) fn open_settings_voice_menu(env: &Env<'_>, st: &mut TuiState, selected: usize) {
    let active_mark = |p: &str| {
        if env.config.voice.provider.eq_ignore_ascii_case(p) {
            " ✓"
        } else {
            ""
        }
    };
    let send_mode = if env.config.voice.auto_send {
        "Auto-send (default)"
    } else {
        "Verify before send"
    };
    let items = vec![
        if env.config.voice.enabled {
            "Disable Voice Mode".to_string()
        } else {
            "Enable Voice Mode".to_string()
        },
        format!("Voice · [{}]", env.config.voice.voice_name),
        format!("Voice Send Mode · [{send_mode}]"),
        format!(
            "Provider: Gemini (Gemini 3.5 Transcribe + Live Voice){}",
            active_mark("gemini")
        ),
        format!(
            "Provider: Antigravity (Google Live Voice){}",
            active_mark("antigravity")
        ),
        format!(
            "Provider: OpenAI (Whisper STT + TTS){}",
            active_mark("openai")
        ),
        format!(
            "Provider: Groq (Whisper STT + Edge TTS){}",
            active_mark("groq")
        ),
        format!(
            "Toggle Barge-in Interrupt · [{}]",
            if env.config.voice.enable_barge_in {
                "Enabled"
            } else {
                "Disabled"
            }
        ),
        "← Back to CLI Settings".to_string(),
    ];
    st.modal = ActiveModal::SelectModal {
        title: "Voice Mode Settings".to_string(),
        items,
        selected: selected.min(7),
        action: SelectAction::SettingsVoice,
    };
}

pub(crate) fn open_settings_voice_list_menu(env: &Env<'_>, st: &mut TuiState) {
    let catalog = crate::commands::voice::available_voices();
    let current = env.config.voice.voice_name.trim();
    let selected = catalog
        .iter()
        .position(|v| v.id.eq_ignore_ascii_case(current))
        .unwrap_or(0);
    let mut items: Vec<String> = catalog
        .iter()
        .map(|v| {
            let mark = if v.id.eq_ignore_ascii_case(current) {
                " ✓"
            } else {
                ""
            };
            format!("[{}] {} — {}{mark}", v.provider_label, v.id, v.description)
        })
        .collect();
    items.push("Custom voice ID...".to_string());
    items.push("← Back to Voice Settings".to_string());
    st.modal = ActiveModal::SelectModal {
        title: format!("Available Voices ({} built-in)", catalog.len()),
        items,
        selected,
        action: SelectAction::SettingsVoiceList,
    };
}

pub(crate) async fn apply_feature_live(env: &Env<'_>, feature: Feature, enabled: bool) {
    // `try_lock`, never `lock().await`: a running turn holds the agent for its whole duration, and
    // blocking on it here would freeze the screen. Report instead of stalling.
    let Ok(mut ag) = env.agent.try_lock() else {
        env.ui.set_transient_error(Some(format!(
            "{feature:?} was not changed — a turn is running, try again when it finishes"
        )));
        return;
    };
    env.feature_toggles.set(feature, enabled);
    let registry = {
        match feature {
            Feature::Memory => ag.set_memory_enabled(enabled),
            Feature::Notes => ag.set_notes_enabled(enabled),
            Feature::Skills => ag.set_skills_enabled(enabled),
            Feature::Mcp => ag.set_mcp_enabled(enabled),
        }
        ag.registry().clone()
    };
    if enabled && feature == Feature::Mcp {
        if let Err(err) =
            crate::commands::chat::helpers::ensure_mcp_servers_registered(&registry, env.config)
                .await
        {
            env.ui
                .set_transient_error(Some(format!("Failed to start MCP servers: {err}")));
        }
    }
}

pub(crate) async fn apply_feature_global(
    env: &mut Env<'_>,
    feature: Feature,
    enabled: bool,
    disabled_until: Option<u64>,
) -> Result<(), HarnessError> {
    let layers = harness_core::config::process_layers(crate::commands::config::catalog_defaults())?;
    let flag_str = if enabled { "true" } else { "false" };
    let (agent_key, until_key) = match feature {
        Feature::Mcp => ("agent.mcp_enabled", "features.mcp_disabled_until"),
        Feature::Skills => ("agent.skills_enabled", "features.skills_disabled_until"),
        Feature::Memory => ("agent.memory_enabled", "features.memory_disabled_until"),
        Feature::Notes => ("agent.notes_enabled", "features.notes_disabled_until"),
    };

    harness_core::config::set_in_file(&layers, agent_key, flag_str)?;
    if feature == Feature::Mcp {
        harness_core::config::set_in_file(&layers, "mcp.enabled", flag_str)?;
    }
    match disabled_until {
        Some(until) => {
            harness_core::config::set_in_file(&layers, until_key, &until.to_string())?;
        }
        None => {
            let _ = harness_core::config::unset_in_file(&layers, until_key)?;
        }
    }

    match feature {
        Feature::Mcp => {
            env.config.mcp.enabled = enabled;
            env.config.agent.mcp_enabled = enabled;
            env.config.features.mcp_disabled_until = disabled_until;
        }
        Feature::Skills => {
            env.config.agent.skills_enabled = enabled;
            env.config.features.skills_disabled_until = disabled_until;
        }
        Feature::Memory => {
            env.config.agent.memory_enabled = enabled;
            env.config.features.memory_disabled_until = disabled_until;
        }
        Feature::Notes => {
            env.config.agent.notes_enabled = enabled;
            env.config.features.notes_disabled_until = disabled_until;
        }
    }

    let now = harness_core::Config::current_unix_secs();
    let effective = enabled && !disabled_until.is_some_and(|u| now < u);
    apply_feature_live(env, feature, effective).await;
    Ok(())
}

pub(crate) async fn apply_memory_mode_choice(
    env: &mut Env<'_>,
    mode: harness_core::MemoryMode,
) -> Result<(), HarnessError> {
    let layers = harness_core::config::process_layers(crate::commands::config::catalog_defaults())?;
    if mode.is_background() {
        let (memory_dyn, notes_dyn) = {
            let ag = env.agent.lock().await;
            let mem: Arc<dyn MemoryEngine> = ag.memory().clone();
            let notes: Arc<dyn harness_core::NotesEngine> = ag.notes().clone();
            (mem, notes)
        };
        let provider = env
            .config
            .memory
            .background_provider
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(env.current_provider.as_str());
        let model = env
            .config
            .memory
            .background_model
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(env.current_model.as_str());
        let saver = crate::commands::chat::memory_writer::build_saver_for(
            env.config,
            &memory_dyn,
            notes_dyn,
            provider,
            model,
            env.session_id,
            env.cred_manager.clone(),
            env.discovery.clone(),
        )?;
        harness_core::config::set_in_file(&layers, "memory.mode", mode.as_str())?;
        env.config.memory.mode = mode;
        let mut ag = env.agent.lock().await;
        ag.set_background_saver(Some(Arc::new(saver)));
        ag.set_memory_enabled(env.feature_toggles.enabled(Feature::Memory));
        ag.set_notes_enabled(env.feature_toggles.enabled(Feature::Notes));
    } else {
        harness_core::config::set_in_file(&layers, "memory.mode", mode.as_str())?;
        env.config.memory.mode = mode;
        env.agent.lock().await.set_background_saver(None);
    }
    Ok(())
}

pub async fn apply_thinking_selection(
    env: &Env<'_>,
    st: &mut TuiState,
    effort: Option<ReasoningEffort>,
) {
    if st.active_turn.is_some() {
        env.ui.set_transient_error(Some(
            "Wait for or interrupt the active turn in this session before changing thinking level."
                .into(),
        ));
        return;
    }
    let mut ag = env.agent.lock().await;
    ag.set_reasoning_effort(effort);
    st.reasoning_effort = effort;
    drop(ag);
    // Persist globally as the user's sticky default so new sessions, switches,
    // and restarts reuse this level until the user changes it again.
    if let Ok(layers) =
        harness_core::config::process_layers(crate::commands::config::catalog_defaults())
    {
        if let Some(e) = effort {
            let _ =
                harness_core::config::set_in_file(&layers, "model.reasoning_effort", e.as_str());
        } else {
            let _ = harness_core::config::unset_in_file(&layers, "model.reasoning_effort");
        }
    }
    // Also mirror onto the session row (best-effort) for session metadata parity.
    let _ = env
        .store
        .set_reasoning_effort(env.session_id.as_str(), effort)
        .await;
    // Web-only mode serves turns from the daemon agent, not the local stub
    // above: push the new level there too so the live session follows the
    // picker immediately (the daemon persists it as well). Best-effort.
    if let Some(bridge) = &env.web_bridge {
        let _ = bridge
            .set_session_reasoning(env.session_id.as_str(), effort.map(|e| e.to_string()))
            .await;
    }
}

pub fn set_all_process_expanded(st: &mut TuiState, expanded: bool) {
    st.process_expanded = expanded;
    st.expanded_turns.clear();
    st.collapsed_turns.clear();
    if expanded {
        st.expanded_thinking.clear();
        st.expanded_live_thinking.clear();
        st.live_thinking_view = LiveThinkingView::Expanded;
    } else {
        st.expanded_thinking.clear();
        st.expanded_tools.clear();
        st.expanded_live_thinking.clear();
        st.expanded_live_tools.clear();
        st.live_thinking_view = LiveThinkingView::Tail;
    }
}

/// Execute a `ctrl+p` Command Palette action.
pub async fn run_palette_action(
    env: &mut Env<'_>,
    st: &mut TuiState,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    action: PaletteAction,
) -> Result<Flow, HarnessError> {
    match action {
        PaletteAction::NewSession => {
            create_new_session(env, st).await?;
        }
        PaletteAction::SwitchSession => {
            open_session_picker(env, st).await;
        }
        PaletteAction::SwitchModel => {
            open_provider_picker(env, st).await;
        }
        PaletteAction::CycleAgentMode => {
            apply_agent_mode(env, st, st.mode.cycle());
        }
        PaletteAction::SelectThinking => {
            open_thinking_picker(env, st).await;
        }
        PaletteAction::ToggleProcessDetails => {
            set_all_process_expanded(st, !st.process_expanded);
        }
        PaletteAction::ToggleTodoPanel => {
            env.ui.toggle_todo_collapsed();
        }
        PaletteAction::CompactContext => {
            return run_slash_command(env, st, terminal, "/compact", "/compact").await;
        }
        PaletteAction::ShowDiff => {
            return run_slash_command(env, st, terminal, "/diff", "/diff").await;
        }
        PaletteAction::ShowUsage => {
            return run_slash_command(env, st, terminal, "/usage", "/usage").await;
        }
        PaletteAction::ShowBackgroundJobs => {
            return run_slash_command(env, st, terminal, "/jobs", "/jobs").await;
        }
        PaletteAction::ShowHelp => {
            st.modal = ActiveModal::Help { scroll: 0 };
        }
        PaletteAction::SlashCommand(cmd) => {
            return run_slash_command(env, st, terminal, &cmd, &cmd).await;
        }
        PaletteAction::Quit => return Ok(Flow::Break),
    }
    Ok(Flow::Continue)
}
