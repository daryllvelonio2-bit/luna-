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

/// APmix (Hy4.1 Flash Free) streams the header chunk with the real name, then
/// repeats `name:""` on every argument fragment (probed live 2026-12-30). The
/// empty fragments must leave the assembled name intact — overwriting it is
/// what surfaced downstream as `Tool '' not found in registry`.
#[test]
fn stream_accumulator_ignores_empty_name_and_id_fragments() {
    let mut acc = StreamAccumulator::default();
    acc.merge_call_delta(
        0,
        Some("chatcmpl-tool-1".to_string()),
        Some("read_file".to_string()),
        Some("".to_string()),
        None,
    );
    acc.merge_call_delta(
        0,
        None,
        Some(String::new()),
        Some("{\"id\": \"rust-agent-harness\"}".to_string()),
        None,
    );
    acc.merge_call_delta(
        0,
        Some(String::new()),
        Some(String::new()),
        Some("}".to_string()),
        None,
    );
    // Second call at index 1, same empty-name fragment shape.
    acc.merge_call_delta(
        1,
        Some("chatcmpl-tool-2".to_string()),
        Some("list_files".to_string()),
        Some("".to_string()),
        None,
    );
    acc.merge_call_delta(
        1,
        None,
        Some(String::new()),
        Some("{\"depth\": 2}".to_string()),
        None,
    );

    let calls = acc
        .assemble_tool_calls("test")
        .expect("empty fragments must not erase the call names");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].id, "chatcmpl-tool-1");
    assert_eq!(calls[0].name, "read_file");
    assert_eq!(calls[0].arguments, json!({ "id": "rust-agent-harness" }));
    assert_eq!(calls[1].id, "chatcmpl-tool-2");
    assert_eq!(calls[1].name, "list_files");
    assert_eq!(calls[1].arguments, json!({ "depth": 2 }));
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

// ---- `model_calls` counting ---------------------------------------------------
//
// `model_calls` is incremented exactly once per completed response, in
// `settle_model_call` — the first thing it does, before any fold rebind or usage
// folding. `complete_with_retry` returns at most one `ModelCall` per round, so
// retries of one call count once and only rounds that produced a response count
// at all. The three `TurnOutcome` construction sites (`conclude_turn`'s normal
// and persistent-yield returns, and `handoff_outcome`) all copy
// `state.model_calls`, so every normally-ending turn reports the same tally.

use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::agent::AgentConfig;
use crate::error::HarnessError;
use crate::registry::DefaultToolRegistry;
use crate::traits::{MemoryEngine, ModelProvider, NotesEngine, Tool};
use crate::types::{
    CompletionOptions, MemoryRecord, Message, Note, Role, StreamEvent, ToolCall, ToolDefinition,
    ToolResult,
};

