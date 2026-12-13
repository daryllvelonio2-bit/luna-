use super::*;

fn tool_call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: format!("call_{name}"),
        name: name.to_string(),
        arguments,
        signature: None,
    }
}

/// The planner's hand-off carries the plan; a blank one is refused by the tool, so it must not
/// move control either.
#[test]
fn implement_hands_over_a_plan_and_ignores_a_blank_one() {
    assert_eq!(
        handoff_from_tool_calls(&[tool_call("implement", json!({ "plan": "  Fix x  " }))]),
        Some(TurnHandoff::Executor {
            plan: "Fix x".to_string()
        })
    );
    assert_eq!(
        handoff_from_tool_calls(&[tool_call("implement", json!({ "plan": "   \n\t" }))]),
        None
    );
    assert_eq!(
        handoff_from_tool_calls(&[tool_call("implement", json!({}))]),
        None
    );
}

/// `done` decides whether the planner wraps up or repairs the plan, and a missing flag is
/// friction by default: writing a plan is the safer reading of an ambiguous report.
#[test]
fn hand_back_reports_done_and_defaults_to_friction() {
    assert_eq!(
        handoff_from_tool_calls(&[tool_call(
            "hand_back",
            json!({ "report": "check.sh green", "done": true })
        )]),
        Some(TurnHandoff::Planner {
            report: "check.sh green".to_string(),
            done: true
        })
    );
    assert_eq!(
        handoff_from_tool_calls(&[tool_call("hand_back", json!({ "report": "stuck" }))]),
        Some(TurnHandoff::Planner {
            report: "stuck".to_string(),
            done: false
        })
    );
}

fn executed(
    name: &str,
    arguments: serde_json::Value,
    is_error: bool,
    denied: bool,
) -> TurnToolCall {
    TurnToolCall {
        name: name.to_string(),
        arguments,
        output: String::new(),
        is_error,
        denied,
    }
}

/// A hand-off only counts when its call actually ran: a banned `implement` in the executor
/// phase (error result) and a denied `hand_back` (gate refusal) must not move control.
#[test]
fn only_a_successfully_executed_call_hands_over() {
    let plan = json!({ "plan": "Fix x" });
    let calls = [tool_call("implement", plan.clone())];
    assert_eq!(
        successful_handoff(&calls, &[executed("implement", plan.clone(), false, false)]),
        Some(TurnHandoff::Executor {
            plan: "Fix x".to_string()
        })
    );
    assert_eq!(
        successful_handoff(&calls, &[executed("implement", plan.clone(), true, false)]),
        None
    );
    assert_eq!(
        successful_handoff(&calls, &[executed("implement", plan.clone(), false, true)]),
        None
    );
    assert_eq!(successful_handoff(&calls, &[]), None);

    let report = json!({ "report": "green", "done": true });
    let calls = [tool_call("hand_back", report.clone())];
    assert_eq!(
        successful_handoff(&calls, &[executed("hand_back", report, true, false)]),
        None
    );
}

/// An ordinary round is not a hand-off, and neither is a read call that happens to be named
/// like one of the two.
#[test]
fn ordinary_calls_do_not_move_control() {
    assert_eq!(handoff_from_tool_calls(&[]), None);
    assert_eq!(
        handoff_from_tool_calls(&[
            tool_call("read_file", json!({ "path": "src/main.rs" })),
            tool_call("terminal", json!({ "command": "sh check.sh" })),
        ]),
        None
    );
}

/// A provider that runs tools inside its own loop (OpenCode) streams a narration segment,
/// executes a tool, then streams the answer. The narration is process text the observer
/// already took at the tool boundary; the assembled message must carry only the segment
/// after the last tool, not the narration glued onto the front of the final answer.
#[test]
fn stream_accumulator_keeps_only_the_segment_after_the_last_provider_tool() {
    let mut acc = StreamAccumulator::default();
    let mut executed: Vec<TurnToolCall> = Vec::new();
    acc.apply(
        None,
        StreamEvent::ReasoningDelta("thinking first".to_string()),
        &mut executed,
    );
    acc.apply(
        None,
        StreamEvent::ContentDelta("Reading your project.".to_string()),
        &mut executed,
    );
    acc.apply(
        None,
        StreamEvent::ToolExecuting {
            name: "read_file".to_string(),
            arguments: json!({ "path": "Cargo.toml" }),
        },
        &mut executed,
    );
    acc.apply(
        None,
        StreamEvent::ToolExecuted {
            name: "read_file".to_string(),
            output: "[workspace]".to_string(),
            is_error: false,
        },
        &mut executed,
    );
    acc.apply(
        None,
        StreamEvent::ReasoningDelta("thinking last".to_string()),
        &mut executed,
    );
    acc.apply(
        None,
        StreamEvent::ContentDelta("Read: the workspace.".to_string()),
        &mut executed,
    );

    let streamed = acc.into_streamed(Vec::new());
    assert_eq!(
        streamed.message.content.as_deref(),
        Some("Read: the workspace."),
        "the pre-tool narration must not prefix the final reply"
    );
    assert_eq!(
        streamed.message.reasoning.as_deref(),
        Some("thinking last"),
        "only the final segment's reasoning belongs to the assembled message"
    );
    assert_eq!(
        executed.len(),
        1,
        "the provider-executed call is still reported"
    );
}

