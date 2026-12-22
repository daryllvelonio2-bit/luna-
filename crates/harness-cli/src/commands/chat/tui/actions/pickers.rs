//! pickers

use super::*;

pub async fn open_provider_picker(env: &Env<'_>, st: &mut TuiState) {
    open_provider_picker_with_query(env, st, String::new()).await;
}

pub async fn open_provider_picker_for(env: &Env<'_>, st: &mut TuiState, target: ModelTarget) {
    open_provider_picker_with_target(env, st, target, String::new()).await;
}

pub async fn open_provider_picker_with_query(env: &Env<'_>, st: &mut TuiState, query: String) {
    open_provider_picker_with_target(env, st, ModelTarget::Session, query).await;
}

/// Load per-provider and per-(provider, model) turn counts from `usage.db`.
///
/// `source` narrows the count to one kind of turn — `Some(SOURCE_CHAT)` is a model's own turns,
/// `Some(SOURCE_DELEGATE)` is child runs; `None` counts every source, which is what the pickers
/// sort by.
pub(crate) async fn load_usage_counts(
    usage_db: Option<&std::path::Path>,
    source: Option<&str>,
) -> (
    std::collections::HashMap<String, u64>,
    std::collections::HashMap<(String, String), u64>,
) {
    let mut by_provider = std::collections::HashMap::new();
    let mut by_model = std::collections::HashMap::new();
    let Some(path) = usage_db else {
        return (by_provider, by_model);
    };
    let Ok(ledger) = harness_core::UsageLedger::open(Some(path.to_path_buf())) else {
        return (by_provider, by_model);
    };
    let filter = harness_core::UsageFilter {
        source: source.map(str::to_string),
        ..Default::default()
    };
    let Ok(buckets) = ledger
        .summarize(harness_core::GroupBy::Model, &filter)
        .await
    else {
        return (by_provider, by_model);
    };
    for bucket in buckets {
        if let Some((prov, model)) = bucket.key.split_once('/') {
            let prov_l = prov.to_lowercase();
            *by_provider.entry(prov_l.clone()).or_insert(0) += bucket.totals.turns;
            *by_model.entry((prov_l, model.to_string())).or_insert(0) += bucket.totals.turns;
        }
    }
    (by_provider, by_model)
}

/// Snapshot of the provider rows for the first `/models` step.
///
/// Kept separate from the modal so it can run on a background task: it reads the credential file
/// and probes the OpenCode daemon/binary, neither of which belongs on the render loop.
pub async fn build_provider_items(
    cred_manager: Arc<harness_providers::CredentialManager>,
    config_providers: Option<
        &std::collections::BTreeMap<String, harness_core::config::ProviderOverride>,
    >,
    current_provider: &str,
) -> Vec<ProviderPickerItem> {
    build_provider_items_with_usage(cred_manager, config_providers, current_provider, None).await
}

