//! Orchestrator preset creation, editing, thinking-slider control, and runtime activation.

use std::sync::Arc;

use harness_core::config::{set_orchestrator_in_file, validate_orchestrator_name};
use harness_core::{
    tools::SubagentPoolEntry, DefaultToolRegistry, HarnessError, OrchestratorConfig,
    OrchestratorModelSpec, ReasoningEffort,
};
use harness_providers::GenericProviderClient;

use super::pickers::apply_model_selection;
use super::*;
use crate::commands::chat::tui::state::{
    InputAction, ModelRunCounts, OrchestratorDraftState, SelectAction,
};

/// Ordered thinking/effort stops shown on the horizontal slider inside the orchestrator editor.
pub const EFFORT_STOPS: [(Option<ReasoningEffort>, &str); 5] = [
    (None, "off"),
    (Some(ReasoningEffort::Low), "low"),
    (Some(ReasoningEffort::Medium), "medium"),
    (Some(ReasoningEffort::High), "high"),
    (Some(ReasoningEffort::Xhigh), "xhigh"),
];

pub fn effort_stop_index(effort: Option<ReasoningEffort>) -> usize {
    match effort {
        None | Some(ReasoningEffort::Minimal) => 0,
        Some(ReasoningEffort::Low) => 1,
        Some(ReasoningEffort::Medium) => 2,
        Some(ReasoningEffort::High) => 3,
        Some(ReasoningEffort::Xhigh | ReasoningEffort::Max) => 4,
    }
}

pub fn step_thinking_effort(
    current: Option<ReasoningEffort>,
    delta: i8,
) -> Option<ReasoningEffort> {
    let idx = effort_stop_index(current) as i8;
    let next = (idx + delta).clamp(0, (EFFORT_STOPS.len() - 1) as i8) as usize;
    EFFORT_STOPS[next].0
}

pub async fn open_orchestrator_create(env: &Env<'_>, st: &mut TuiState, name: Option<String>) {
    let Some(raw_name) = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        st.modal = ActiveModal::InputModal {
            title: "Create Orchestrator".to_string(),
            prompt: "Orchestrator name (lowercase letters, digits, '-' or '_'):".to_string(),
            value: String::new(),
            secret: false,
            action: InputAction::CreateOrchestrator,
        };
        return;
    };

    if let Err(e) = validate_orchestrator_name(&raw_name) {
        env.ui.set_transient_error(Some(e.to_string()));
        return;
    }

    let draft = env
        .config
        .orchestrators
        .get(&raw_name)
        .cloned()
        .unwrap_or_else(|| OrchestratorConfig {
            orchestrator: OrchestratorModelSpec {
                provider: env.current_provider.clone(),
                model: env.current_model.clone(),
                thinking: st.reasoning_effort,
            },
            subagents: Vec::new(),
        });
    // The picker return path (`restore_orchestrator_editor_from_draft`) reuses this snapshot, so
    // refreshing here and in the EditOrchestrator select arm covers every editor open.
    refresh_orchestrator_usage(env, st).await;
    open_orchestrator_editor(st, raw_name, draft, 0, false);
}

pub fn open_orchestrator_edit_list(env: &Env<'_>, st: &mut TuiState) {
    if env.config.orchestrators.is_empty() {
        env.ui.set_transient_error(Some(
            "No orchestrators configured yet. Use /orchestrator create <name>.".to_string(),
        ));
        return;
    }
    let names: Vec<String> = env.config.orchestrators.keys().cloned().collect();
    let items: Vec<String> = names
        .iter()
        .map(|name| {
            let orch = &env.config.orchestrators[name];
            let sub_count = orch.subagents.len();
            let sub_word = if sub_count == 1 {
                "subagent"
            } else {
                "subagents"
            };
            format!(
                "{}  ({}/{} · {} {})",
                name, orch.orchestrator.provider, orch.orchestrator.model, sub_count, sub_word
            )
        })
        .collect();
    st.modal = ActiveModal::SelectModal {
        title: "Edit Orchestrator".to_string(),
        items,
        selected: 0,
        action: SelectAction::EditOrchestrator { names },
    };
}

