//! Per-turn / per-round todo injection: the unfinished list must reach the model
//! on every call without the model having to remember (or re-ask for) it, and the
//! compaction summariser must receive the same snapshot as authoritative state.
//!
//! The provider is the shared `RecordingProvider` (buffered `complete`, which the
//! turn loop reaches through `stream_completion`'s fallback), so `last_request()`
//! is exactly what the model was sent.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use harness_core::tools::{TodoItem, TodoListTool, TodoScope, TodoSnapshot, TodoStatus};
use harness_core::*;
use tokio_util::sync::CancellationToken;

mod common;
use common::*;

/// Write `snapshot` to the file `scope` points at, the way `TodoListTool::store` would.
fn write_snapshot(scope: &TodoScope, snapshot: &TodoSnapshot) {
    let path = scope.path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let next_id = snapshot.items.iter().map(|i| i.id).max().unwrap_or(0) + 1;
    let raw = serde_json::json!({
        "next_id": next_id,
        "items": snapshot.items.iter().map(|i| serde_json::json!({
            "id": i.id,
            "text": i.text,
            "status": match i.status {
                TodoStatus::Pending => "pending",
                TodoStatus::InProgress => "in_progress",
                TodoStatus::Done => "done",
            },
        })).collect::<Vec<_>>(),
    });
    std::fs::write(&path, raw.to_string()).unwrap();
}

fn scope_with(dir: &std::path::Path, session: &str, items: Vec<TodoItem>) -> TodoScope {
    let scope = TodoScope::new(dir.join("todos"), session);
    write_snapshot(&scope, &TodoSnapshot { items });
    scope
}

fn agent_with(
    provider: Arc<RecordingProvider>,
    scope: Option<TodoScope>,
) -> Agent<RecordingProvider, MockMemory, MockNotes, DefaultToolRegistry> {
    let agent = Agent::new(
        provider,
        Arc::new(MockMemory),
        Arc::new(MockNotes),
        Arc::new(DefaultToolRegistry::new()),
        AgentConfig::default(),
    );
    match scope {
        Some(scope) => agent.with_todo_scope(scope),
        None => agent,
    }
}

