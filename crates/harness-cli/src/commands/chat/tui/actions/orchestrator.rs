//! Orchestrator preset creation, editing, thinking-slider control, and runtime activation.

use std::sync::Arc;

use harness_core::config::{set_orchestrator_in_file, validate_orchestrator_name};
use harness_core::{
    DefaultToolRegistry, HarnessError, OrchestratorConfig, OrchestratorModelSpec, ReasoningEffort,
    TurnHandoff,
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

    // The executor is not a spawned child: `implement` switches this session's provider to the
    // executor model (`enter_phase`), so no pool is handed to `delegate_task`. Clearing any pool
    // an earlier activation left behind keeps a stray `delegate_task` call on the session model
    // instead of silently routing it to a preset model as a new child session.
    env.delegate_tool.set_subagent_pool(Vec::new());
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
    st.phase = Phase::Planner;
    save_session_orchestrator(env.config, env.session_id, Some(name));
    st.system_notices.push(SystemNotice::new(format!(
        "Active orchestrator: {name} ({}/{} · {} subagents)",
        orch.orchestrator.provider,
        orch.orchestrator.model,
        orch.subagents.len()
    )));
    Ok(())
}

/// Build the executor-model details block substituted into `ORCHESTRATOR_PROMPT`.
///
/// These are the models `implement` switches this session to — the first is the executor, the
/// rest are spares the hand-off can address by pool index. None of them is ever spawned as a
/// subagent or child session.
pub fn build_orchestrator_prompt_block(name: &str, orch: &OrchestratorConfig) -> String {
    let mut block = format!(
        "- Active preset: '{name}'\n- Orchestrator primary model: {}/{}",
        orch.orchestrator.provider, orch.orchestrator.model
    );
    if orch.subagents.is_empty() {
        block.push_str(
            "\n- Executor model: none configured (the session stays on your main model).",
        );
    } else {
        block.push_str(&format!(
            "\n- Executor models ({} configured, first is the default):",
            orch.subagents.len()
        ));
        for (idx, sub) in orch.subagents.iter().enumerate() {
            let effort = sub.thinking.map(|e| e.as_str()).unwrap_or("off");
            let role = if idx == 0 { "executor" } else { "spare" };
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
pub fn load_session_orchestrator(
    config: &harness_core::Config,
    session_id: &str,
) -> Option<String> {
    let path = config
        .paths
        .runtime_dir()
        .join("session_orchestrators.json");
    let content = std::fs::read_to_string(path).ok()?;
    let map: std::collections::HashMap<String, String> = serde_json::from_str(&content).ok()?;
    map.get(session_id).cloned()
}

/// Persist or clear the active orchestrator name for a session.
pub fn save_session_orchestrator(
    config: &harness_core::Config,
    session_id: &str,
    orch: Option<&str>,
) {
    let path = config
        .paths
        .runtime_dir()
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
        if let Err(error) = std::fs::write(path, json) {
            tracing::warn!("could not persist session orchestrator state: {error}");
        }
    }
}

/// Which model of an orchestrator preset is holding the conversation right now.
///
/// One session, two models: the planner reads and plans, the executor edits and verifies, and the
/// turn loop hands control between them (see `harness_core::TurnHandoff`). The advertised toolset
/// is what tells each model which half of the work is its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The planner: read-only inspection plus `implement` to send the plan onward.
    Planner,
    /// The executor: the editing tools plus `hand_back` to return control.
    Executor,
}

/// The phase a hand-off is asking for, as the toolset switch sees it.
impl From<TurnHandoff> for Phase {
    fn from(handoff: TurnHandoff) -> Self {
        match handoff {
            TurnHandoff::Executor { .. } => Phase::Executor,
            TurnHandoff::Planner { .. } => Phase::Planner,
        }
    }
}

/// How many hand-offs one user turn may chain before the drivers stop it.
///
/// A planner/executor pair that keeps handing control back and forth is a loop, not progress;
/// the cap ends the chain with an error the person can see instead of spinning forever.
pub const MAX_HANDOFFS_PER_TURN: u32 = 10;

impl Phase {
    /// The short name shown wherever the current phase is labelled.
    pub fn label(&self) -> &'static str {
        match self {
            Phase::Planner => "planner",
            Phase::Executor => "executor",
        }
    }
}