pub fn open_orchestrator_use_list(env: &Env<'_>, st: &mut TuiState) {
    if env.config.orchestrators.is_empty() {
        env.ui.set_transient_error(Some(
            "No orchestrators configured yet. Use /orchestrator create <name>.".to_string(),
        ));
        return;
    }
    let names: Vec<String> = env.config.orchestrators.keys().cloned().collect();
    let items: Vec<String> = names
        .iter()
        .map(|name| {
            let orch = &env.config.orchestrators[name];
            let marker = if st.active_orchestrator.as_deref() == Some(name.as_str()) {
                "● "
            } else {
                "  "
            };
            let sub_count = orch.subagents.len();
            let sub_word = if sub_count == 1 {
                "subagent"
            } else {
                "subagents"
            };
            format!(
                "{}{}  ({}/{} · {} {})",
                marker,
                name,
                orch.orchestrator.provider,
                orch.orchestrator.model,
                sub_count,
                sub_word
            )
        })
        .collect();
    st.modal = ActiveModal::SelectModal {
        title: "Select Orchestrator".to_string(),
        items,
        selected: names
            .iter()
            .position(|n| st.active_orchestrator.as_deref() == Some(n.as_str()))
            .unwrap_or(0),
        action: SelectAction::UseOrchestrator { names },
    };
}

/// How often each model has run, for the rows of the preset editor: the main model's own turns and
/// the pool's child runs are counted separately, because one `implement` call is one run.
pub(crate) async fn load_model_runs(usage_db: Option<&std::path::Path>) -> ModelRunCounts {
    let (_, chat) =
        super::pickers::load_usage_counts(usage_db, Some(harness_core::usage::SOURCE_CHAT)).await;
    let (_, delegate) =
        super::pickers::load_usage_counts(usage_db, Some(harness_core::usage::SOURCE_DELEGATE))
            .await;
    ModelRunCounts { chat, delegate }
}

/// Refill the editor's run counts from the ledger this session writes to.
pub async fn refresh_orchestrator_usage(env: &Env<'_>, st: &mut TuiState) {
    st.model_runs = load_model_runs(Some(env.config.paths.usage_db.as_path())).await;
}

pub fn open_orchestrator_editor(
    st: &mut TuiState,
    name: String,
    draft: OrchestratorConfig,
    selected: usize,
    return_to_list: bool,
) {
    st.orchestrator_draft = Some(OrchestratorDraftState {
        name: name.clone(),
        config: draft.clone(),
        selected,
        return_to_list,
    });
    st.modal = ActiveModal::OrchestratorEditor {
        name,
        draft,
        selected,
        return_to_list,
    };
}

pub fn restore_orchestrator_editor_from_draft(st: &mut TuiState) -> bool {
    if let Some(draft) = st.orchestrator_draft.clone() {
        st.modal = ActiveModal::OrchestratorEditor {
            name: draft.name,
            draft: draft.config,
            selected: draft.selected,
            return_to_list: draft.return_to_list,
        };
        true
    } else {
        false
    }
}

pub async fn save_orchestrator(
    env: &mut Env<'_>,
    st: &mut TuiState,
    name: &str,
    draft: OrchestratorConfig,
) -> Result<(), HarnessError> {
    validate_orchestrator_name(name)?;
    if draft.orchestrator.provider.trim().is_empty() || draft.orchestrator.model.trim().is_empty() {
        return Err(HarnessError::ConfigurationError(
            "Orchestrator model must be selected before saving.".to_string(),
        ));
    }
    let layers = harness_core::config::process_layers(crate::commands::config::catalog_defaults())?;
    set_orchestrator_in_file(&layers, name, &draft)?;
    env.config
        .orchestrators
        .insert(name.to_string(), draft.clone());
    st.orchestrator_draft = None;

    if st.active_orchestrator.as_deref() == Some(name) {
        apply_orchestrator(env, st, name).await?;
    } else {
        st.system_notices.push(SystemNotice::new(format!(
            "Saved orchestrator '{name}' ({}/{} · {} subagents)",
            draft.orchestrator.provider,
            draft.orchestrator.model,
            draft.subagents.len()
        )));
    }
    Ok(())
}

