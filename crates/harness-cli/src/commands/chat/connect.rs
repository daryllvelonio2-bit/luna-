//! `/connect` — the provider setup flow, inside the chat.
//!
//! The same job `luna setup` does, reached without leaving the conversation: add a provider's
//! API key, see which providers are connected, drop a key, and pull in a local Antigravity or
//! OpenCode login.
//!
//! It is built from the chat's own key primitives (`select_from_rx`, `input_from_rx`) rather than
//! `dialoguer`: the chat owns stdin in raw mode with a key reader thread attached, and a second
//! reader on the same fd would race it for keystrokes.

use std::io::Write;
use std::sync::Arc;

use colored::Colorize;

use harness_core::session::SqliteSessionStore;
use harness_core::{HarnessError, SessionStore};
use harness_providers::{get_provider_catalog, CredentialManager, RotationStrategy};

use super::super::chat::AppKey;
use super::ui::ChatUi;

/// The action `/connect` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectAction {
    AddKey,
    ListKeys,
    SetPriority,
    RemoveKey,
    ImportAntigravity,
    ImportOpencode,
    ImportCodex,
    RotationStrategy,
    ResetCooldowns,
    Back,
}

impl ConnectAction {
    fn label(self) -> &'static str {
        match self {
            ConnectAction::AddKey => "Add provider API key",
            ConnectAction::ListKeys => "List connected providers",
            ConnectAction::SetPriority => "Set priority credential",
            ConnectAction::RemoveKey => "Remove a credential",
            ConnectAction::ImportAntigravity => "Import Antigravity / Google",
            ConnectAction::ImportOpencode => "Import OpenCode / Shiina",
            ConnectAction::ImportCodex => "Import Codex / ChatGPT",
            ConnectAction::RotationStrategy => "Set rotation strategy",
            ConnectAction::ResetCooldowns => "Reset cooldowns",
            ConnectAction::Back => "Back to chat",
        }
    }
}

/// Run the connect flow.
///
/// Returns `Err` only when the flow could not be entered at all; a failed sub-action is reported
/// in the chat and the flow continues, so one bad key does not end the session.
pub(crate) async fn handle_connect_command(
    key_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppKey>,
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
    session_id: Option<&str>,
    store: Option<&Arc<SqliteSessionStore>>,
) -> Result<(), HarnessError> {
    // The chat's own keys are read from this channel, so anything already queued belongs to the
    // command line the user just typed, not to this menu.
    while key_rx.try_recv().is_ok() {}

    loop {
        let Some(action) = pick_action(key_rx, ui).await else {
            // Esc from the menu: back to the chat, not out of the session.
            ui.clear_box_on_exit();
            ui.draw_initial_box();
            return Ok(());
        };

        let outcome = match action {
            ConnectAction::AddKey => add_key(key_rx, ui, cred_manager).await,
            ConnectAction::ListKeys => list_keys(ui, cred_manager).await,
            ConnectAction::SetPriority => {
                set_priority(key_rx, ui, cred_manager, session_id, store).await
            }
            ConnectAction::RemoveKey => remove_key(key_rx, ui, cred_manager).await,
            ConnectAction::ImportAntigravity => import_antigravity(ui, cred_manager).await,
            ConnectAction::ImportOpencode => import_opencode(ui, cred_manager).await,
            ConnectAction::ImportCodex => import_codex(ui, cred_manager).await,
            ConnectAction::RotationStrategy => set_strategy(key_rx, ui, cred_manager).await,
            ConnectAction::ResetCooldowns => reset_cooldowns(key_rx, ui, cred_manager).await,
            ConnectAction::Back => {
                ui.clear_box_on_exit();
                ui.draw_initial_box();
                return Ok(());
            }
        };

        if let Err(error) = outcome {
            ui.clear_box_on_exit();
            ui.draw_initial_box();
            ui.emit_above(&format!("{} {}", "✖".red().bold(), error.to_string().red()));
            return Ok(());
        }

        // Each action leaves the composer where it was found, so redraw it before the next
        // question. Without this the menu opens over a stale box and the prompt drifts.
        ui.clear_box_on_exit();
        ui.draw_initial_box();
    }
}