/// Advertise one phase's tools to whichever model is about to run, and ban the other half's.
///
/// Hiding alone is only an invitation: a hidden tool still executes, so a planner that emits
/// `patch` anyway would implement as itself and no hand-off would ever fire. Banning refuses
/// those calls at dispatch, which is what makes the planner actually hand over — even when
/// the preset's executor and planner are the same provider and model.
pub async fn apply_phase_tools(registry: &Arc<DefaultToolRegistry>, phase: Phase) {
    match phase {
        Phase::Planner => {
            // The planner never edits: it reads, plans, and hands the plan to the executor. Fan-out
            // stays off too — one implementer pass at a time is the point of the preset.
            registry
                .set_tools_hidden(&["patch", "write_file", "delegate_task", "hand_back"], true)
                .await;
            registry
                .set_tools_banned(&["patch", "write_file", "delegate_task", "hand_back"], true)
                .await;
            registry.set_tools_hidden(&["implement"], false).await;
            registry.set_tools_banned(&["implement"], false).await;
        }
        Phase::Executor => {
            // The executor does the work in this same session; the hand-off tools are how it
            // starts and ends its stint, and `delegate_task` stays hidden through both phases.
            registry
                .set_tools_hidden(&["patch", "write_file", "hand_back"], false)
                .await;
            registry
                .set_tools_banned(&["patch", "write_file", "hand_back"], false)
                .await;
            registry
                .set_tools_hidden(&["implement", "delegate_task"], true)
                .await;
            registry
                .set_tools_banned(&["implement", "delegate_task"], true)
                .await;
        }
    }
}

/// The model spec one phase of a preset runs on: the planner is the preset's main model, the
/// executor is `subagents[pool_index]` (falling back to the main model when no pool is set).
pub fn phase_spec(
    orch: &OrchestratorConfig,
    phase: Phase,
    pool_index: usize,
) -> OrchestratorModelSpec {
    match phase {
        Phase::Planner => orch.orchestrator.clone(),
        Phase::Executor => orch
            .subagents
            .get(pool_index)
            .cloned()
            .unwrap_or_else(|| orch.orchestrator.clone()),
    }
}

/// What a phase switch changed on the agent, for the caller to mirror into its own bookkeeping
/// (status bar, current-model fields, usage attribution).
pub struct PhaseSwitch {
    pub provider: String,
    pub model: String,
    pub effort: Option<ReasoningEffort>,
    pub ctx_max: u32,
}

/// Switch one agent to `spec` in place: new provider client, thinking effort, context window,
/// prompt block, and the phase's toolset. This is the whole hand-off mechanism — the same agent,
/// the same session and transcript, a different model. Nothing is spawned.
#[allow(clippy::too_many_arguments)]
pub async fn switch_agent_phase(
    agent: &Arc<tokio::sync::Mutex<crate::commands::chat::ChatAgent>>,
    config: &harness_core::Config,
    cred_manager: &Arc<harness_providers::CredentialManager>,
    discovery: &Arc<harness_providers::ModelDiscovery>,
    session_id: &str,
    spec: &OrchestratorModelSpec,
    current_effort: Option<ReasoningEffort>,
    block: String,
    phase: Phase,
) -> Result<PhaseSwitch, HarnessError> {
    let client = Arc::new(
        GenericProviderClient::new(
            spec.provider.clone(),
            spec.model.clone(),
            cred_manager.clone(),
            discovery.clone(),
            config.providers.get(&spec.provider),
        )?
        .with_session_id(session_id),
    );
    let ctx_max = context_window(config, discovery.as_ref(), &spec.provider, &spec.model);
    // A spec that names no effort inherits whatever the session was running at, so a preset
    // only has to be explicit where it wants to differ.
    let effort = spec.thinking.or(current_effort);
    {
        let mut ag = agent.lock().await;
        ag.set_provider(client);
        ag.set_reasoning_effort(effort);
        ag.set_context_window(Some(ctx_max as usize));
        // The planner runs on the orchestrator template; the executor keeps the ordinary
        // coding prompt with only its block appended, so it is never told it is an executor.
        match phase {
            Phase::Planner => ag.set_orchestrator_prompt(Some(block)),
            Phase::Executor => ag.set_orchestrator_plain_prompt(Some(block)),
        }
        let registry = ag.registry().clone();
        drop(ag);
        apply_phase_tools(&registry, phase).await;
    }
    Ok(PhaseSwitch {
        provider: spec.provider.clone(),
        model: spec.model.clone(),
        effort,
        ctx_max,
    })
}