/// One scripted reply from the fake provider: a plain answer, a tool call, or a
/// failure. Errors are produced by `complete` only — `stream` is left at the
/// trait default (unsupported), so every call takes the buffered path and an
/// error surfaces from exactly that path, with no stream-then-buffered double
/// counting to reason about.
enum ScriptedReply {
    Answer(&'static str),
    ToolCall(&'static str),
    /// A tool call carrying arguments, for the hand-off case where the loop
    /// reads its routing from them.
    ToolCallArgs(&'static str, serde_json::Value),
    Fail(String),
}

/// A provider that answers from a fixed script and counts every buffered call,
/// so a test can tell attempts (retries included) apart from completed calls.
struct ScriptedProvider {
    replies: Vec<ScriptedReply>,
    attempts: AtomicUsize,
}

#[async_trait]
impl ModelProvider for ScriptedProvider {
    fn provider_id(&self) -> &str {
        "scripted"
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        Ok(vec!["scripted-model".to_string()])
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        let call = self.attempts.fetch_add(1, AtomicOrdering::SeqCst);
        match self.replies.get(call) {
            Some(ScriptedReply::Answer(text)) => Ok(Message::assistant(*text)),
            Some(ScriptedReply::ToolCall(name)) => {
                Ok(Message::assistant_with_tools(vec![ToolCall {
                    id: format!("call_{call}"),
                    name: (*name).to_string(),
                    arguments: json!({}),
                    signature: None,
                }]))
            }
            Some(ScriptedReply::ToolCallArgs(name, arguments)) => {
                Ok(Message::assistant_with_tools(vec![ToolCall {
                    id: format!("call_{call}"),
                    name: (*name).to_string(),
                    arguments: arguments.clone(),
                    signature: None,
                }]))
            }
            Some(ScriptedReply::Fail(message)) => Err(HarnessError::ProviderError {
                provider: "scripted".to_string(),
                message: message.clone(),
            }),
            None => Ok(Message::assistant("script exhausted")),
        }
    }

    async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        Ok(Vec::new())
    }
}

/// A provider that answers through `stream`, for the inner-loop case: the calls
/// it executed itself arrive as `ToolExecuting`/`ToolExecuted` events.
struct InnerLoopProvider {
    attempts: AtomicUsize,
}

#[async_trait]
impl ModelProvider for InnerLoopProvider {
    fn provider_id(&self) -> &str {
        "inner-loop"
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        Ok(vec!["inner-loop-model".to_string()])
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        self.attempts.fetch_add(1, AtomicOrdering::SeqCst);
        Ok(Message::assistant("the buffered path must not be asked"))
    }

    async fn stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<
        futures_util::stream::BoxStream<'static, Result<StreamEvent, HarnessError>>,
        HarnessError,
    > {
        self.attempts.fetch_add(1, AtomicOrdering::SeqCst);
        let events: Vec<Result<StreamEvent, HarnessError>> = vec![
            Ok(StreamEvent::ToolExecuting {
                name: "read_file".to_string(),
                arguments: json!({ "path": "Cargo.toml" }),
            }),
            Ok(StreamEvent::ToolExecuted {
                name: "read_file".to_string(),
                output: "[workspace]".to_string(),
                is_error: false,
            }),
            Ok(StreamEvent::ContentDelta(
                "Read: the workspace.".to_string(),
            )),
            Ok(StreamEvent::Completed {
                finish_reason: Some("stop".to_string()),
                usage: None,
            }),
        ];
        Ok(futures_util::stream::iter(events).boxed())
    }

    async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        Ok(Vec::new())
    }
}

/// A setup with no streamed content at all: a usage-only completion frame. The
/// loop diagnoses this as an empty answer rather than concluding the turn.
struct UsageOnlyProvider {
    attempts: AtomicUsize,
}

#[async_trait]
impl ModelProvider for UsageOnlyProvider {
    fn provider_id(&self) -> &str {
        "usage-only"
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        Ok(vec!["usage-only-model".to_string()])
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        self.attempts.fetch_add(1, AtomicOrdering::SeqCst);
        Ok(Message::assistant("the buffered path must not be asked"))
    }

    async fn stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<
        futures_util::stream::BoxStream<'static, Result<StreamEvent, HarnessError>>,
        HarnessError,
    > {
        self.attempts.fetch_add(1, AtomicOrdering::SeqCst);
        let events: Vec<Result<StreamEvent, HarnessError>> = vec![Ok(StreamEvent::Completed {
            finish_reason: Some("stop".to_string()),
            usage: Some(crate::types::TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                cached_tokens: 0,
            }),
        })];
        Ok(futures_util::stream::iter(events).boxed())
    }

    async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        Ok(Vec::new())
    }
}

struct CountingMemory;

#[async_trait]
impl MemoryEngine for CountingMemory {
    async fn retrieve(
        &self,
        _query: &str,
        _limit: usize,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        Ok(Vec::new())
    }

    async fn save(&self, _record: &MemoryRecord) -> Result<(), HarnessError> {
        Ok(())
    }