/// The menu of connect actions.
async fn pick_action(
    key_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppKey>,
    ui: &ChatUi,
) -> Option<ConnectAction> {
    const ACTIONS: [ConnectAction; 10] = [
        ConnectAction::AddKey,
        ConnectAction::ListKeys,
        ConnectAction::SetPriority,
        ConnectAction::RemoveKey,
        ConnectAction::ImportAntigravity,
        ConnectAction::ImportOpencode,
        ConnectAction::ImportCodex,
        ConnectAction::RotationStrategy,
        ConnectAction::ResetCooldowns,
        ConnectAction::Back,
    ];

    let items: Vec<String> = ACTIONS.iter().map(|a| a.label().to_string()).collect();
    let index =
        super::commands::select_from_rx(key_rx, ui, "Connect a provider", &items, 0, false, false)
            .await?;

    ACTIONS.get(index).copied()
}

/// Ids of every provider that has at least one stored credential.
pub(crate) async fn connected_providers(cred_manager: &CredentialManager) -> Vec<String> {
    cred_manager.get_loaded_providers().await
}

/// A plain-text report of every stored credential, for the TUI's text modal.
pub(crate) async fn list_keys_text(cred_manager: &CredentialManager) -> String {
    let mut any = false;
    let mut out = String::new();
    let loaded = cred_manager.get_loaded_providers().await;
    let mut catalog = get_provider_catalog();
    // This is the credentials report, not a model picker, so a genuinely unknown pool is
    // still listed (it is how the user sees and removes it) — but under its canonical id,
    // and never beside a catalog row it merely aliases.
    for id in &loaded {
        let clean = harness_providers::catalog::canonical_provider_key(id);
        if harness_providers::catalog::find_provider(&clean).is_none()
            && !catalog
                .iter()
                .any(|p| harness_providers::catalog::canonical_provider_key(&p.id) == clean)
        {
            catalog.push(harness_providers::catalog::custom_provider_descriptor(
                &clean, "",
            ));
        }
    }
    for provider in catalog {
        let creds = cred_manager.get_credentials(&provider.id).await;
        if creds.is_empty() {
            continue;
        }
        any = true;
        out.push_str(&format!("{} ({})\n", provider.display_name, provider.id));
        for cred in creds {
            let flags = [
                cred.is_priority.then_some("priority"),
                cred.is_temporarily_disabled.then_some("cooldown"),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
            let flags = if flags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", flags)
            };
            out.push_str(&format!(
                "    {} — used {} time(s){}\n",
                cred.label, cred.usage_count, flags
            ));
        }
    }

    if any {
        out.trim_end().to_string()
    } else {
        "No providers connected yet — add one above".to_string()
    }
}

/// The providers a key can be added for, with the ones already connected marked.
pub(crate) async fn provider_items(
    cred_manager: &CredentialManager,
    config_providers: Option<
        &std::collections::BTreeMap<String, harness_core::config::ProviderOverride>,
    >,
) -> Vec<(String, bool)> {
    let loaded = cred_manager.get_loaded_providers().await;
    let mut catalog = get_provider_catalog();

    // Only deliberately declared endpoints earn a `Custom (...)` row here, mirroring the
    // model pickers; credential pools — canonical or not — never invent one.
    let mut custom_ids = Vec::new();
    if let Some(cfgs) = config_providers {
        for (id, ov) in cfgs {
            let key = harness_providers::catalog::canonical_provider_key(id);
            let has_endpoint = ov.base_url.as_deref().is_some_and(|u| !u.trim().is_empty());
            if key != "custom"
                && has_endpoint
                && harness_providers::catalog::find_provider(id).is_none()
                && !custom_ids.contains(id)
                && !catalog
                    .iter()
                    .any(|p| harness_providers::catalog::canonical_provider_key(&p.id) == key)
            {
                custom_ids.push(id.clone());
            }
        }
    }
    for id in custom_ids {
        catalog.push(harness_providers::catalog::custom_provider_descriptor(
            &id, "",
        ));
    }

    catalog
        .into_iter()
        .map(|p| {
            let connected = loaded.iter().any(|l| {
                harness_providers::catalog::canonical_provider_key(l)
                    == harness_providers::catalog::canonical_provider_key(&p.id)
            });
            let tag = if connected { " [connected]" } else { "" };
            (format!("{} ({}){}", p.display_name, p.id, tag), connected)
        })
        .collect()
}