/// Snapshot of configured providers sorted from most used to least used.
pub async fn build_provider_items_with_usage(
    cred_manager: Arc<harness_providers::CredentialManager>,
    config_providers: Option<
        &std::collections::BTreeMap<String, harness_core::config::ProviderOverride>,
    >,
    current_provider: &str,
    usage_db: Option<&std::path::Path>,
) -> Vec<ProviderPickerItem> {
    let loaded = cred_manager.get_loaded_providers().await;
    let (usage_by_provider, _) = load_usage_counts(usage_db, None).await;
    let (has_opencode_daemon, has_opencode_cli) = tokio::task::spawn_blocking(|| {
        (
            harness_providers::read_opencode_service_info().is_some(),
            harness_providers::find_opencode_binary().is_ok(),
        )
    })
    .await
    .unwrap_or((false, false));

    let agy_creds = cred_manager.get_credentials("antigravity").await;
    let agy_primary = agy_creds
        .iter()
        .find(|c| c.is_priority && !c.is_temporarily_disabled)
        .or_else(|| agy_creds.iter().find(|c| !c.is_temporarily_disabled));
    let antigravity_account: Option<String> = agy_primary.and_then(|primary| {
        if !primary.label.is_empty() {
            return Some(primary.label.clone());
        }
        serde_json::from_str::<serde_json::Value>(&primary.api_key)
            .ok()
            .and_then(|val| {
                val.get("email")
                    .and_then(|e| e.as_str())
                    .map(str::to_string)
            })
            .filter(|email| !email.is_empty())
    });

    let catalog = harness_providers::get_provider_catalog();
    // Alias-aware matching: a credential pool stored as `opencode-zen` configures the
    // `opencode` catalog row, it does not configure a second, custom row beside it.
    let loaded_canonical: Vec<String> = loaded
        .iter()
        .map(|l| harness_providers::catalog::canonical_provider_key(l))
        .collect();
    let mut configured: Vec<_> = catalog
        .iter()
        .filter(|p| {
            let key = harness_providers::catalog::canonical_provider_key(&p.id);
            loaded_canonical.contains(&key)
                || p.id.eq_ignore_ascii_case(current_provider)
                || (p.id == "opencode" && has_opencode_daemon)
                || (p.id == "opencode-cli" && has_opencode_cli)
                // The direct free route reads the `opencode` pool (it sends the `public` free
                // token from it), so that pool being loaded configures it too.
                || (p.id == "opencode-free" && loaded_canonical.contains(&"opencode".to_string()))
        })
        .cloned()
        .collect();

    // A `Custom (...)` row is only for a provider the user deliberately declared in
    // `providers.<id>` with a base URL (e.g. a coarena-style endpoint). Credential pools
    // alone never invent one: an unknown or alias pool has no endpoint to resolve against,
    // and rows conjured from stale keys are exactly the clutter this picker used to show.
    let mut custom_ids = Vec::new();
    if let Some(cfgs) = config_providers {
        for (id, ov) in cfgs {
            let key = harness_providers::catalog::canonical_provider_key(id);
            let is_custom_non_catalog = harness_providers::catalog::find_provider(id).is_none();
            let has_endpoint = ov.base_url.as_deref().is_some_and(|u| !u.trim().is_empty());
            if key != "custom"
                && is_custom_non_catalog
                && has_endpoint
                && !custom_ids.iter().any(|existing: &String| {
                    harness_providers::catalog::canonical_provider_key(existing) == key
                })
                && !configured
                    .iter()
                    .any(|p| harness_providers::catalog::canonical_provider_key(&p.id) == key)
            {
                custom_ids.push(id.clone());
            }
        }
    }
    for id in custom_ids {
        configured.push(harness_providers::catalog::custom_provider_descriptor(
            &id, "",
        ));
    }

    let available = if configured.is_empty() {
        catalog
    } else {
        configured
    };

    let mut cred_usage: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    for (idx, p_id) in loaded.iter().enumerate() {
        // `get_loaded_providers()` is already ordered active-first, most-used-first.
        let rank_bonus = (loaded.len().saturating_sub(idx)) as u64;
        cred_usage.entry(p_id.to_lowercase()).or_insert(rank_bonus);
    }

    let mut items_with_score: Vec<(u64, usize, ProviderPickerItem)> =
        Vec::with_capacity(available.len());
    for (orig_idx, p) in available.into_iter().enumerate() {
        let is_current = p.id.eq_ignore_ascii_case(current_provider);
        let mut tags = Vec::new();
        if is_current {
            tags.push("active".to_string());
        }
        if loaded_canonical.contains(&harness_providers::catalog::canonical_provider_key(&p.id))
            || (p.id.eq_ignore_ascii_case("opencode-free")
                && loaded_canonical.contains(&"opencode".to_string()))
        {
            tags.push("configured".to_string());
        }
        if p.id.eq_ignore_ascii_case("opencode") && has_opencode_daemon {
            tags.push("daemon".to_string());
        } else if p.id.eq_ignore_ascii_case("opencode-cli") && has_opencode_cli {
            tags.push("cli".to_string());
        } else if p.id.eq_ignore_ascii_case("opencode-free") {
            tags.push("direct".to_string());
        } else if p.id.eq_ignore_ascii_case("antigravity") || p.id.eq_ignore_ascii_case("agy") {
            if let Some(account) = antigravity_account.clone() {
                tags.push(account);
            }
        }
        let key_l = p.id.to_lowercase();
        let score = usage_by_provider
            .get(&key_l)
            .copied()
            .unwrap_or_else(|| cred_usage.get(&key_l).copied().unwrap_or(0));
        items_with_score.push((
            score,
            orig_idx,
            ProviderPickerItem {
                id: p.id,
                display_name: p.display_name,
                tag: tags.join(" · "),
                is_current,
            },
        ));
    }
    items_with_score.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    items_with_score
        .into_iter()
        .map(|(_, _, item)| item)
        .collect()
}