pub async fn apply_orchestrator(
    env: &mut Env<'_>,
    st: &mut TuiState,
    name: &str,
) -> Result<(), HarnessError> {
    let Some(orch) = env.config.orchestrators.get(name).cloned() else {
        return Err(HarnessError::ConfigurationError(format!(
            "Unknown orchestrator '{name}'"
        )));
    };
    if st.active_turn.is_some() {
        env.ui.set_transient_error(Some(
            "Wait for or interrupt the active turn before switching orchestrator.".into(),
        ));
        return Ok(());
    }

    apply_model_selection(
        env,
        st,
        &orch.orchestrator.provider,
        &orch.orchestrator.model,
        true,
    )
    .await?;
    apply_thinking_selection(env, st, orch.orchestrator.thinking).await;

    let mut pool: Vec<SubagentPoolEntry> = Vec::with_capacity(orch.subagents.len());
    for sub in &orch.subagents {
        let client = Arc::new(
            GenericProviderClient::new(
                sub.provider.clone(),
                sub.model.clone(),
                env.cred_manager.clone(),
                env.discovery.clone(),
                env.config.providers.get(&sub.provider),
            )?
            .with_session_id(env.session_id.as_str()),
        );
        pool.push(SubagentPoolEntry {
            client,
            effort: sub.thinking,
            provider_id: sub.provider.clone(),
            model: sub.model.clone(),
        });
    }
    env.delegate_tool.set_subagent_pool(pool);
    let prompt_block = build_orchestrator_prompt_block(name, &orch);
    {
        let mut ag = env.agent.lock().await;
        ag.set_orchestrator_prompt(Some(prompt_block));
    }
    // Switch the main model's toolset: hide write tools, show `implement`.
    {
        let registry = {
            let ag = env.agent.lock().await;
            ag.registry().clone()
        };
        apply_orchestrator_tools(&registry, true).await;
    }
    st.active_orchestrator = Some(name.to_string());
    save_session_orchestrator(env.session_id, Some(name));
    st.system_notices.push(SystemNotice::new(format!(
        "Active orchestrator: {name} ({}/{} · {} subagents)",
        orch.orchestrator.provider,
        orch.orchestrator.model,
        orch.subagents.len()
    )));
    Ok(())
}

/// Build the subagents details block substituted into `ORCHESTRATOR_PROMPT`.
pub fn build_orchestrator_prompt_block(name: &str, orch: &OrchestratorConfig) -> String {
    let mut block = format!(
        "- Active preset: '{name}'\n- Orchestrator primary model: {}/{}",
        orch.orchestrator.provider, orch.orchestrator.model
    );
    if orch.subagents.is_empty() {
        block.push_str(
            "\n- Configured subagent pool: none (the implementer falls back to your main model).",
        );
    } else {
        block.push_str(&format!(
            "\n- Configured subagent pool ({} subagent(s)):",
            orch.subagents.len()
        ));
        for (idx, sub) in orch.subagents.iter().enumerate() {
            let effort = sub.thinking.map(|e| e.as_str()).unwrap_or("off");
            let role = if idx == 0 { "implementer" } else { "spare" };
            block.push_str(&format!(
                "\n  {}. {}/{} (thinking: {}) - {}",
                idx + 1,
                sub.provider,
                sub.model,
                effort,
                role
            ));
        }
    }
    block
}

/// Load the active orchestrator name persisted for a session across restarts.
pub fn load_session_orchestrator(session_id: &str) -> Option<String> {
    let path = harness_core::config::home_dir()
        .join(".luna")
        .join("session_orchestrators.json");
    let content = std::fs::read_to_string(path).ok()?;
    let map: std::collections::HashMap<String, String> = serde_json::from_str(&content).ok()?;
    map.get(session_id).cloned()
}

/// Persist or clear the active orchestrator name for a session.
pub fn save_session_orchestrator(session_id: &str, orch: Option<&str>) {
    let path = harness_core::config::home_dir()
        .join(".luna")
        .join("session_orchestrators.json");
    let mut map: std::collections::HashMap<String, String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default();
    if let Some(name) = orch {
        map.insert(session_id.to_string(), name.to_string());
    } else {
        map.remove(session_id);
    }
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(path, json);
    }
}