/// Add an API key for a provider.
async fn add_key(
    key_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppKey>,
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
) -> Result<(), HarnessError> {
    let providers = provider_items(cred_manager, None).await;
    let items: Vec<String> = providers.iter().map(|(label, _)| label.clone()).collect();

    let Some(index) =
        super::commands::select_from_rx(key_rx, ui, "Select provider", &items, 0, false, false)
            .await
    else {
        return Ok(());
    };

    let provider_id = provider_id_of(&providers[index].0).to_string();

    let (target_provider, default_label) = if provider_id == "custom" {
        let Some(name) =
            super::commands::input_from_rx(key_rx, "Custom provider name (e.g. coarena, vllm)")
                .await
        else {
            return Ok(());
        };
        let name = name.trim().to_lowercase();
        if name.is_empty() {
            ui.emit_above(&format!(
                "{} No provider name entered — cancelled",
                "•".dimmed()
            ));
            return Ok(());
        }
        let Some(endpoint) = super::commands::input_from_rx(
            key_rx,
            &format!("Base URL endpoint for {name} (e.g. https://api.example.com/v1)"),
        )
        .await
        else {
            return Ok(());
        };
        let endpoint = endpoint.trim().to_string();
        if endpoint.is_empty() {
            ui.emit_above(&format!("{} No endpoint entered — cancelled", "•".dimmed()));
            return Ok(());
        }
        let layers =
            harness_core::config::process_layers(crate::commands::config::catalog_defaults());
        if let Ok(ref layers) = layers {
            if let Err(error) = harness_core::config::set_in_file(
                layers,
                &format!("providers.{name}.base_url"),
                &endpoint,
            ) {
                tracing::warn!("could not persist the base URL for '{name}': {error}");
            }
        }
        (name.clone(), format!("{name}-primary"))
    } else {
        (provider_id.clone(), format!("{provider_id}-primary"))
    };

    let Some(label) = super::commands::input_from_rx(key_rx, "Credential label").await else {
        return Ok(());
    };
    let label = if label.trim().is_empty() {
        default_label
    } else {
        label.trim().to_string()
    };

    // The key is typed into the chat's composer, which echoes what it receives. A secret that
    // echoes is a secret in the scrollback, so the prompt is masked by hand: the characters are
    // taken but only a dot is shown.
    let Some(api_key) = masked_input(key_rx, "API key (masked)").await else {
        return Ok(());
    };
    let api_key = if api_key.is_empty() && provider_id == "custom" {
        "none".to_string()
    } else if api_key.is_empty() {
        ui.emit_above(&format!("{} No key entered — nothing added", "•".dimmed()));
        return Ok(());
    } else {
        api_key
    };

    let id = cred_manager
        .add_credential(&target_provider, &label, &api_key, true)
        .await?;

    ui.emit_above(&format!(
        "{} Credential '{}' added for {} ({})",
        "✔".green().bold(),
        label.bold(),
        target_provider.cyan(),
        id.dimmed()
    ));
    Ok(())
}

/// The provider id out of a rendered menu label like `NVIDIA NIM (nvidia)`.
pub(crate) fn provider_id_of(label: &str) -> &str {
    let clean = label
        .trim_end()
        .strip_suffix("[connected]")
        .unwrap_or(label)
        .trim();
    match clean.rfind('(') {
        Some(open) => clean[open + 1..].trim_end_matches(')').trim(),
        None => clean,
    }
}

/// Type a secret without echoing it.
async fn masked_input(
    key_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppKey>,
    prompt: &str,
) -> Option<String> {
    print!("{}: ", prompt.bold().cyan());
    let _ = std::io::stdout().flush();

    let mut secret = String::new();
    while let Some(key) = key_rx.recv().await {
        match key {
            AppKey::Char(c) if !c.is_control() => {
                secret.push(c);
                print!("*");
                let _ = std::io::stdout().flush();
            }
            AppKey::Backspace => {
                if secret.pop().is_some() {
                    print!("\x08 \x08");
                    let _ = std::io::stdout().flush();
                }
            }
            AppKey::Enter => {
                println!();
                let _ = std::io::stdout().flush();
                return Some(secret);
            }
            AppKey::Escape | AppKey::CtrlC | AppKey::Ctrl('c') => {
                println!();
                let _ = std::io::stdout().flush();
                return None;
            }
            _ => {}
        }
    }
    None
}