/// Open the provider picker immediately from the cached rows, then refresh them off-loop.
pub async fn open_provider_picker_with_target(
    env: &Env<'_>,
    st: &mut TuiState,
    target: ModelTarget,
    query: String,
) {
    let highlight_provider = if matches!(target, ModelTarget::Approval) {
        resolve_approval_model(env, st).0
    } else {
        env.current_provider.clone()
    };
    let mut items = if highlight_provider.eq_ignore_ascii_case(env.current_provider) {
        st.provider_items.clone()
    } else {
        build_provider_items_with_usage(
            env.cred_manager.clone(),
            Some(&env.config.providers),
            &highlight_provider,
            Some(&env.config.paths.usage_db),
        )
        .await
    };
    let orch_count = env.config.orchestrators.len();
    let show_orchestrators = matches!(target, ModelTarget::Session) && orch_count > 0;
    let orch_active = st.active_orchestrator.is_some();
    if show_orchestrators {
        items.retain(|i| i.id != crate::commands::chat::tui::state::ORCHESTRATORS_PROVIDER_ID);
        if orch_active {
            for item in &mut items {
                item.is_current = false;
                let tags: Vec<&str> = item.tag.split(" · ").filter(|t| *t != "active").collect();
                item.tag = tags.join(" · ");
            }
        }
        let active_tag = if let Some(ref name) = st.active_orchestrator {
            format!("active: {name} · {orch_count} configured")
        } else {
            format!("{orch_count} configured")
        };
        items.insert(
            0,
            ProviderPickerItem {
                id: crate::commands::chat::tui::state::ORCHESTRATORS_PROVIDER_ID.to_string(),
                display_name: "Orchestrators".to_string(),
                tag: active_tag,
                is_current: orch_active,
            },
        );
    }
    let selected = items.iter().position(|i| i.is_current).unwrap_or(0);
    // Keep a still-pending startup `picker_loading` (set in `run` before the
    // first provider load lands) so an early `/model` shows "Loading
    // providers…" instead of an empty match; cleared in `apply_picker_load`
    // when the Providers load lands. With rows already cached the picker is
    // not loading, so the flag clears as before.
    if !st.provider_items.is_empty() {
        st.picker_loading = None;
    }
    st.modal = ActiveModal::ProviderPicker {
        target,
        query,
        items,
        selected,
    };
    super::trace_event("provider picker shown");

    let tx = st.picker_tx.clone();
    let cred_manager = env.cred_manager.clone();
    let config_providers = env.config.providers.clone();
    let usage_db = env.config.paths.usage_db.clone();
    let active_orch = st.active_orchestrator.clone();
    tokio::spawn(async move {
        let mut items = build_provider_items_with_usage(
            cred_manager,
            Some(&config_providers),
            &highlight_provider,
            Some(&usage_db),
        )
        .await;
        if show_orchestrators {
            if orch_active {
                for item in &mut items {
                    item.is_current = false;
                    let tags: Vec<&str> =
                        item.tag.split(" · ").filter(|t| *t != "active").collect();
                    item.tag = tags.join(" · ");
                }
            }
            let active_tag = if let Some(ref name) = active_orch {
                format!("active: {name} · {orch_count} configured")
            } else {
                format!("{orch_count} configured")
            };
            items.insert(
                0,
                ProviderPickerItem {
                    id: crate::commands::chat::tui::state::ORCHESTRATORS_PROVIDER_ID.to_string(),
                    display_name: "Orchestrators".to_string(),
                    tag: active_tag,
                    is_current: orch_active,
                },
            );
        }
        let _ = tx.send(crate::commands::chat::tui::state::PickerLoad::Providers(
            items,
        ));
    });
}

pub async fn open_models_for_provider(
    env: &Env<'_>,
    st: &mut TuiState,
    provider: &str,
    query: String,
) {
    open_models_for_target(env, st, ModelTarget::Session, provider, query).await;
}