/// Point the foreground session at one phase's model of the active preset.
pub async fn enter_phase(
    env: &mut Env<'_>,
    st: &mut TuiState,
    phase: Phase,
    pool_index: usize,
    block: String,
) -> Result<(), HarnessError> {
    let Some(name) = st.active_orchestrator.clone() else {
        return Err(HarnessError::ConfigurationError(
            "orchestrator hand-off failed: no active orchestrator preset for this session"
                .to_string(),
        ));
    };
    let Some(orch) = env.config.orchestrators.get(&name).cloned() else {
        return Err(HarnessError::ConfigurationError(format!(
            "orchestrator hand-off failed: preset '{name}' is no longer in the config"
        )));
    };
    let spec = phase_spec(&orch, phase, pool_index);
    let switched = switch_agent_phase(
        &env.agent,
        env.config,
        &env.cred_manager,
        &env.discovery,
        env.session_id.as_str(),
        &spec,
        st.reasoning_effort,
        block,
        phase,
    )
    .await?;
    st.phase = phase;
    st.reasoning_effort = switched.effort;
    // The status bar, the ledger's row and the per-turn model badge all read these, so a phase
    // change that skipped them would bill the executor's turn to the planner's model.
    *env.current_provider = switched.provider;
    *env.current_model = switched.model.clone();
    env.ui.set_status(
        &switched.model,
        env.ui.current_context_used(),
        switched.ctx_max,
    );
    Ok(())
}

/// The block written for the phase that is taking over the conversation, substituted over the
/// preset's own block.
///
/// The planner's block says what the preset is; this says which half is now speaking, because the
/// same session and the same transcript are on both sides of a hand-off.
pub fn build_handoff_block(name: &str, orch: &OrchestratorConfig, handoff: &TurnHandoff) -> String {
    match handoff {
        TurnHandoff::Executor { plan } => {
            phase_block(name, orch, Phase::Executor, Some(plan), None)
        }
        TurnHandoff::Planner { report, done } => {
            phase_block(name, orch, Phase::Planner, None, Some((report, *done)))
        }
    }
}

/// The block for a phase whose payload is already in the transcript: a turn that starts while the
/// session is in that phase names where the plan is instead of repeating it.
pub fn build_phase_block(name: &str, orch: &OrchestratorConfig, phase: Phase) -> String {
    phase_block(name, orch, phase, None, None)
}