/// List what is connected.
async fn list_keys(ui: &ChatUi, cred_manager: &Arc<CredentialManager>) -> Result<(), HarnessError> {
    let mut any = false;
    for provider in get_provider_catalog() {
        let creds = cred_manager.get_credentials(&provider.id).await;
        if creds.is_empty() {
            continue;
        }
        any = true;
        ui.emit_above(&format!(
            "{} {}",
            provider.display_name.bold(),
            format!("({})", provider.id).dimmed()
        ));
        for cred in creds {
            let flags = [
                cred.is_priority.then_some("priority"),
                cred.is_temporarily_disabled.then_some("cooldown"),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
            let flags = if flags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", flags)
            };
            ui.emit_above(&format!(
                "    {} — used {} time(s){}",
                cred.label.green(),
                cred.usage_count,
                flags.dimmed()
            ));
        }
    }

    if !any {
        ui.emit_above(&format!(
            "{} No providers connected yet — add one above",
            "•".dimmed()
        ));
    }
    Ok(())
}

/// Remove a credential.
async fn remove_key(
    key_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppKey>,
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
) -> Result<(), HarnessError> {
    let mut connected: Vec<String> = Vec::new();
    for provider in get_provider_catalog() {
        if !cred_manager.get_credentials(&provider.id).await.is_empty() {
            connected.push(provider.id.clone());
        }
    }

    if connected.is_empty() {
        ui.emit_above(&format!(
            "{} Nothing to remove — no providers connected",
            "•".dimmed()
        ));
        return Ok(());
    }

    let Some(index) = super::commands::select_from_rx(
        key_rx,
        ui,
        "Provider to remove from",
        &connected,
        0,
        false,
        false,
    )
    .await
    else {
        return Ok(());
    };
    let provider = connected[index].clone();

    let creds = cred_manager.get_credentials(&provider).await;
    let items: Vec<String> = creds
        .iter()
        .map(|c| format!("{} (used {})", c.label, c.usage_count))
        .collect();

    let Some(cred_index) = super::commands::select_from_rx(
        key_rx,
        ui,
        &format!("Credential of {}", provider),
        &items,
        0,
        false,
        false,
    )
    .await
    else {
        return Ok(());
    };
    let target = creds[cred_index].id.clone();

    let removed = cred_manager.remove_credential(&provider, &target).await?;
    ui.emit_above(&format!(
        "{} Credential removed from {}",
        if removed {
            "✔".green().bold()
        } else {
            "✖".red().bold()
        },
        provider.cyan()
    ));
    Ok(())
}