    async fn update(&self, _id: &str, _record: &MemoryRecord) -> Result<(), HarnessError> {
        Ok(())
    }

    async fn forget(&self, _id: &str) -> Result<(), HarnessError> {
        Ok(())
    }

    async fn add_note_pointer(&self, _id: &str, _pointer: &str) -> Result<(), HarnessError> {
        Ok(())
    }

    fn format_as_system_prompt(&self, _memories: &[MemoryRecord]) -> String {
        String::new()
    }
}

struct CountingNotes;

#[async_trait]
impl NotesEngine for CountingNotes {
    async fn save_note(
        &self,
        _title: &str,
        _content: &str,
        _tags: &[String],
    ) -> Result<Note, HarnessError> {
        unreachable!("not used by these tests")
    }

    async fn search_notes(&self, _query: &str, _limit: usize) -> Result<Vec<Note>, HarnessError> {
        Ok(Vec::new())
    }

    async fn list_notes(&self, _limit: usize, _offset: usize) -> Result<Vec<Note>, HarnessError> {
        Ok(Vec::new())
    }

    async fn read_note(&self, _id: &str) -> Result<Note, HarnessError> {
        unreachable!("not used by these tests")
    }

    async fn update_note(
        &self,
        _id: &str,
        _title: Option<&str>,
        _content: Option<&str>,
        _tags: Option<&[String]>,
    ) -> Result<Note, HarnessError> {
        unreachable!("not used by these tests")
    }

    async fn delete_note(&self, _id: &str) -> Result<bool, HarnessError> {
        unreachable!("not used by these tests")
    }
}

/// A read-only tool that always succeeds, so a tool round completes and the
/// loop asks the model again. Read-only means the gate runs it without a human.
struct OkTool {
    runs: AtomicUsize,
}

#[async_trait]
impl Tool for OkTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "reads a file (test double)"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({ "type": "object" })
    }

    async fn execute(
        &self,
        call_id: &str,
        _arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        self.runs.fetch_add(1, AtomicOrdering::SeqCst);
        Ok(ToolResult::success(call_id, "ok"))
    }
}

