//! `/subagent` in the full-screen TUI: the ordered fallback list for `delegate_task` children.
//!
//! Distinct from `subagents.rs`, which renders the *running* subagent inspector. Bare `/subagent`
//! opens the configured list; choosing a slot opens Replace / Move / Remove; the trailing rows
//! append (until the five-slot cap) or clear. Every edit goes through the same
//! `save_subagent_list` the attended path uses, so persistence and live rotation stay identical.

use super::*;

pub(super) fn subagent_slot_label(selection: &harness_core::SubagentModelSpec) -> String {
    let effort = selection
        .thinking
        .map(|effort| format!(" · thinking {}", effort.as_str()))
        .unwrap_or_default();
    format!("{} ({}){}", selection.model, selection.provider, effort)
}

pub(crate) fn open_subagent_list(env: &Env<'_>, st: &mut TuiState) {
    let mut items: Vec<String> = env
        .config
        .subagents
        .iter()
        .enumerate()
        .map(|(index, selection)| format!("{}. {}", index + 1, subagent_slot_label(selection)))
        .collect();
    if env.config.subagents.len() < harness_core::SUBAGENT_MAX_SELECTIONS {
        items.push("Add slot…".to_string());
    }
    if !env.config.subagents.is_empty() {
        items.push("Clear all slots".to_string());
    }
    if items.is_empty() {
        items.push("Add slot…".to_string());
    }
    st.modal = ActiveModal::SelectModal {
        title: "Subagent fallbacks — delegate_task rotation (max 5)".to_string(),
        items,
        selected: 0,
        action: SelectAction::SubagentList,
    };
}

pub(super) fn open_subagent_slot_menu(env: &Env<'_>, st: &mut TuiState, index: usize) {
    let Some(selection) = env.config.subagents.get(index) else {
        open_subagent_list(env, st);
        return;
    };
    st.modal = ActiveModal::SelectModal {
        title: format!(
            "Subagent slot {}: {}",
            index + 1,
            subagent_slot_label(selection)
        ),
        items: vec![
            "Replace provider/model…".to_string(),
            "Move slot…".to_string(),
            "Remove slot".to_string(),
        ],
        selected: 0,
        action: SelectAction::SubagentSlotMenu { index },
    };
}

fn open_subagent_move_targets(env: &Env<'_>, st: &mut TuiState, index: usize) {
    let items: Vec<String> = env
        .config
        .subagents
        .iter()
        .enumerate()
        .map(|(other, selection)| {
            let marker = if other == index { " (current)" } else { "" };
            format!(
                "{}. {}{}",
                other + 1,
                subagent_slot_label(selection),
                marker
            )
        })
        .collect();
    st.modal = ActiveModal::SelectModal {
        title: format!("Move slot {} to position", index + 1),
        items,
        selected: index,
        action: SelectAction::SubagentMoveTarget { index },
    };
}

fn save_and_reopen(
    env: &mut Env<'_>,
    st: &mut TuiState,
    selections: Vec<harness_core::SubagentModelSpec>,
    notice: String,
) {
    // Web-only: persist via config file (daemon reads it), then push the new
    // fallback list to the live daemon session.
    let result = crate::commands::chat::commands::save_subagent_list(
        env.config,
        None,
        &env.cred_manager,
        &env.discovery,
        env.session_id,
        selections.clone(),
    );
    match result {
        Ok(()) => {
            if let Some(bridge) = &env.web_bridge {
                let fallbacks: Vec<serde_json::Value> = selections
                    .iter()
                    .map(|s| {
                        serde_json::json!({
                            "provider": s.provider,
                            "model": s.model,
                            "reasoning_effort": s.thinking.map(|e| e.as_str()),
                        })
                    })
                    .collect();
                let sid = env.session_id.clone();
                let b = bridge.clone();
                tokio::spawn(async move {
                    let _ = b
                        .set_session_config(
                            &sid,
                            serde_json::json!({ "subagent_fallbacks": fallbacks }),
                        )
                        .await;
                });
            }
            notify_setting_change(st, notice);
            open_subagent_list(env, st);
        }
        Err(error) => {
            env.ui
                .set_transient_error(Some(format!("Subagent list failed: {error}")));
            open_subagent_list(env, st);
        }
    }
}