pub async fn load_model_items_with_usage(
    discovery: &harness_providers::ModelDiscovery,
    cred_manager: &harness_providers::CredentialManager,
    provider: &str,
    current_provider: &str,
    current_model: &str,
    usage_db: Option<&std::path::Path>,
) -> Vec<ModelPickerItem> {
    let (_, usage_by_model) = load_usage_counts(usage_db, None).await;
    let mut models = discovery
        .get_models(provider, cred_manager, false)
        .await
        .unwrap_or_default();
    let def = harness_providers::catalog::get_default_model(provider).to_string();
    if !def.is_empty() && def != "default" && !models.contains(&def) {
        models.insert(0, def);
    }
    if provider.eq_ignore_ascii_case(current_provider) && !models.iter().any(|m| m == current_model)
    {
        models.insert(0, current_model.to_string());
    }

    let prov_l = provider.to_lowercase();
    let mut scored: Vec<(u64, usize, ModelPickerItem)> = models
        .into_iter()
        .enumerate()
        .map(|(orig_idx, m)| {
            let is_current = provider.eq_ignore_ascii_case(current_provider) && m == current_model;
            let count = usage_by_model
                .get(&(prov_l.clone(), m.clone()))
                .copied()
                .unwrap_or(0);
            (
                count,
                orig_idx,
                ModelPickerItem {
                    display_name: friendly_model_name(&m),
                    provider: provider.to_string(),
                    model: m,
                    is_current,
                },
            )
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, item)| item).collect()
}

/// Open the model picker on the first keystroke and fill it in when discovery answers.
pub async fn open_models_for_target(
    env: &Env<'_>,
    st: &mut TuiState,
    target: ModelTarget,
    provider: &str,
    query: String,
) {
    if provider == crate::commands::chat::tui::state::ORCHESTRATORS_PROVIDER_ID {
        super::orchestrator::open_orchestrator_use_list(env, st);
        return;
    }
    let provider_owned = provider.to_string();
    st.picker_loading = Some(provider_owned.clone());
    let is_approval_target = matches!(target, ModelTarget::Approval);
    st.modal = ActiveModal::ModelPicker {
        target,
        provider: provider_owned.clone(),
        provider_display: friendly_provider_name(provider),
        query,
        items: Vec::new(),
        selected: 0,
    };

    let tx = st.picker_tx.clone();
    let discovery = env.discovery.clone();
    let cred_manager = env.cred_manager.clone();
    let usage_db = env.config.paths.usage_db.clone();
    let (current_provider, current_model) = if is_approval_target {
        let (p, m, _, _) = resolve_approval_model(env, st);
        (p, m)
    } else {
        (env.current_provider.clone(), env.current_model.clone())
    };
    tokio::spawn(async move {
        let items = load_model_items_with_usage(
            discovery.as_ref(),
            cred_manager.as_ref(),
            &provider_owned,
            &current_provider,
            &current_model,
            Some(&usage_db),
        )
        .await;
        let _ = tx.send(crate::commands::chat::tui::state::PickerLoad::Models {
            provider: provider_owned,
            items,
        });
    });
}

/// Fold a background picker load into the modal that asked for it, preserving the user's query.
pub fn apply_picker_load(st: &mut TuiState, load: crate::commands::chat::tui::state::PickerLoad) {
    use crate::commands::chat::tui::state::PickerLoad;

    match load {
        PickerLoad::Providers(items) => {
            // The startup warm-up (or an open-picker refresh) landed: clear
            // `picker_loading` unless a ModelPicker for a specific provider
            // is currently loading (that flag belongs to the Models load).
            if !matches!(st.modal, ActiveModal::ModelPicker { .. }) {
                st.picker_loading = None;
            }
            st.provider_items = items.clone();
            if let ActiveModal::ProviderPicker {
                items: current,
                selected,
                ..
            } = &mut st.modal
            {
                let keep = *selected;
                *current = items;
                *selected = keep.min(current.len().saturating_sub(1));
            }
        }
        PickerLoad::Models { provider, items } => {
            if st.picker_loading.as_deref() == Some(provider.as_str()) {
                st.picker_loading = None;
            }
            if let ActiveModal::ModelPicker {
                provider: open_provider,
                items: current,
                selected,
                ..
            } = &mut st.modal
            {
                if open_provider == &provider {
                    let keep = *selected;
                    *current = items;
                    *selected = if keep == 0 {
                        current.iter().position(|i| i.is_current).unwrap_or(0)
                    } else {
                        keep.min(current.len().saturating_sub(1))
                    };
                }
            }
        }
        PickerLoad::StartupChrome {
            session_name,
            session_pinned_skills,
        } => {
            st.session_pinned_skills = session_pinned_skills;
            st.startup_session_name = Some(session_name);
        }
    }
}