fn request_text(messages: &[Message]) -> String {
    messages
        .iter()
        .filter_map(|m| m.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn unfinished_todos_are_injected_into_the_first_request_every_turn() {
    let dir = tempfile::tempdir().unwrap();
    let scope = scope_with(
        dir.path(),
        "s1",
        vec![
            TodoItem {
                id: 1,
                text: "Inspect prompt building".to_string(),
                status: TodoStatus::Pending,
            },
            TodoItem {
                id: 2,
                text: "Wire the injection".to_string(),
                status: TodoStatus::InProgress,
            },
            TodoItem {
                id: 3,
                text: "Already finished step".to_string(),
                status: TodoStatus::Done,
            },
        ],
    );
    let provider = Arc::new(RecordingProvider::new("done"));
    let agent = agent_with(provider.clone(), Some(scope));

    agent
        .run_turn("first", CancellationToken::new())
        .await
        .unwrap();
    agent
        .run_turn("second", CancellationToken::new())
        .await
        .unwrap();

    // Both turns sent the open items; the finished one never appears.
    let first = request_text(&provider.received.lock().unwrap()[0]);
    let second = request_text(&provider.last_request());
    for text in [&first, &second] {
        assert!(text.contains("CURRENT TODO LIST"), "no todo block:\n{text}");
        assert!(
            text.contains("[1] pending: Inspect prompt building"),
            "{text}"
        );
        assert!(
            text.contains("[2] in_progress: Wire the injection"),
            "{text}"
        );
        assert!(
            !text.contains("Already finished step"),
            "done tasks must not be carried:\n{text}"
        );
    }

    // The system prompt built at turn-open carries the snapshot too, so a
    // resumed session sees it before its first round runs.
    let system = provider.last_request()[0]
        .content
        .clone()
        .unwrap_or_default();
    assert!(
        system.contains("CURRENT TODO LIST"),
        "system prompt:\n{system}"
    );
}

#[tokio::test]
async fn todo_block_is_re_read_live_so_a_mid_turn_update_lands_in_the_next_round() {
    // A provider that first asks for a `todo_list` call (which flips item 1 to
    // done on disk) and only then answers: round two's request must carry the
    // *new* state, not the snapshot round one was sent.
    struct ToolCallingProvider {
        received: Mutex<Vec<Vec<Message>>>,
    }

    #[async_trait]
    impl ModelProvider for ToolCallingProvider {
        fn provider_id(&self) -> &str {
            "tool-calling"
        }
        async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
            Ok(vec!["tool-model".to_string()])
        }
        async fn complete(
            &self,
            messages: &[Message],
            _tools: &[ToolDefinition],
            _options: &CompletionOptions,
        ) -> Result<Message, HarnessError> {
            let mut received = self.received.lock().unwrap();
            received.push(messages.to_vec());
            if received.len() == 1 {
                let mut msg = Message::assistant_with_tools(vec![ToolCall {
                    id: "call-1".to_string(),
                    name: "todo_list".to_string(),
                    arguments: serde_json::json!({"action": "update", "id": 1, "status": "done"}),
                    signature: None,
                }]);
                msg.content = Some("marking step one done".to_string());
                Ok(msg)
            } else {
                Ok(Message::assistant("all steps accounted for".to_string()))
            }
        }
        async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
            Ok(Vec::new())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let scope = scope_with(
        dir.path(),
        "s1",
        vec![
            TodoItem {
                id: 1,
                text: "First step".to_string(),
                status: TodoStatus::InProgress,
            },
            TodoItem {
                id: 2,
                text: "Second step".to_string(),
                status: TodoStatus::Pending,
            },
        ],
    );
    let provider = Arc::new(ToolCallingProvider {
        received: Mutex::new(Vec::new()),
    });
    let registry = Arc::new(DefaultToolRegistry::new());
    registry
        .register(Arc::new(TodoListTool::new(scope.clone())))
        .await
        .unwrap();

    let agent = Agent::new(
        provider.clone(),
        Arc::new(MockMemory),
        Arc::new(MockNotes),
        registry,
        AgentConfig::default(),
    )
    .with_todo_scope(scope);

    agent
        .run_turn("go", CancellationToken::new())
        .await
        .unwrap();

    let received = provider.received.lock().unwrap();
    assert_eq!(
        received.len(),
        2,
        "expected the tool round and the follow-up call"
    );
    let round_one = request_text(&received[0]);
    let round_two = request_text(&received[1]);
    assert!(
        round_one.contains("[1] in_progress: First step"),
        "{round_one}"
    );
    assert!(
        round_one.contains("[2] pending: Second step"),
        "{round_one}"
    );
    // The authoritative block is re-read after the tool ran: item 1 is gone
    // from the *trailing* note, item 2 remains. The system prompt built at
    // turn-open still carries round one's snapshot text (it is the static
    // prompt for this turn), so liveness is proven by the trailing blocks,
    // not by the absence of item 1 anywhere in the request.
    let trailing_one: Vec<&Message> = received[0]
        .iter()
        .filter(|m| {
            m.content
                .as_deref()
                .is_some_and(|c| c.contains("CURRENT TODO LIST"))
        })
        .collect();
    let trailing_two: Vec<&Message> = received[1]
        .iter()
        .filter(|m| {
            m.content
                .as_deref()
                .is_some_and(|c| c.contains("CURRENT TODO LIST"))
        })
        .collect();
    assert_eq!(
        trailing_one.len(),
        2,
        "round one: turn-open system prompt + live trailing note"
    );
    assert_eq!(
        trailing_two.len(),
        2,
        "round two must carry a fresh live trailing note"
    );
    let live_two = trailing_two.last().unwrap().content.as_deref().unwrap();
    assert!(
        !live_two.contains("[1] in_progress: First step"),
        "the live block must drop the finished item:\n{live_two}"
    );
    assert!(live_two.contains("[2] pending: Second step"), "{live_two}");
    assert!(
        trailing_one
            .last()
            .unwrap()
            .content
            .as_deref()
            .unwrap()
            .contains("[1] in_progress: First step"),
        "round one's live block had item 1 in progress"
    );
}

#[tokio::test]
async fn no_block_when_scope_is_unwired_empty_or_all_done() {
    let dir = tempfile::tempdir().unwrap();

    // Unwired scope: schema only, exactly the pre-fix behaviour.
    let provider = Arc::new(RecordingProvider::new("done"));
    agent_with(provider.clone(), None)
        .run_turn("go", CancellationToken::new())
        .await
        .unwrap();
    assert!(
        !request_text(&provider.last_request()).contains("CURRENT TODO LIST"),
        "unwired scope must not inject"
    );

    // Wired scope, empty file.
    let empty = scope_with(dir.path(), "s-empty", vec![]);
    let provider = Arc::new(RecordingProvider::new("done"));
    agent_with(provider.clone(), Some(empty))
        .run_turn("go", CancellationToken::new())
        .await
        .unwrap();
    assert!(
        !request_text(&provider.last_request()).contains("CURRENT TODO LIST"),
        "empty list must not inject"
    );

    // Wired scope, everything done.
    let done_only = scope_with(
        dir.path(),
        "s-done",
        vec![TodoItem {
            id: 1,
            text: "Finished".to_string(),
            status: TodoStatus::Done,
        }],
    );
    let provider = Arc::new(RecordingProvider::new("done"));
    agent_with(provider.clone(), Some(done_only))
        .run_turn("go", CancellationToken::new())
        .await
        .unwrap();
    assert!(
        !request_text(&provider.last_request()).contains("CURRENT TODO LIST"),
        "all-done list must not inject"
    );
}

#[test]
fn compaction_instruction_has_a_todo_state_section() {
    let body = harness_core::prompts::section(harness_core::prompts::COMPACTION_INSTRUCTION)
        .expect("compaction instruction loads");
    assert!(body.contains("## Todo State"), "{body}");
    // The section sits where the checkpoint order promises it: after Work State,
    // before Next Move.
    let work = body.find("## Work State").unwrap();
    let todo = body.find("## Todo State").unwrap();
    let next = body.find("## Next Move").unwrap();
    assert!(work < todo && todo < next, "section order:\n{body}");
    assert!(
        harness_core::CHECKPOINT_SECTIONS.contains(&"Todo State"),
        "CHECKPOINT_SECTIONS must name the new heading"
    );
}

#[tokio::test]
async fn compaction_summariser_receives_the_authoritative_todo_snapshot() {
    let provider = Arc::new(RecordingProvider::new("SUMMARY"));
    let block = harness_core::tools::unfinished_todo_block(&TodoSnapshot {
        items: vec![
            TodoItem {
                id: 7,
                text: "Ship the injection".to_string(),
                status: TodoStatus::InProgress,
            },
            TodoItem {
                id: 8,
                text: "Verify online".to_string(),
                status: TodoStatus::Pending,
            },
        ],
    })
    .expect("open items produce a block");

    let history = common::history(6);
    compact_all_with_todo(&*provider, "recording-model", &history, Some(&block))
        .await
        .unwrap()
        .expect("history folds");

    let sent = provider.last_request();
    let text = request_text(&sent);
    assert!(
        text.contains("AUTHORITATIVE UNFINISHED TODO STATE"),
        "{text}"
    );
    assert!(
        text.contains("[7] in_progress: Ship the injection"),
        "{text}"
    );
    assert!(text.contains("[8] pending: Verify online"), "{text}");
    // The instruction itself demands the Todo State section.
    let system = sent[0].content.clone().unwrap_or_default();
    assert!(system.contains("## Todo State"), "{system}");
}

#[tokio::test]
async fn compaction_without_a_block_keeps_the_old_input_shape() {
    let provider = Arc::new(RecordingProvider::new("SUMMARY"));
    let history = common::history(6);
    compact_all_with_todo(&*provider, "recording-model", &history, None)
        .await
        .unwrap()
        .expect("history folds");
    let text = request_text(&provider.last_request());
    assert!(
        !text.contains("AUTHORITATIVE UNFINISHED TODO STATE"),
        "no block, no authoritative trailer:\n{text}"
    );
}