/// The same succeeding tool under another name, for the hand-off round.
struct NamedOkTool(&'static str);

#[async_trait]
impl Tool for NamedOkTool {
    fn name(&self) -> &str {
        self.0
    }

    fn description(&self) -> &str {
        self.0
    }

    fn parameters(&self) -> serde_json::Value {
        json!({ "type": "object" })
    }

    async fn execute(
        &self,
        call_id: &str,
        _arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        Ok(ToolResult::success(call_id, "ok"))
    }
}

fn counting_agent<P>(
    provider: Arc<P>,
    registry: Arc<DefaultToolRegistry>,
) -> Agent<P, CountingMemory, CountingNotes, DefaultToolRegistry>
where
    P: ModelProvider + 'static,
{
    Agent::new(
        provider,
        Arc::new(CountingMemory),
        Arc::new(CountingNotes),
        registry,
        AgentConfig {
            require_hitl_for_mutation: false,
            ..AgentConfig::default()
        },
    )
}

/// A `TurnState` at the tally a turn starts from, for the `settle_model_call`
/// unit test below.
fn fresh_state() -> TurnState {
    TurnState {
        messages: vec![Message {
            role: Role::User,
            content: Some("hi".to_string()),
            reasoning: None,
            tool_calls: Vec::new(),
            tool_result: None,
            usage: None,
        }],
        user_message: Message::user("hi"),
        user_appended: true,
        executed_tools: Vec::new(),
        consecutive_failures: 0,
        last_reasoning: None,
        turn_usage: None,
        model_calls: 0,
        model_retries: 0,
        loop_rounds: 0,
        doom_loop: crate::agent::doom_loop::DoomLoopDetector::default(),
        fold_watermark: None,
        fold_policy: crate::agent::FoldPolicy {
            threshold: usize::MAX,
            ceiling: None,
            target: crate::agent::FoldTarget::All,
        },
        handoff: None,
    }
}

/// One tool round then a plain answer: two completed responses, so the turn
/// reports two model calls — one per round that produced a response.
#[tokio::test]
async fn model_calls_counts_each_completed_round_once() {
    let provider = Arc::new(ScriptedProvider {
        replies: vec![
            ScriptedReply::ToolCall("read_file"),
            ScriptedReply::Answer("done"),
        ],
        attempts: AtomicUsize::new(0),
    });
    let registry = Arc::new(DefaultToolRegistry::new());
    let tool = Arc::new(OkTool {
        runs: AtomicUsize::new(0),
    });
    registry.register(tool.clone()).await.unwrap();

    let agent = counting_agent(provider.clone(), registry);
    let outcome = agent
        .run_turn("hi", CancellationToken::new())
        .await
        .expect("turn completes");

    assert_eq!(outcome.reply, "done");
    assert_eq!(outcome.model_calls, 2, "one call per completed round");
    assert_eq!(tool.runs.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(
        provider.attempts.load(AtomicOrdering::SeqCst),
        2,
        "no retries were needed"
    );
}

/// A turn whose first response is a plain answer is a single model call.
#[tokio::test]
async fn model_calls_is_one_for_a_plain_answer() {
    let provider = Arc::new(ScriptedProvider {
        replies: vec![ScriptedReply::Answer("hi")],
        attempts: AtomicUsize::new(0),
    });
    let agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()));

    let outcome = agent
        .run_turn("hi", CancellationToken::new())
        .await
        .expect("turn completes");

    assert_eq!(outcome.model_calls, 1);
    assert_eq!(provider.attempts.load(AtomicOrdering::SeqCst), 1);
}

/// One call that fails once with a retryable error and then succeeds is still
/// one completed model call: the failed attempt produced no response, so it
/// is not counted — only the success settles. The retry waits out one real
/// backoff (~5s, as the guardrail retry test already does); there is no
/// paused-clock shortcut available in this workspace.
#[tokio::test]
async fn model_calls_counts_a_retried_call_once_not_per_attempt() {
    let provider = Arc::new(ScriptedProvider {
        replies: vec![
            ScriptedReply::Fail("Model is overloaded (HTTP 503)".to_string()),
            ScriptedReply::Answer("recovered"),
        ],
        attempts: AtomicUsize::new(0),
    });
    let agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()));

    let outcome = agent
        .run_turn("hi", CancellationToken::new())
        .await
        .expect("turn recovers");

    assert_eq!(outcome.reply, "recovered");
    assert_eq!(
        provider.attempts.load(AtomicOrdering::SeqCst),
        2,
        "one failure and one success were attempted"
    );
    assert_eq!(
        outcome.model_calls, 1,
        "a succeeded retry counts once: the failure produced no response"
    );
}