pub async fn open_thinking_picker(_env: &Env<'_>, st: &mut TuiState) {
    open_thinking_picker_with_current(st, st.reasoning_effort);
}

pub fn open_thinking_picker_with_current(st: &mut TuiState, cur: Option<ReasoningEffort>) {
    let selected = match cur {
        None => 0,
        Some(ReasoningEffort::Minimal) => 1,
        Some(ReasoningEffort::Low) => 2,
        Some(ReasoningEffort::Medium) => 3,
        Some(ReasoningEffort::High) => 4,
        Some(ReasoningEffort::Xhigh) => 5,
        Some(ReasoningEffort::Max) => 6,
    };
    st.modal = ActiveModal::ThinkingPicker {
        current: cur,
        selected,
    };
}

pub async fn apply_model_selection(
    env: &mut Env<'_>,
    st: &mut TuiState,
    provider: &str,
    model: &str,
    persist: bool,
) -> Result<(), HarnessError> {
    if st.active_turn.is_some() {
        env.ui.set_transient_error(Some(
            "Wait for or interrupt the active turn in this session before changing models.".into(),
        ));
        return Ok(());
    }
    let client = Arc::new(
        GenericProviderClient::new(
            provider.to_string(),
            model.to_string(),
            env.cred_manager.clone(),
            env.discovery.clone(),
            env.config.providers.get(provider),
        )?
        .with_session_id(env.session_id.as_str()),
    );
    let ctx_max = context_window(env.config, env.discovery.as_ref(), provider, model);
    let Ok(mut ag) = env.agent.try_lock() else {
        env.ui.set_transient_error(Some(
            "Session agent is busy; wait for the turn to finish before changing models.".into(),
        ));
        return Ok(());
    };
    ag.set_provider(client.clone());
    ag.set_context_window(Some(ctx_max as usize));
    ag.set_orchestrator_prompt(None);
    // Clear orchestrator toolset: restore default tools.
    super::orchestrator::apply_orchestrator_tools(&ag.registry().clone(), false).await;
    // Compaction follows the pick only when nothing is configured for it and the pick is a
    // direct-API route: defaulting it onto an OpenCode pick handed summaries to OpenCode's
    // build agent, which ignores Luna's options and answers in agent prose (or not at all).
    if env.compact_model.is_none()
        && env.compact_provider.is_none()
        && !harness_providers::is_opencode_agent_route(provider)
    {
        if let Ok(comp_client) = GenericProviderClient::new(
            provider.to_string(),
            model.to_string(),
            env.cred_manager.clone(),
            env.discovery.clone(),
            env.config.providers.get(provider),
        ) {
            ag.set_compaction(Some(CompactionSetup {
                provider: Arc::new(comp_client.with_session_id(env.session_id.as_str())),
                model: model.to_string(),
            }));
        }
    }
    drop(ag);
    // Children spawned after the switch must run on the new model, not the startup one.
    env.delegate_tool.set_provider(client);
    env.delegate_tool.set_subagent_pool(Vec::new());
    st.active_orchestrator = None;
    st.phase = super::orchestrator::Phase::Planner;
    super::orchestrator::save_session_orchestrator(env.config, env.session_id, None);
    *env.current_provider = provider.to_string();
    *env.current_model = model.to_string();
    let used = env.ui.current_context_used();
    env.ui.set_status(model, used, ctx_max);

    let ui_tokens = env.ui.clone();
    let agent_tokens = env.agent.clone();
    tokio::spawn(async move {
        let est = agent_tokens
            .lock()
            .await
            .estimate_session_tokens()
            .await
            .unwrap_or(0);
        ui_tokens.update_status(est, ctx_max);
    });

    let ui_bg = env.ui.clone();
    let prov_bg = provider.to_string();
    let mod_bg = model.to_string();
    let cred_bg = env.cred_manager.clone();
    let sid_bg = env.session_id.clone();
    tokio::spawn(async move {
        refresh_antigravity_status_if_needed(&ui_bg, &prov_bg, &mod_bg, &cred_bg, Some(&sid_bg))
            .await;
    });

    if persist {
        let store = env.store.clone();
        let session_id = env.session_id.clone();
        let prov = provider.to_string();
        let mod_ = model.to_string();
        let bridge = env.web_bridge.clone();
        tokio::spawn(async move {
            let _ = store.set_model(&session_id, &prov, &mod_).await;
            if let Some(b) = bridge {
                let _ = b.set_session_model(&session_id, &prov, &mod_).await;
            }
        });
    }
    st.scroll_from_bottom = 0;
    Ok(())
}