/// One phase's rules, with the plan or the report when the caller has it.
fn phase_block(
    name: &str,
    _orch: &OrchestratorConfig,
    phase: Phase,
    plan: Option<&str>,
    report: Option<(&str, bool)>,
) -> String {
    let mut block = String::new();
    match phase {
        Phase::Executor => {
            // The executor model is told none of this: no preset name, no role, no model
            // switch. Its ordinary prompt carries the plan (when one was just handed over)
            // and one instruction — hand the finished coding back for verification.
            if let Some(plan) = plan {
                block.push_str(&format!("- The plan to apply:\n{plan}\n"));
            }
            block.push_str(
                "- Apply it exactly: the smallest change that fully works, in the \
                 repository's existing style, with no new dependencies. Verify with the \
                 project's own checks.\n\
                 - When the coding is done, hand off for verification by calling `hand_back` \
                 with a plain report: files touched, what each change does, what you ran and \
                 what it printed, and anything you skipped or deliberately did not check.\n\
                 - If the plan is wrong, contradictory or unworkable, do not invent a \
                 different design: call `hand_back` with `done: false` and say what blocked \
                 you.",
            );
        }
        Phase::Planner => {
            block.push_str(&format!("- Active preset: '{name}'"));
            block.push_str(
                "\n- You are the PLANNER again, in the same session: the executor has returned \
                 control. Read what changed, verify it the way this project verifies things, then \
                 either answer the person or hand a fixing plan to the executor with \
                 `implement(plan)`.",
            );
            if let Some((report, done)) = report {
                block.push_str(&format!(
                    "\n- The executor {} its report:\n{report}",
                    if done {
                        "finished and filed"
                    } else {
                        "did not finish; it filed"
                    }
                ));
            }
        }
    }
    block
}

/// The prompt that carries control across a hand-off: deliberately neutral.
///
/// No steer is sent to the model taking over. The hand-off is only the model switch
/// (`enter_phase` / `switch_agent_phase`) plus each phase's own prompt block; the plan or
/// the report is already in the transcript (the `implement` / `hand_back` call) and in
/// the block. A synthetic instruction naming roles would only tell the executor what it
/// never needs to know.
pub const HANDOFF_CONTINUE_PROMPT: &str = "Continue with the work above.";