/// A call that fails on every attempt never produces a response, so the turn
/// errors without any outcome to read a count from. Cancelling during the
/// second backoff stops the loop promptly: the turn gives up on the cancel
/// rather than spending the remaining retries, having completed no call.
#[tokio::test]
async fn model_calls_stays_zero_when_every_attempt_fails() {
    let provider = Arc::new(ScriptedProvider {
        replies: (0..=MODEL_RETRY_LIMIT)
            .map(|_| ScriptedReply::Fail("Model is overloaded (HTTP 503)".to_string()))
            .collect(),
        attempts: AtomicUsize::new(0),
    });
    let agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()));
    let agent = Arc::new(agent);
    let cancel = CancellationToken::new();

    let run = tokio::spawn({
        let agent = agent.clone();
        let cancel = cancel.clone();
        async move { agent.run_turn("hi", cancel).await }
    });

    // The first failure sends the next attempt after the 5s backoff; cancel
    // during that wait. The turn unwinds with a cancel instead of burning the
    // whole 5/10/15/20s schedule, and no attempt ever produced a response.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while provider.attempts.load(AtomicOrdering::SeqCst) < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "the first attempt never ran"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    cancel.cancel();

    let error = tokio::time::timeout(std::time::Duration::from_secs(10), run)
        .await
        .expect("the turn never unwound after the cancel")
        .expect("the turn task panicked")
        .expect_err("every attempt failed before the cancel");
    assert!(
        matches!(error, HarnessError::Cancelled),
        "expected a cancel, got {error}"
    );
    assert!(
        provider.attempts.load(AtomicOrdering::SeqCst) < MODEL_RETRY_LIMIT as usize + 1,
        "the cancel stopped the loop before the retry budget was spent"
    );
    // No `TurnOutcome` exists to assert on: the count is only observable on a
    // completed turn, and a turn that never completed has none. The unit test
    // below pins the mechanism (increment only in `settle_model_call`).
}

/// A non-retryable failure on the first attempt ends the turn at once: one
/// attempt, no response, no completed call.
#[tokio::test]
async fn model_calls_stays_zero_for_a_non_retryable_first_attempt() {
    let provider = Arc::new(ScriptedProvider {
        replies: vec![ScriptedReply::Fail(
            "authentication failed: invalid api key".to_string(),
        )],
        attempts: AtomicUsize::new(0),
    });
    let agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()));

    let error = agent
        .run_turn("hi", CancellationToken::new())
        .await
        .expect_err("the turn fails");

    assert!(!error.is_retryable(), "{error}");
    assert_eq!(
        provider.attempts.load(AtomicOrdering::SeqCst),
        1,
        "a non-retryable error is not retried"
    );
}

/// A stream that ran to the end carrying only a usage frame is diagnosed as an
/// empty answer and retried by the loop's backed-off retry. Cancelling during
/// the first backoff unwinds the turn promptly, still with nothing completed
/// to count — the usage frame alone never settles a call.
#[tokio::test]
async fn model_calls_stays_zero_for_a_usage_only_stream() {
    let provider = Arc::new(UsageOnlyProvider {
        attempts: AtomicUsize::new(0),
    });
    let agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()));
    let agent = Arc::new(agent);
    let cancel = CancellationToken::new();

    let run = tokio::spawn({
        let agent = agent.clone();
        let cancel = cancel.clone();
        async move { agent.run_turn("hi", cancel).await }
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while provider.attempts.load(AtomicOrdering::SeqCst) < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "the first stream never ran"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    cancel.cancel();

    let error = tokio::time::timeout(std::time::Duration::from_secs(10), run)
        .await
        .expect("the turn never unwound after the cancel")
        .expect("the turn task panicked")
        .expect_err("a usage-only stream is not an answer");
    assert!(
        matches!(error, HarnessError::Cancelled),
        "expected a cancel, got {error}"
    );
    assert_eq!(
        provider.attempts.load(AtomicOrdering::SeqCst),
        1,
        "the cancel landed before the retry was sent"
    );
}

/// A provider that runs its own inner tool loop inside one model call still
/// counts as one completed call: the executed tools are reported on the
/// outcome, but the tally is per settled `ModelCall`, not per inner step.
#[tokio::test]
async fn model_calls_counts_an_inner_loop_call_once() {
    let provider = Arc::new(InnerLoopProvider {
        attempts: AtomicUsize::new(0),
    });
    let agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()));

    let outcome = agent
        .run_turn("hi", CancellationToken::new())
        .await
        .expect("turn completes");

    assert_eq!(outcome.reply, "Read: the workspace.");
    assert_eq!(
        provider.attempts.load(AtomicOrdering::SeqCst),
        1,
        "one streamed call, no buffered fallback"
    );
    assert_eq!(
        outcome.tool_calls.len(),
        1,
        "the provider-executed tool ran"
    );
    assert_eq!(
        outcome.model_calls, 1,
        "the inner loop is one model call, however many steps it ran inside"
    );
}