/// Switch the main model's advertised toolset when an orchestrator preset is activated or
/// deactivated. When active, the main model becomes a planner/reader: `patch`, `write_file`,
/// and `delegate_task` are hidden and only `implement` is shown (the implementer subagent —
/// pool entry 0 — is the sole writer). When inactive, the original toolset is restored exactly.
/// This is symmetric: calling true then false must leave the advertised list unchanged.
pub async fn apply_orchestrator_tools(registry: &Arc<DefaultToolRegistry>, active: bool) {
    // The implementer (subagents[0]) is the only agent that writes files.
    // Main model plans/reads; it gets `implement` instead of write tools.
    if active {
        registry
            .set_tools_hidden(&["patch", "write_file", "delegate_task"], true)
            .await;
        registry.set_tools_hidden(&["implement"], false).await;
    } else {
        registry
            .set_tools_hidden(&["patch", "write_file", "delegate_task"], false)
            .await;
        registry.set_tools_hidden(&["implement"], true).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::traits::Tool;
    use harness_core::types::ToolResult;
    use harness_core::ToolRegistry;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    /// Minimal stub tool for testing tool visibility switching.
    struct StubTool(&'static str);

    #[async_trait::async_trait]
    impl Tool for StubTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "stub"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(
            &self,
            call_id: &str,
            _arguments: &serde_json::Value,
            _cancel_token: &CancellationToken,
        ) -> Result<ToolResult, harness_core::error::HarnessError> {
            Ok(ToolResult::success(call_id, "ok"))
        }
    }

    /// Verify that `apply_orchestrator_tools` toggles the advertised tool list symmetrically.
    /// When active: patch, write_file, delegate_task hidden; implement shown.
    /// When inactive: patch, write_file, delegate_task shown; implement hidden.
    #[tokio::test]
    async fn apply_orchestrator_tools_toggles_visibility() {
        let registry = Arc::new(DefaultToolRegistry::new());

        // Register the four tools the orchestrator flow cares about.
        registry
            .register(Arc::new(StubTool("patch")))
            .await
            .unwrap();
        registry
            .register(Arc::new(StubTool("write_file")))
            .await
            .unwrap();
        registry
            .register(Arc::new(StubTool("delegate_task")))
            .await
            .unwrap();
        registry
            .register(Arc::new(StubTool("implement")))
            .await
            .unwrap();

        // Baseline: all four are advertised (none hidden yet).
        let baseline: Vec<String> = registry
            .list_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(baseline.len(), 4);
        for name in ["patch", "write_file", "delegate_task", "implement"] {
            assert!(
                baseline.contains(&name.to_string()),
                "baseline missing {name}"
            );
        }

        // Activate orchestrator mode: three hidden, implement shown.
        apply_orchestrator_tools(&registry, true).await;
        let active: Vec<String> = registry
            .list_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0], "implement");

        // Deactivate: write tools shown again, implement hidden.
        apply_orchestrator_tools(&registry, false).await;
        let restored: Vec<String> = registry
            .list_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(restored.len(), 3);
        for name in ["patch", "write_file", "delegate_task"] {
            assert!(
                restored.contains(&name.to_string()),
                "restored missing {name}"
            );
        }
        assert!(
            !restored.contains(&"implement".to_string()),
            "implement should be hidden"
        );
    }

    /// The two numbers answer two different questions: turns the main model answered itself and
    /// child runs dispatched to a subagent. The provider is matched case-insensitively because the
    /// ledger stores whatever the provider reported.
    #[tokio::test]
    async fn model_runs_are_counted_per_source_and_case_insensitively() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("usage.db");
        let ledger = harness_core::UsageLedger::open(Some(path.clone())).unwrap();
        let prices = harness_core::PriceTable::default();

        let mut record = harness_core::UsageRecord::for_turn(
            "nvidia",
            "nemotron-x",
            &harness_core::TokenUsage::estimated(10, 5),
            5,
            &prices,
        );
        record.session_id = Some("s1".into());
        for _ in 0..2 {
            ledger.record(&record).await.unwrap();
        }
        record.source = harness_core::usage::SOURCE_DELEGATE.to_string();
        for _ in 0..3 {
            ledger.record(&record).await.unwrap();
        }

        let mut delegate = harness_core::UsageRecord::for_turn(
            "opencode",
            "deepseek",
            &harness_core::TokenUsage::estimated(10, 5),
            5,
            &prices,
        );
        delegate.source = harness_core::usage::SOURCE_DELEGATE.to_string();
        delegate.session_id = Some("s1".into());
        ledger.record(&delegate).await.unwrap();

        let counts = load_model_runs(Some(&path)).await;
        assert_eq!(counts.chat_turns("NVIDIA", "nemotron-x"), 2);
        assert_eq!(counts.delegate_runs("nvidia", "nemotron-x"), 3);
        assert_eq!(counts.delegate_runs("opencode", "deepseek"), 1);
        assert_eq!(counts.chat_turns("opencode", "deepseek"), 0);
        assert_eq!(counts.chat_turns("nvidia", "never-used"), 0);
    }
}
