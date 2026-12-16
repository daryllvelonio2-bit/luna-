//! `/subagent` — the ordered provider/model fallback list `delegate_task` children rotate through.
//!
//! Slot 1 runs every child; on a provider failure (rate limit, quota, auth, transient) the child
//! continues on the next slot in the same child session, so finished tool work is kept rather than
//! redone. The list is global config (`subagents:` in `~/.luna/config.yaml`), holds at most five
//! selections, and is resolved to live clients here — the delegate tool in `harness-core` has no
//! credential manager and cannot build them itself.
//!
//! An empty list is the absence of the feature: children run on the session model, exactly as
//! before `/subagent` existed. Orchestrator pools and named workers keep their explicitly chosen
//! model and never rotate onto this list.

use std::sync::Arc;

use colored::Colorize;
use tokio::sync::mpsc;

use harness_core::config::{Config, SubagentModelSpec, SUBAGENT_MAX_SELECTIONS};
use harness_core::tools::{DelegateTaskTool, SubagentPoolEntry};
use harness_core::HarnessError;
use harness_providers::{CredentialManager, GenericProviderClient, ModelDiscovery};

use super::picker::{pick_provider_and_model, select_from_rx};

/// Thinking levels offered when a slot is picked: keep (inherit/replace keeps its prior
/// override) or pin a fixed effort for the slot.
const THINKING_CHOICES: [&str; 5] = ["keep thinking", "low", "medium", "high", "xhigh"];
use crate::commands::chat::keys::AppKey;
use crate::commands::chat::ui::ChatUi;

/// Resolve the configured `/subagent` list to runnable pool entries, in rotation order.
///
/// A selection whose provider cannot be built is dropped with a warning naming it — one stale
/// provider id must not disable rotation for the slots that still work. The dropped slot is left
/// in the config file for the user to fix or remove with `/subagent`.
pub fn build_subagent_fallbacks(
    config: &Config,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    session_id: &str,
) -> Vec<SubagentPoolEntry> {
    let mut entries = Vec::with_capacity(config.subagents.len());
    for (index, selection) in config.subagents.iter().enumerate() {
        match GenericProviderClient::new(
            selection.provider.clone(),
            selection.model.clone(),
            cred_manager.clone(),
            discovery.clone(),
            config.providers.get(&selection.provider),
        ) {
            Ok(client) => entries.push(SubagentPoolEntry {
                client: Arc::new(client.with_session_id(session_id)),
                effort: selection.thinking,
                provider_id: selection.provider.clone(),
                model: selection.model.clone(),
            }),
            Err(error) => eprintln!(
                "subagent fallback slot {} ({} / {}) could not be built and will be skipped: {error}",
                index + 1,
                selection.provider,
                selection.model
            ),
        }
    }
    entries
}

/// Push the configured list onto a live delegate tool. Startup and session switches call this so a
/// config-only edit takes effect without restarting; an empty list clears rotation.
pub fn apply_subagent_fallbacks(
    delegate_tool: &DelegateTaskTool,
    config: &Config,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    session_id: &str,
) {
    delegate_tool.set_subagent_fallbacks(build_subagent_fallbacks(
        config,
        cred_manager,
        discovery,
        session_id,
    ));
}

/// Persist and live-apply a whole replacement list: one write for add, move, remove and clear.
pub fn save_subagent_list(
    config: &mut Config,
    delegate_tool: Option<&DelegateTaskTool>,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    session_id: &str,
    selections: Vec<SubagentModelSpec>,
) -> Result<(), HarnessError> {
    if selections.len() > SUBAGENT_MAX_SELECTIONS {
        return Err(HarnessError::ConfigurationError(format!(
            "subagent list has {} selections; at most {SUBAGENT_MAX_SELECTIONS} are allowed",
            selections.len()
        )));
    }
    for (index, selection) in selections.iter().enumerate() {
        if selection.provider.trim().is_empty() || selection.model.trim().is_empty() {
            return Err(HarnessError::ConfigurationError(format!(
                "subagent slot {} needs both a provider and a model",
                index + 1
            )));
        }
    }
    let layers = harness_core::config::process_layers(crate::commands::config::catalog_defaults())?;
    harness_core::config::set_subagents_in_file(&layers, &selections)?;
    config.subagents = selections;
    if let Some(tool) = delegate_tool {
        apply_subagent_fallbacks(tool, config, cred_manager, discovery, session_id);
    }
    Ok(())
}