/// Choose which credential is used first for a provider.
async fn set_priority(
    key_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppKey>,
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
    session_id: Option<&str>,
    store: Option<&Arc<SqliteSessionStore>>,
) -> Result<(), HarnessError> {
    let mut connected: Vec<String> = Vec::new();
    for provider in get_provider_catalog() {
        if !cred_manager.get_credentials(&provider.id).await.is_empty() {
            connected.push(provider.id.clone());
        }
    }

    if connected.is_empty() {
        ui.emit_above(&format!(
            "{} Nothing to prioritize — no providers connected",
            "•".dimmed()
        ));
        return Ok(());
    }

    let provider = if connected.len() == 1 {
        connected[0].clone()
    } else {
        let Some(index) = super::commands::select_from_rx(
            key_rx,
            ui,
            "Provider to set priority for",
            &connected,
            0,
            false,
            false,
        )
        .await
        else {
            return Ok(());
        };
        connected[index].clone()
    };

    let creds = cred_manager.get_credentials(&provider).await;
    if creds.is_empty() {
        ui.emit_above(&format!(
            "{} No credentials found for {}",
            "•".dimmed(),
            provider.cyan()
        ));
        return Ok(());
    }

    let mut initial_selection = 0;
    let items: Vec<String> = creds
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if c.is_priority {
                initial_selection = i;
            }
            let mut tags = Vec::new();
            if c.is_priority {
                tags.push("current priority");
            }
            if c.is_temporarily_disabled {
                tags.push("cooldown");
            }
            let tag_str = if tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", tags.join(", "))
            };
            format!("{} (used {}){}", c.label, c.usage_count, tag_str)
        })
        .collect();

    let Some(cred_index) = super::commands::select_from_rx(
        key_rx,
        ui,
        &format!("Credential of {}", provider),
        &items,
        initial_selection,
        false,
        false,
    )
    .await
    else {
        return Ok(());
    };

    let target = &creds[cred_index];

    let is_session = if let Some(sid) = session_id {
        let has_override = cred_manager
            .get_session_priority_credential(sid, &provider)
            .is_some();
        let mut scope_items = vec![
            "This session only".to_string(),
            "Globally (default for all sessions)".to_string(),
        ];
        if has_override {
            scope_items.push("Clear session priority (use global default)".to_string());
        }
        let Some(choice) = super::commands::select_from_rx(
            key_rx,
            ui,
            &format!("Prioritize {} ({}) for", target.label, provider),
            &scope_items,
            0,
            false,
            false,
        )
        .await
        else {
            return Ok(());
        };
        match choice {
            0 => Some(true),
            1 => Some(false),
            _ => {
                if let Some(store) = store {
                    if let Err(error) = store.clear_credential_priority(sid, &provider).await {
                        ui.emit_above(&format!(
                            "{} Clearing the session priority failed: {}",
                            "✖".red().bold(),
                            error
                        ));
                        return Ok(());
                    }
                }
                cred_manager.clear_session_priority_credential(sid, &provider);
                ui.emit_above(&format!(
                    "{} Cleared session priority override for {} (following global default)",
                    "✔".green().bold(),
                    provider.cyan()
                ));
                return Ok(());
            }
        }
    } else {
        None
    };

    if let (Some(true), Some(sid)) = (is_session, session_id) {
        if let Some(store) = store {
            if let Err(error) = store
                .set_credential_priority(sid, &provider, &target.id)
                .await
            {
                ui.emit_above(&format!(
                    "{} Setting the session priority failed: {}",
                    "✖".red().bold(),
                    error
                ));
                return Ok(());
            }
        }
        cred_manager.set_session_priority_credential(sid, &provider, &target.id);
        ui.emit_above(&format!(
            "{} Credential '{}' set as priority for this session ({})",
            "✔".green().bold(),
            target.label.green(),
            provider.cyan()
        ));
    } else {
        if let Some(sid) = session_id {
            if let Some(store) = store {
                if let Err(error) = store.clear_credential_priority(sid, &provider).await {
                    ui.emit_above(&format!(
                        "{} Clearing the session priority failed: {}",
                        "✖".red().bold(),
                        error
                    ));
                    return Ok(());
                }
            }
            cred_manager.clear_session_priority_credential(sid, &provider);
        }
        let updated = cred_manager
            .set_priority_credential(&provider, &target.id)
            .await?;

        if updated {
            let current_strat = cred_manager.get_rotation_strategy(&provider).await;
            if current_strat != RotationStrategy::FillFirst
                && current_strat != RotationStrategy::Never
            {
                let _ = cred_manager
                    .set_rotation_strategy(&provider, RotationStrategy::FillFirst)
                    .await;
            }

            ui.emit_above(&format!(
                "{} Credential '{}' set as priority globally for {}",
                "✔".green().bold(),
                target.label.green(),
                provider.cyan()
            ));
        } else {
            ui.emit_above(&format!(
                "{} Failed to set priority credential",
                "✖".red().bold()
            ));
        }
    }
    Ok(())
}

/// Copy a local Antigravity login into the credential pool.
pub(crate) async fn import_antigravity(
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
) -> Result<(), HarnessError> {
    let detected = harness_providers::detect_antigravity_credentials()?;
    let http_client = harness_providers::build_http_client(10)?;
    let (id, label) =
        harness_providers::store_antigravity_credentials(cred_manager, &http_client, detected)
            .await?;

    ui.emit_above(&format!(
        "{} Antigravity credentials imported for {} ({})",
        "✔".green().bold(),
        label.bold(),
        id.dimmed()
    ));
    Ok(())
}