/// Handle a selection from the `/subagent` list or slot menus.
pub(crate) async fn run_subagent_select_action(
    env: &mut Env<'_>,
    st: &mut TuiState,
    action: SelectAction,
    choice: usize,
) {
    match action {
        SelectAction::SubagentList => {
            let len = env.config.subagents.len();
            if choice < len {
                open_subagent_slot_menu(env, st, choice);
            } else if env.config.subagents.is_empty() || choice == len {
                // "Add slot…" (also the only row when the list is empty).
                if len >= harness_core::SUBAGENT_MAX_SELECTIONS {
                    env.ui.set_transient_error(Some(format!(
                        "Subagent list is full ({} slots); remove or replace a slot first.",
                        harness_core::SUBAGENT_MAX_SELECTIONS
                    )));
                    open_subagent_list(env, st);
                } else {
                    open_provider_picker_for(env, st, ModelTarget::SubagentSlot(None)).await;
                }
            } else {
                // "Clear all slots".
                save_and_reopen(
                    env,
                    st,
                    Vec::new(),
                    "✔ Subagent fallbacks cleared — children run on the session model".to_string(),
                );
            }
        }
        SelectAction::SubagentSlotMenu { index } => match choice {
            0 => {
                open_provider_picker_for(env, st, ModelTarget::SubagentSlot(Some(index))).await;
            }
            1 => open_subagent_move_targets(env, st, index),
            _ => {
                if index < env.config.subagents.len() {
                    let mut selections = env.config.subagents.clone();
                    let removed = selections.remove(index);
                    save_and_reopen(
                        env,
                        st,
                        selections,
                        format!(
                            "✔ Removed subagent slot {}: {} ({})",
                            index + 1,
                            removed.model,
                            removed.provider
                        ),
                    );
                } else {
                    open_subagent_list(env, st);
                }
            }
        },
        SelectAction::SubagentMoveTarget { index } => {
            if index >= env.config.subagents.len() || choice >= env.config.subagents.len() {
                open_subagent_list(env, st);
                return;
            }
            let mut selections = env.config.subagents.clone();
            let moved = selections.remove(index);
            selections.insert(choice, moved);
            save_and_reopen(
                env,
                st,
                selections,
                format!(
                    "✔ Subagent slot {} moved to position {}",
                    index + 1,
                    choice + 1
                ),
            );
        }
        _ => {}
    }
}

/// Apply a provider/model picked for a `/subagent` slot and reopen the list.
pub(crate) fn apply_subagent_slot_target(
    env: &mut Env<'_>,
    st: &mut TuiState,
    slot_idx: Option<usize>,
    provider: &str,
    model: &str,
    thinking: Option<ReasoningEffort>,
) -> Result<(), HarnessError> {
    let selection = harness_core::SubagentModelSpec {
        provider: provider.to_string(),
        model: model.to_string(),
        thinking,
    };
    let mut selections = env.config.subagents.clone();
    let notice = match slot_idx {
        Some(index) if index < selections.len() => {
            selections[index] = selection.clone();
            format!(
                "✔ Subagent slot {} replaced: {} ({})",
                index + 1,
                selection.model,
                selection.provider
            )
        }
        _ => {
            selections.push(selection.clone());
            format!(
                "✔ Subagent slot {} added: {} ({})",
                selections.len(),
                selection.model,
                selection.provider
            )
        }
    };
    crate::commands::chat::commands::save_subagent_list(
        env.config,
        None,
        &env.cred_manager,
        &env.discovery,
        env.session_id,
        selections.clone(),
    )?;
    if let Some(bridge) = &env.web_bridge {
        let fallbacks: Vec<serde_json::Value> = selections
            .iter()
            .map(|s| {
                serde_json::json!({
                    "provider": s.provider,
                    "model": s.model,
                    "reasoning_effort": s.thinking.map(|e| e.as_str()),
                })
            })
            .collect();
        let sid = env.session_id.clone();
        let b = bridge.clone();
        tokio::spawn(async move {
            let _ = b
                .set_session_config(&sid, serde_json::json!({ "subagent_fallbacks": fallbacks }))
                .await;
        });
    }
    st.pending_subagent_choice = None;
    notify_setting_change(st, notice);
    open_subagent_list(env, st);
    Ok(())
}