fn empty_list_text() -> String {
    format!(
        "No subagent fallbacks configured — delegate_task children run on the session model.\nAdd one with {} (up to {} slots; slot 1 runs first, later slots take over on rate-limit/quota/auth/transient errors and continue the same subagent).",
        "/subagent add".cyan().bold(),
        SUBAGENT_MAX_SELECTIONS
    )
}

fn list_text(config: &Config) -> String {
    if config.subagents.is_empty() {
        return empty_list_text();
    }
    let mut text = format!(
        "Subagent fallback list ({} of {} slots) — slot 1 first; on a provider error the same subagent continues on the next slot:\n",
        config.subagents.len(),
        SUBAGENT_MAX_SELECTIONS
    );
    for (index, selection) in config.subagents.iter().enumerate() {
        let effort = selection
            .thinking
            .map(|effort| format!(" · thinking {}", effort.as_str()))
            .unwrap_or_default();
        text.push_str(&format!(
            "  {}. {} ({}){}\n",
            index + 1,
            selection.model.cyan(),
            selection.provider.dimmed(),
            effort.dimmed()
        ));
    }
    text.push_str(&format!(
        "\n{} add · {} replace <n> · {} move <n> <m> · {} remove <n> · {} clear",
        "/subagent".cyan(),
        "/subagent".cyan(),
        "/subagent".cyan(),
        "/subagent".cyan(),
        "/subagent clear".yellow()
    ));
    text
}