/// Copy local OpenCode credentials into the credential pool.
pub(crate) async fn import_opencode(
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
) -> Result<(), HarnessError> {
    let detected = harness_providers::detect_opencode_credentials_detailed()?;
    let skipped_oauth = detected.skipped_oauth_providers.clone();
    if detected.credentials.is_empty() {
        ui.emit_above(&format!(
            "{} No OpenCode credentials found on this machine",
            "•".dimmed()
        ));
        return Ok(());
    }

    for cred in detected.credentials {
        let id = cred_manager
            .add_credential(&cred.provider, &cred.label, &cred.api_key, cred.is_priority)
            .await?;
        // The metered free-tier token is a fallback: promoting it would make every request
        // wait out the provider's rate limiter while the account key sits unused in the pool.
        if cred.is_priority {
            ui.emit_above(&format!(
                "{} {} imported as the priority key ({})",
                "✔".green().bold(),
                cred.provider.cyan(),
                id.dimmed()
            ));
        } else {
            ui.emit_above(&format!(
                "{} {} imported as a fallback ({})",
                "✔".green().bold(),
                cred.provider.cyan(),
                id.dimmed()
            ));
        }
    }
    // The pool's priority flag only decides ordering under FillFirst; under the default rotation
    // the pool's first active row wins. The direct free route takes the `public` token by name
    // either way, so this only keeps the agent routes on the real account key.
    let _ = cred_manager
        .set_rotation_strategy("opencode", RotationStrategy::FillFirst)
        .await;
    if !skipped_oauth.is_empty() {
        ui.emit_above(&format!(
            "{} Skipped OAuth login(s) in OpenCode (no api key to import; use them through OpenCode itself): {}",
            "•".yellow(),
            skipped_oauth.join(", ")
        ));
    }
    Ok(())
}

/// Copy the Codex CLI's ChatGPT login into the credential pool.
///
/// The login is read from the CLI's own `auth.json` rather than asked for again, and the models it
/// buys are reachable straight from the API — no `codex exec`, no local server. A machine whose
/// Codex CLI is signed in with a plain OpenAI API key has no `tokens` object in that file, and it
/// is named here instead of being imported as something it is not.
pub(crate) async fn import_codex(
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
) -> Result<(), HarnessError> {
    let credentials = harness_providers::detect_codex_credentials()?;
    let id = cred_manager
        .add_credential(
            "codex",
            &credentials.label(),
            &credentials.to_secret(),
            true,
        )
        .await?;
    let _ = cred_manager
        .set_rotation_strategy("codex", RotationStrategy::FillFirst)
        .await;

    let models = match harness_providers::build_http_client(30) {
        Ok(http_client) => harness_providers::fetch_codex_models(&http_client, &credentials)
            .await
            .map(|models| models.len())
            .unwrap_or(0),
        Err(_) => 0,
    };

    ui.emit_above(&format!(
        "{} Codex imported as {} ({}) — {} model(s) available; pick one with /model",
        "✔".green().bold(),
        credentials.label().green(),
        id.dimmed(),
        models
    ));
    Ok(())
}

/// Choose how a provider's keys are picked.
async fn set_strategy(
    key_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppKey>,
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
) -> Result<(), HarnessError> {
    let mut connected: Vec<String> = Vec::new();
    for provider in get_provider_catalog() {
        if !cred_manager.get_credentials(&provider.id).await.is_empty() {
            connected.push(provider.id.clone());
        }
    }
    if connected.is_empty() {
        ui.emit_above(&format!("{} No providers connected yet", "•".dimmed()));
        return Ok(());
    }

    let Some(index) = super::commands::select_from_rx(
        key_rx,
        ui,
        "Provider to configure",
        &connected,
        0,
        false,
        false,
    )
    .await
    else {
        return Ok(());
    };
    let provider = connected[index].clone();

    const STRATEGIES: [(&str, RotationStrategy); 5] = [
        (
            "round_robin — cycle through keys evenly",
            RotationStrategy::RoundRobin,
        ),
        (
            "fill_first — use the first key until it fails",
            RotationStrategy::FillFirst,
        ),
        (
            "least_used — always pick the least-used key",
            RotationStrategy::LeastUsed,
        ),
        ("random — pick a key at random", RotationStrategy::Random),
        (
            "never — never rotate, only use priority key",
            RotationStrategy::Never,
        ),
    ];
    let items: Vec<String> = STRATEGIES
        .iter()
        .map(|(label, _)| label.to_string())
        .collect();

    let Some(strategy_index) = super::commands::select_from_rx(
        key_rx,
        ui,
        &format!("Strategy for {}", provider),
        &items,
        0,
        false,
        false,
    )
    .await
    else {
        return Ok(());
    };

    cred_manager
        .set_rotation_strategy(&provider, STRATEGIES[strategy_index].1)
        .await?;
    ui.emit_above(&format!(
        "{} Rotation strategy for {} set to {}",
        "✔".green().bold(),
        provider.cyan(),
        STRATEGIES[strategy_index].0.split(' ').next().unwrap_or("")
    ));
    Ok(())
}