/// A turn that hands control to the other model ends on the tool round that
/// asked for it, and reports the calls of the rounds completed so far.
#[tokio::test]
async fn model_calls_reports_calls_completed_before_a_handoff() {
    let provider = Arc::new(ScriptedProvider {
        replies: vec![
            ScriptedReply::ToolCall("read_file"),
            // The hand-off is read from the arguments: a blank plan names no
            // hand-off, so this call carries one.
            ScriptedReply::ToolCallArgs("implement", json!({ "plan": "Fix x" })),
        ],
        attempts: AtomicUsize::new(0),
    });
    let registry = Arc::new(DefaultToolRegistry::new());
    registry
        .register(Arc::new(NamedOkTool("read_file")))
        .await
        .unwrap();
    registry
        .register(Arc::new(NamedOkTool("implement")))
        .await
        .unwrap();

    let agent = counting_agent(provider.clone(), registry);
    let outcome = agent
        .run_turn("hi", CancellationToken::new())
        .await
        .expect("turn hands off");

    assert!(
        outcome.handoff.is_some(),
        "the implement round handed control over"
    );
    assert_eq!(
        outcome.model_calls, 2,
        "the read round and the hand-off round both completed"
    );
    assert_eq!(provider.attempts.load(AtomicOrdering::SeqCst), 2);
}

/// The persistent-yield return in `conclude_turn` copies the same tally as the
/// normal return: a turn kept open by two plain answers and then yielded by
/// the stall cap reports both completed calls.
#[tokio::test]
async fn model_calls_reports_calls_completed_before_a_persistent_yield() {
    let provider = Arc::new(ScriptedProvider {
        replies: vec![
            ScriptedReply::Answer("halfway"),
            ScriptedReply::Answer("still going"),
        ],
        attempts: AtomicUsize::new(0),
    });
    let mut agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()));
    // Two stalled plain replies hit the stall cap and yield the turn.
    agent.set_persistent(Some(crate::work::PersistentControls::new(
        "ship it", None, 0, 2, 3,
    )));

    let outcome = agent
        .run_turn("hi", CancellationToken::new())
        .await
        .expect("turn yields");

    assert_eq!(
        provider.attempts.load(AtomicOrdering::SeqCst),
        2,
        "two plain replies were asked for"
    );
    assert_eq!(outcome.reply, "still going");
    assert_eq!(
        outcome.model_calls, 2,
        "both plain replies completed a model call before the yield"
    );
    assert!(outcome.handoff.is_none());
}

/// The increment itself: `settle_model_call` adds exactly one per settled
/// call, however many times it runs, and a still-zero tally stays zero until
/// the first settlement — which is why a turn that never completes a call
/// reports nothing (there is no outcome) rather than a stale count.
#[tokio::test]
async fn settle_model_call_increments_model_calls_once_per_settled_call() {
    let provider = Arc::new(ScriptedProvider {
        replies: vec![ScriptedReply::Answer("ok")],
        attempts: AtomicUsize::new(0),
    });
    let agent = counting_agent(provider, Arc::new(DefaultToolRegistry::new()));
    let mut state = fresh_state();
    assert_eq!(state.model_calls, 0, "a fresh turn has completed no calls");

    let mut first = Message::assistant("one");
    agent
        .settle_model_call(&mut state, &mut first, None, 0, "")
        .await
        .expect("first call settles");
    assert_eq!(state.model_calls, 1);

    let mut second = Message::assistant("two");
    agent
        .settle_model_call(&mut state, &mut second, None, 0, "")
        .await
        .expect("second call settles");
    assert_eq!(state.model_calls, 2, "one increment per settled call");
}