/// `/subagent` on the attended (non-full-screen) path: list, pick, and edit the fallback list.
///
/// Bare `/subagent` lists; `add`/`replace <n>` open the provider → model picker; `move`, `remove`
/// and `clear` edit directly. The full-screen TUI routes bare `/subagent` to its list modal
/// instead and only reaches this handler for the typed forms.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_subagent_command(
    mut key_rx: Option<&mut mpsc::UnboundedReceiver<AppKey>>,
    ui: &ChatUi,
    config: &mut Config,
    cred_manager: &Arc<CredentialManager>,
    discovery: &Arc<ModelDiscovery>,
    current_provider: &str,
    current_model: &str,
    session_id: &str,
    delegate_tool: Option<&DelegateTaskTool>,
    arg: Option<&str>,
) -> Result<(), HarnessError> {
    let arg = arg.unwrap_or("").trim();
    let mut words = arg.split_whitespace();
    let Some(verb) = words.next() else {
        ui.emit_above(&list_text(config));
        return Ok(());
    };
    let rest: Vec<&str> = words.collect();

    match verb.to_ascii_lowercase().as_str() {
        "list" | "show" | "status" => ui.emit_above(&list_text(config)),
        "clear" | "reset" | "off" => {
            save_subagent_list(
                config,
                delegate_tool,
                cred_manager,
                discovery,
                session_id,
                Vec::new(),
            )?;
            ui.emit_above(&format!(
                "{} Subagent fallbacks cleared — delegate_task children run on the session model.",
                "✔".green().bold()
            ));
        }
        "remove" | "delete" | "rm" => {
            let Some(slot) = rest.first().and_then(|value| value.parse::<usize>().ok()) else {
                ui.emit_above(&format!(
                    "{} Usage: {} <n>",
                    "✖".red().bold(),
                    "/subagent remove".cyan()
                ));
                return Ok(());
            };
            if slot == 0 || slot > config.subagents.len() {
                ui.emit_above(&format!(
                    "{} No subagent slot {slot} (list has {}).",
                    "✖".red().bold(),
                    config.subagents.len()
                ));
                return Ok(());
            }
            let mut selections = config.subagents.clone();
            let removed = selections.remove(slot - 1);
            save_subagent_list(
                config,
                delegate_tool,
                cred_manager,
                discovery,
                session_id,
                selections,
            )?;
            ui.emit_above(&format!(
                "{} Removed subagent slot {slot}: {} ({}) in rotated order.",
                "✔".green().bold(),
                removed.model.cyan(),
                removed.provider.dimmed()
            ));
        }
        "move" => {
            let parsed: Option<(usize, usize)> = match (rest.first(), rest.get(1)) {
                (Some(from), Some(to)) => from.parse().ok().zip(to.parse().ok()),
                _ => None,
            };
            let Some((from, to)) = parsed else {
                ui.emit_above(&format!(
                    "{} Usage: {} <n> <m>",
                    "✖".red().bold(),
                    "/subagent move".cyan()
                ));
                return Ok(());
            };
            let len = config.subagents.len();
            if from == 0 || to == 0 || from > len || to > len {
                ui.emit_above(&format!(
                    "{} Slots are 1..={len}; got move {from} {to}.",
                    "✖".red().bold()
                ));
                return Ok(());
            }
            let mut selections = config.subagents.clone();
            let selection = selections.remove(from - 1);
            selections.insert(to - 1, selection);
            save_subagent_list(
                config,
                delegate_tool,
                cred_manager,
                discovery,
                session_id,
                selections,
            )?;
            ui.emit_above(&list_text(config));
        }
        "add" | "replace" => {
            let replace_idx = if verb.eq_ignore_ascii_case("replace") {
                let Some(slot) = rest.first().and_then(|value| value.parse::<usize>().ok()) else {
                    ui.emit_above(&format!(
                        "{} Usage: {} <n>",
                        "✖".red().bold(),
                        "/subagent replace".cyan()
                    ));
                    return Ok(());
                };
                if slot == 0 || slot > config.subagents.len() {
                    ui.emit_above(&format!(
                        "{} No subagent slot {slot} (list has {}).",
                        "✖".red().bold(),
                        config.subagents.len()
                    ));
                    return Ok(());
                }
                Some(slot - 1)
            } else {
                None
            };
            if replace_idx.is_none() && config.subagents.len() >= SUBAGENT_MAX_SELECTIONS {
                ui.emit_above(&format!(
                    "{} Subagent list is full ({SUBAGENT_MAX_SELECTIONS} slots). Remove or replace a slot first.",
                    "✖".red().bold()
                ));
                return Ok(());
            }
            let (seed_provider, seed_model) = match replace_idx {
                Some(index) => (
                    config.subagents[index].provider.clone(),
                    config.subagents[index].model.clone(),
                ),
                None => (
                    config
                        .subagents
                        .last()
                        .map(|selection| selection.provider.clone())
                        .unwrap_or_else(|| current_provider.to_string()),
                    config
                        .subagents
                        .last()
                        .map(|selection| selection.model.clone())
                        .unwrap_or_else(|| current_model.to_string()),
                ),
            };
            let Some((provider, model)) = pick_provider_and_model(
                key_rx.as_deref_mut(),
                ui,
                cred_manager,
                discovery,
                &seed_provider,
                &seed_model,
                false,
            )
            .await?
            else {
                ui.clear_box_on_exit();
                ui.draw_initial_box();
                return Ok(());
            };
            let thinking = match key_rx.as_deref_mut() {
                Some(rx) => {
                    match select_from_rx(
                        rx,
                        ui,
                        "Thinking for this subagent slot",
                        &THINKING_CHOICES.map(str::to_string),
                        0,
                        true,
                        false,
                    )
                    .await
                    {
                        Some(0) | None => {
                            replace_idx.and_then(|index| config.subagents[index].thinking)
                        }
                        Some(choice) => {
                            harness_core::ReasoningEffort::from_str_loose(THINKING_CHOICES[choice])
                        }
                    }
                }
                None => replace_idx.and_then(|index| config.subagents[index].thinking),
            };
            let selection = SubagentModelSpec {
                provider,
                model,
                thinking,
            };
            let mut selections = config.subagents.clone();
            let slot = match replace_idx {
                Some(index) => {
                    selections[index] = selection.clone();
                    index + 1
                }
                None => {
                    selections.push(selection.clone());
                    selections.len()
                }
            };
            save_subagent_list(
                config,
                delegate_tool,
                cred_manager,
                discovery,
                session_id,
                selections,
            )?;
            ui.clear_box_on_exit();
            ui.draw_initial_box();
            ui.emit_above(&format!(
                "{} Subagent slot {slot} → {} ({}) · {}\n{}",
                "✔".green().bold(),
                selection.model.cyan(),
                selection.provider.dimmed(),
                if replace_idx.is_some() {
                    "replaced"
                } else {
                    "added"
                },
                list_text(config)
            ));
        }
        _ => {
            ui.emit_above(&format!(
                "{} Usage: {} [add | replace <n> | move <n> <m> | remove <n> | clear]",
                "✖".red().bold(),
                "/subagent".cyan()
            ));
        }
    }
    Ok(())
}