/// Re-enable keys that are in cooldown.
async fn reset_cooldowns(
    key_rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppKey>,
    ui: &ChatUi,
    cred_manager: &Arc<CredentialManager>,
) -> Result<(), HarnessError> {
    let connected = connected_providers(cred_manager).await;

    let items: Vec<String> = std::iter::once("All providers".to_string())
        .chain(connected.iter().cloned())
        .collect();

    let Some(index) =
        super::commands::select_from_rx(key_rx, ui, "Reset cooldowns for", &items, 0, false, false)
            .await
    else {
        return Ok(());
    };

    let target = if index == 0 {
        None
    } else {
        Some(connected[index - 1].clone())
    };
    let count = cred_manager.reset_cooldowns(target.as_deref()).await?;
    ui.emit_above(&format!(
        "{} {} credential(s) re-enabled",
        "✔".green().bold(),
        count
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_id_is_read_out_of_its_menu_label() {
        assert_eq!(provider_id_of("NVIDIA NIM (nvidia)"), "nvidia");
        assert_eq!(provider_id_of("NVIDIA NIM (nvidia) [connected]"), "nvidia");
        assert_eq!(
            provider_id_of("Custom (OpenAI-compatible) (custom)"),
            "custom"
        );
        assert_eq!(provider_id_of("plain"), "plain");
    }

    #[tokio::test]
    async fn provider_items_includes_custom_providers() {
        let tmp = tempfile::tempdir().unwrap();
        let cred_path = tmp.path().join("credentials.json");
        let mgr = CredentialManager::new(Some(cred_path)).unwrap();
        mgr.add_credential("coarena", "coarena-primary", "secret-key", true)
            .await
            .unwrap();
        // A credential pool with no declared endpoint must not invent a provider row:
        // it has no base URL to resolve against, which is how alias pools such as
        // `opencode-zen` used to appear as extra "Custom (...)" providers.
        mgr.add_credential("mystery-pool", "mystery-1", "secret-key", true)
            .await
            .unwrap();

        let mut config_providers = std::collections::BTreeMap::new();
        config_providers.insert(
            "vllm-local".to_string(),
            harness_core::config::ProviderOverride {
                base_url: Some("http://localhost:8000/v1".to_string()),
                models_endpoint: None,
                timeout_secs: None,
                context_window: None,
            },
        );
        config_providers.insert(
            "coarena".to_string(),
            harness_core::config::ProviderOverride {
                base_url: Some("https://coarena.ai/api/v1".to_string()),
                models_endpoint: None,
                timeout_secs: None,
                context_window: None,
            },
        );

        let items = provider_items(&mgr, Some(&config_providers)).await;
        assert!(items.iter().any(|(lbl, _)| lbl.contains("coarena")));
        assert!(items.iter().any(|(lbl, _)| lbl.contains("vllm-local")));
        assert!(items.iter().any(|(lbl, _)| lbl.contains("custom")));
        assert!(
            !items.iter().any(|(lbl, _)| lbl.contains("mystery-pool")),
            "an undeclared credential pool must not appear as a provider: {items:?}"
        );
    }

    #[test]
    fn every_menu_entry_has_a_label() {
        const ACTIONS: [ConnectAction; 9] = [
            ConnectAction::AddKey,
            ConnectAction::ListKeys,
            ConnectAction::SetPriority,
            ConnectAction::RemoveKey,
            ConnectAction::ImportAntigravity,
            ConnectAction::ImportOpencode,
            ConnectAction::RotationStrategy,
            ConnectAction::ResetCooldowns,
            ConnectAction::Back,
        ];
        for action in ACTIONS {
            assert!(!action.label().is_empty());
        }
    }
}