static FREE_ROUTE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct FreeRouteResetProvider {
    bump_ip_reset: bool,
    stream_attempts: AtomicUsize,
    complete_attempts: AtomicUsize,
}

#[async_trait]
impl ModelProvider for FreeRouteResetProvider {
    fn provider_id(&self) -> &str {
        "opencode-free"
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        Ok(vec!["big-pickle".to_string()])
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        self.complete_attempts.fetch_add(1, AtomicOrdering::SeqCst);
        panic!("opencode-free must never fall back to buffered complete()");
    }

    async fn stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<
        futures_util::stream::BoxStream<'static, Result<StreamEvent, HarnessError>>,
        HarnessError,
    > {
        let attempt = self.stream_attempts.fetch_add(1, AtomicOrdering::SeqCst);
        if self.bump_ip_reset && attempt == 0 {
            // The bypass minted a fresh bucket during this call, but this
            // attempt still fails with the limit error; the in-turn resend
            // (next attempt) is the one that succeeds.
            crate::quota_recovery::note_ip_reset_changed();
            return Err(HarnessError::RateLimited {
                provider: "opencode-free".to_string(),
                retry_after_secs: None,
            });
        }
        if self.bump_ip_reset && attempt == 1 {
            let events = vec![
                Ok(StreamEvent::ContentDelta("resent".to_string())),
                Ok(StreamEvent::Completed {
                    usage: None,
                    finish_reason: None,
                }),
            ];
            return Ok(Box::pin(futures_util::stream::iter(events)));
        }
        Err(HarnessError::RateLimited {
            provider: "opencode-free".to_string(),
            retry_after_secs: None,
        })
    }

    async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        Ok(Vec::new())
    }
}

/// When the bypass confirms an IP change and increments the reset count during
/// a call, the same round is resent inside the turn (`STAGE_UP`, turn token
/// untouched, no host respawn armed) and the turn completes on the fresh bucket.
/// The free route never falls back to buffered `complete()`.
#[tokio::test]
async fn opencode_free_resends_same_round_when_ip_count_changes() {
    let _guard = FREE_ROUTE_TEST_LOCK.lock().await;
    crate::quota_recovery::set_recovery_stage(crate::quota_recovery::STAGE_IDLE);

    let provider = Arc::new(FreeRouteResetProvider {
        bump_ip_reset: true,
        stream_attempts: AtomicUsize::new(0),
        complete_attempts: AtomicUsize::new(0),
    });
    let agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()));
    let cancel = CancellationToken::new();

    let outcome = agent
        .run_turn("hi", cancel.clone())
        .await
        .expect("turn must complete on the resent round, not stop");

    assert!(
        !cancel.is_cancelled(),
        "session turn token must not be cancelled by an IP-reset resend"
    );
    assert_eq!(
        crate::quota_recovery::recovery_stage(),
        crate::quota_recovery::STAGE_UP
    );
    assert!(
        !agent.take_resume_after_stop(),
        "in-loop resend must not arm a host /continue respawn"
    );
    assert_eq!(
        provider.stream_attempts.load(AtomicOrdering::SeqCst),
        2,
        "first attempt hits the limit, second resends on the fresh bucket"
    );
    assert_eq!(
        provider.complete_attempts.load(AtomicOrdering::SeqCst),
        0,
        "free route must never fall back to buffered complete()"
    );
    assert_eq!(outcome.reply, "resent");
}