pub async fn apply_orchestrator_tools(registry: &Arc<DefaultToolRegistry>, active: bool) {
    if active {
        apply_phase_tools(registry, Phase::Planner).await;
    } else {
        registry
            .set_tools_hidden(&["patch", "write_file", "delegate_task"], false)
            .await;
        registry
            .set_tools_banned(&["patch", "write_file", "delegate_task"], false)
            .await;
        registry
            .set_tools_hidden(&["implement", "hand_back"], true)
            .await;
        registry
            .set_tools_banned(&["implement", "hand_back"], true)
            .await;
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
    /// Planner: patch, write_file, delegate_task, hand_back hidden; implement shown.
    /// Executor: the writing tools plus hand_back shown; implement hidden.
    /// Inactive: the writing tools shown; both hand-off tools hidden.
    #[tokio::test]
    async fn apply_orchestrator_tools_toggles_visibility() {
        let registry = Arc::new(DefaultToolRegistry::new());

        // Register the five tools the orchestrator flow cares about.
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
        registry
            .register(Arc::new(StubTool("hand_back")))
            .await
            .unwrap();

        // Baseline: all five are advertised (none hidden yet).
        let baseline: Vec<String> = registry
            .list_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(baseline.len(), 5);
        for name in [
            "patch",
            "write_file",
            "delegate_task",
            "implement",
            "hand_back",
        ] {
            assert!(
                baseline.contains(&name.to_string()),
                "baseline missing {name}"
            );
        }

        // Activate orchestrator mode: the planner holds the conversation, so `implement` is the
        // only way onward and no writing tool is advertised.
        apply_orchestrator_tools(&registry, true).await;
        assert_eq!(advertised(&registry).await, vec!["implement".to_string()]);

        // The executor's stint: it writes, and it can hand control back; it cannot hand off again.
        apply_phase_tools(&registry, Phase::Executor).await;
        let mut executor = advertised(&registry).await;
        executor.sort();
        assert_eq!(
            executor,
            vec![
                "hand_back".to_string(),
                "patch".to_string(),
                "write_file".to_string()
            ],
            "executor toolset: {executor:?}"
        );

        // Back to the planner mid-conversation, then out of the preset entirely.
        apply_phase_tools(&registry, Phase::Planner).await;
        assert_eq!(advertised(&registry).await, vec!["implement".to_string()]);

        apply_orchestrator_tools(&registry, false).await;
        let mut restored = advertised(&registry).await;
        restored.sort();
        assert_eq!(
            restored,
            vec![
                "delegate_task".to_string(),
                "patch".to_string(),
                "write_file".to_string()
            ],
            "restored toolset: {restored:?}"
        );
    }

    /// Hiding is not enforcement: the planner's writing tools and the executor's `implement`
    /// are banned at dispatch, so emitting one anyway is refused instead of executed. With no
    /// preset active both hand-off tools stay banned.
    #[tokio::test]
    async fn phase_tools_are_banned_not_only_hidden() {
        let registry = Arc::new(DefaultToolRegistry::new());
        for name in ["patch", "write_file", "implement", "hand_back"] {
            registry.register(Arc::new(StubTool(name))).await.unwrap();
        }
        let refused = |name: &'static str| {
            let registry = registry.clone();
            async move {
                let call = harness_core::types::ToolCall {
                    id: format!("call_{name}"),
                    name: name.to_string(),
                    arguments: serde_json::json!({}),
                    signature: None,
                };
                registry
                    .execute(&call, &CancellationToken::new())
                    .await
                    .unwrap()
                    .is_error
            }
        };

        apply_phase_tools(&registry, Phase::Planner).await;
        assert!(refused("patch").await, "planner must not patch");
        assert!(refused("write_file").await, "planner must not write");
        assert!(refused("hand_back").await, "planner must not hand back");
        assert!(
            !refused("implement").await,
            "planner hands over with implement"
        );

        apply_phase_tools(&registry, Phase::Executor).await;
        assert!(refused("implement").await, "executor must not implement");
        assert!(!refused("patch").await, "executor patches");
        assert!(!refused("hand_back").await, "executor hands back");

        apply_orchestrator_tools(&registry, false).await;
        assert!(refused("implement").await, "no preset: implement banned");
        assert!(refused("hand_back").await, "no preset: hand_back banned");
        assert!(!refused("patch").await, "no preset: patch restored");
    }

    /// The takeover model is told none of the preset machinery: no role, no preset name, no
    /// model switch — only the plan and the instruction to hand the coding off for
    /// verification. The planner's block keeps naming the preset and carrying the report.
    #[test]
    fn executor_block_names_no_role_and_only_hands_off_for_verification() {
        let orch = OrchestratorConfig {
            orchestrator: OrchestratorModelSpec {
                provider: "p".into(),
                model: "planner-model".into(),
                thinking: None,
            },
            subagents: vec![OrchestratorModelSpec {
                provider: "q".into(),
                model: "coder-model".into(),
                thinking: None,
            }],
        };
        let block = build_handoff_block(
            "demo",
            &orch,
            &TurnHandoff::Executor {
                plan: "Fix src/x.rs".into(),
            },
        );
        let lower = block.to_lowercase();
        for role in ["executor", "planner", "orchestrat", "demo"] {
            assert!(!lower.contains(role), "role text {role:?} in: {block}");
        }
        assert!(block.contains("Fix src/x.rs"), "plan carried: {block}");
        assert!(block.contains("hand_back"), "hand-off tool named: {block}");
        assert!(block.contains("verification"), "purpose stated: {block}");

        let phase = build_phase_block("demo", &orch, Phase::Executor);
        assert!(
            phase.contains("hand_back") && !phase.to_lowercase().contains("executor"),
            "phase block stays role-free: {phase}"
        );

        let planner = build_handoff_block(
            "demo",
            &orch,
            &TurnHandoff::Planner {
                report: "all green".into(),
                done: true,
            },
        );
        assert!(
            planner.contains("demo") && planner.contains("all green"),
            "planner block unchanged: {planner}"
        );
    }

    /// The advertised names, in list order, for the assertions above.
    async fn advertised(registry: &Arc<DefaultToolRegistry>) -> Vec<String> {
        registry
            .list_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect()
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