/// A provider-executed turn that ends right after a tool has no segment after it: the reply
/// is the last narration segment, not an empty message.
#[test]
fn stream_accumulator_falls_back_to_the_last_narration_when_no_final_segment() {
    let mut acc = StreamAccumulator::default();
    let mut executed: Vec<TurnToolCall> = Vec::new();
    acc.apply(
        None,
        StreamEvent::ContentDelta("Reading your project.".to_string()),
        &mut executed,
    );
    acc.apply(
        None,
        StreamEvent::ToolExecuting {
            name: "read_file".to_string(),
            arguments: json!({ "path": "Cargo.toml" }),
        },
        &mut executed,
    );
    acc.apply(
        None,
        StreamEvent::ToolExecuted {
            name: "read_file".to_string(),
            output: "[workspace]".to_string(),
            is_error: false,
        },
        &mut executed,
    );

    let streamed = acc.into_streamed(Vec::new());
    assert_eq!(
        streamed.message.content.as_deref(),
        Some("Reading your project.")
    );
}

#[test]
fn stream_accumulator_merges_fragments_and_separates_colliding_calls() {
    let mut acc = StreamAccumulator::default();
    // Normal OpenAI-style streamed call at index 0.
    acc.merge_call_delta(
        0,
        Some("call_1".to_string()),
        Some("skill_view".to_string()),
        Some("{\"name\":".to_string()),
        None,
    );
    acc.merge_call_delta(0, None, None, Some("\"brainstorming\"}".to_string()), None);
    // Second call emitted at index 0 by a provider that omits per-call indices.
    acc.merge_call_delta(
        0,
        Some("call_2".to_string()),
        Some("read_file".to_string()),
        Some("{\"path\":\"Cargo.toml\"}".to_string()),
        None,
    );

    let calls = acc
        .assemble_tool_calls("test")
        .expect("both calls should parse cleanly");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].id, "call_1");
    assert_eq!(calls[0].name, "skill_view");
    assert_eq!(calls[0].arguments, json!({ "name": "brainstorming" }));
    assert_eq!(calls[1].id, "call_2");
    assert_eq!(calls[1].name, "read_file");
    assert_eq!(calls[1].arguments, json!({ "path": "Cargo.toml" }));
}

#[test]
fn skill_activation_unlocks_desktop_and_profile_tools_only_when_loaded_pinned_or_invoked() {
    use crate::agent::AgentConfig;
    use crate::types::ToolCall;

    let config = AgentConfig::default();
    let plain_msgs = vec![Message {
        role: Role::User,
        content: Some("hi".to_string()),
        reasoning: None,
        tool_calls: Vec::new(),
        tool_result: None,
        usage: None,
    }];
    assert!(!is_skill_activated_for(
        &config,
        "agent-desktop",
        &plain_msgs
    ));
    assert!(!is_skill_activated_for(&config, "profile", &plain_msgs));

    // 1. Loaded via `skill_view("agent_desktop")` (underscore variant matches `agent-desktop`).
    let loaded_desktop = vec![Message {
        role: Role::Assistant,
        content: None,
        reasoning: None,
        tool_calls: vec![ToolCall {
            id: "c1".to_string(),
            name: "skill_view".to_string(),
            arguments: json!({ "name": "agent_desktop" }),
            signature: None,
        }],
        tool_result: None,
        usage: None,
    }];
    assert!(is_skill_activated_for(
        &config,
        "agent-desktop",
        &loaded_desktop
    ));
    assert!(!is_skill_activated_for(&config, "profile", &loaded_desktop));

    // 2. Invoked via `/profile` slash command (`SKILL: profile`).
    let slash_profile = vec![Message {
        role: Role::User,
        content: Some("SKILL: profile\nINSTRUCTIONS:\n...".to_string()),
        reasoning: None,
        tool_calls: Vec::new(),
        tool_result: None,
        usage: None,
    }];
    assert!(is_skill_activated_for(&config, "profile", &slash_profile));
    assert!(!is_skill_activated_for(
        &config,
        "agent-desktop",
        &slash_profile
    ));

    // 3. Pinned globally.
    let mut pinned_cfg = AgentConfig::default();
    pinned_cfg.pinned_skills.push("automation".to_string());
    assert!(is_skill_activated_for(
        &pinned_cfg,
        "automation",
        &plain_msgs
    ));
}