/// When a free-route rate-limit error occurs WITHOUT an IP count change, the
/// stop-session + `/continue` path must NOT trigger (no false stops, no
/// repeating, no buffered fallback).
#[tokio::test]
async fn opencode_free_does_not_stop_or_arm_continue_when_ip_count_unchanged() {
    let _guard = FREE_ROUTE_TEST_LOCK.lock().await;
    crate::quota_recovery::set_recovery_stage(crate::quota_recovery::STAGE_IDLE);

    let provider = Arc::new(FreeRouteResetProvider {
        bump_ip_reset: false,
        stream_attempts: AtomicUsize::new(0),
        complete_attempts: AtomicUsize::new(0),
    });
    let agent = Arc::new(counting_agent(
        provider.clone(),
        Arc::new(DefaultToolRegistry::new()),
    ));
    let cancel = CancellationToken::new();

    let run = tokio::spawn({
        let agent = agent.clone();
        let cancel = cancel.clone();
        async move { agent.run_turn("hi", cancel).await }
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while provider.stream_attempts.load(AtomicOrdering::SeqCst) < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "first stream attempt never ran"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // Give the post-attempt branch a moment to settle into the normal backoff wait.
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    assert!(
        !cancel.is_cancelled(),
        "turn must NOT stop itself when IP count did not change"
    );
    assert!(
        !agent.take_resume_after_stop(),
        "/continue respawn must NOT be armed when IP count did not change"
    );
    assert_eq!(
        provider.complete_attempts.load(AtomicOrdering::SeqCst),
        0,
        "free route must never fall back to buffered complete()"
    );

    cancel.cancel();
    let err = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("turn unwound on user cancel")
        .expect("turn task did not panic")
        .expect_err("cancelled turn returns error");
    assert!(matches!(err, HarnessError::Cancelled), "got {err}");
}

#[tokio::test]
async fn doom_loop_nudges_then_halts_repeated_identical_tool_calls() {
    let provider = Arc::new(ScriptedProvider {
        replies: vec![
            ScriptedReply::ToolCallArgs("read_file", json!({"path": "a.rs"})),
            ScriptedReply::ToolCallArgs("read_file", json!({"path": "a.rs"})),
            ScriptedReply::ToolCallArgs("read_file", json!({"path": "a.rs"})),
            ScriptedReply::ToolCallArgs("read_file", json!({"path": "a.rs"})),
            ScriptedReply::Answer("should not reach"),
        ],
        attempts: AtomicUsize::new(0),
    });
    let registry = Arc::new(DefaultToolRegistry::new());
    registry
        .register(Arc::new(NamedOkTool("read_file")))
        .await
        .unwrap();

    let agent = counting_agent(provider.clone(), registry);
    let err = agent
        .run_turn("hi", CancellationToken::new())
        .await
        .expect_err("doom loop must halt the turn");

    assert!(
        matches!(err, HarnessError::DoomLoopDetected { repeats: 3, .. }),
        "expected DoomLoopDetected, got {err:?}"
    );
    assert_eq!(provider.attempts.load(AtomicOrdering::SeqCst), 4);
}

#[tokio::test]
async fn work_mode_rejects_goal_complete_while_open_todos_remain() {
    let dir = std::env::temp_dir().join(format!("luna-work-todos-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let scope = crate::tools::TodoScope::new(dir.clone(), "sess-work-test");
    std::fs::write(
        scope.path(),
        serde_json::json!({
            "items": [
                { "id": 1, "text": "finish migration", "status": "pending" }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let provider = Arc::new(ScriptedProvider {
        replies: vec![
            ScriptedReply::Answer("all done\n<goal_complete>"),
            ScriptedReply::Answer("blocked on key\n<goal_blocked: need api key>"),
        ],
        attempts: AtomicUsize::new(0),
    });
    let mut agent = counting_agent(provider.clone(), Arc::new(DefaultToolRegistry::new()))
        .with_todo_scope(scope);
    let controls = crate::work::PersistentControls::new("ship it", None, 0, 2, 3);
    agent.set_persistent(Some(controls.clone()));

    let outcome = agent
        .run_turn("ship it", CancellationToken::new())
        .await
        .expect("turn ends on explicit blocker");

    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        provider.attempts.load(AtomicOrdering::SeqCst),
        2,
        "<goal_complete> with open todos must be rejected and retried"
    );
    assert!(outcome.reply.contains("<goal_blocked:"));
}