/// Apply a provider → model choice to the slot the picker was opened for.
pub async fn apply_model_target(
    env: &mut Env<'_>,
    st: &mut TuiState,
    target: ModelTarget,
    provider: &str,
    model: &str,
) -> Result<(), HarnessError> {
    if st.is_turn_active() && !matches!(target, ModelTarget::Worker(_) | ModelTarget::Approval) {
        env.ui.set_transient_error(Some(
            "Wait for or interrupt the active turn in this session before changing models.".into(),
        ));
        return Ok(());
    }

    match target {
        ModelTarget::Session => apply_model_selection(env, st, provider, model, true).await,
        ModelTarget::Default { global } => match global {
            Some(is_global) => apply_default_target(env, st, provider, model, is_global).await,
            None => {
                open_model_scope(
                    env,
                    st,
                    ModelTarget::Default { global: None },
                    provider,
                    model,
                );
                Ok(())
            }
        },
        ModelTarget::BgModel { global } => match global {
            Some(is_global) => apply_bg_model_target(env, st, provider, model, is_global).await,
            None => {
                open_model_scope(
                    env,
                    st,
                    ModelTarget::BgModel { global: None },
                    provider,
                    model,
                );
                Ok(())
            }
        },
        ModelTarget::Approval => apply_approval_model_choice(
            env,
            st,
            provider,
            model,
            env.config.tools.approval_reasoning_effort,
        ),
        ModelTarget::ImageFallback => apply_image_fallback_choice(env, st, provider, model),
        ModelTarget::Worker(name) => apply_worker_target(env, st, &name, provider, model),
        ModelTarget::OrchestratorMain => {
            if let Some(ref mut draft) = st.orchestrator_draft {
                draft.config.orchestrator.provider = provider.to_string();
                draft.config.orchestrator.model = model.to_string();
                draft.selected = 0;
            }
            super::orchestrator::restore_orchestrator_editor_from_draft(st);
            Ok(())
        }
        ModelTarget::OrchestratorSubagent(slot_idx) => {
            if let Some(ref mut draft) = st.orchestrator_draft {
                match slot_idx {
                    Some(idx) if idx < draft.config.subagents.len() => {
                        draft.config.subagents[idx].provider = provider.to_string();
                        draft.config.subagents[idx].model = model.to_string();
                        draft.selected = idx + 1;
                    }
                    _ => {
                        draft
                            .config
                            .subagents
                            .push(harness_core::OrchestratorModelSpec {
                                provider: provider.to_string(),
                                model: model.to_string(),
                                thinking: None,
                            });
                        draft.selected = draft.config.subagents.len();
                    }
                }
            }
            super::orchestrator::restore_orchestrator_editor_from_draft(st);
            Ok(())
        }
        ModelTarget::SubagentSlot(slot_idx) => {
            // The keyboard path chains the thinking picker before reaching here; a direct
            // apply (mouse/custom-name paths) keeps the slot's prior override.
            let thinking =
                slot_idx.and_then(|index| env.config.subagents.get(index).and_then(|s| s.thinking));
            super::subagent_fallbacks::apply_subagent_slot_target(
                env, st, slot_idx, provider, model, thinking,
            )
        }
    }
    .map(|_| ())
}
