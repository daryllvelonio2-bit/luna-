use super::*;
use async_trait::async_trait;
use futures_util::stream::{BoxStream, StreamExt};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::types::{
    CompletionOptions, MemoryRecord, Message, Note, StreamEvent, TokenUsage, ToolDefinition,
};
use crate::usage::UsageFilter;

/// Two batches that start in the same second must not share a child ID: a shared ID would
/// overwrite the task record, the cancellation token and the log path, and leave two children
/// running in one child session.
#[test]
fn child_session_ids_are_unique_across_batches_within_one_second() {
    let ids: Vec<String> = (0..64).map(|_| new_child_session_id()).collect();
    let unique: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "duplicate child ID: {ids:?}");
    assert!(
        ids.iter().all(|id| id.starts_with("sub_")),
        "the prefix is kept: {ids:?}"
    );
}

#[tokio::test]
async fn the_inactivity_watchdog_stops_a_silent_child() {
    let tracker =
        SubagentActivityTracker::new("sub_silent".to_string(), "wait".to_string(), None, None);
    let cancel = CancellationToken::new();

    let result = await_subagent_with_inactivity_timeout(
        std::future::pending::<()>(),
        &tracker,
        Duration::from_millis(40),
        &cancel,
    )
    .await;

    assert!(result.is_err(), "a silent child must not run forever");
    assert!(
        result.unwrap_err().contains("no progress"),
        "the failure names the inactivity timeout"
    );
    assert!(cancel.is_cancelled(), "the stalled child is cancelled");
}

#[tokio::test]
async fn progress_resets_the_inactivity_watchdog() {
    let tracker =
        SubagentActivityTracker::new("sub_active".to_string(), "work".to_string(), None, None);
    let progress_tracker = tracker.clone();
    let cancel = CancellationToken::new();
    let progress = async move {
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            progress_tracker.record(SubagentActivity::ModelStreaming);
        }
        Ok::<(), String>(())
    };

    let result = await_subagent_with_inactivity_timeout(
        progress,
        &tracker,
        Duration::from_millis(100),
        &cancel,
    )
    .await;

    assert!(
        result.is_ok(),
        "a child that keeps reporting progress is not stopped by total duration"
    );
}

/// Records every request's last user text, so a test can tell which turn
/// saw which prompt (echo tests otherwise answer "done" blind).
struct RecordingProvider {
    seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ModelProvider for RecordingProvider {
    fn provider_id(&self) -> &str {
        "mock"
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        if let Some(last) = messages.iter().rev().find(|m| m.role == crate::Role::User) {
            self.seen
                .lock()
                .unwrap()
                .push(last.content.clone().unwrap_or_default());
        }
        Ok(Message::assistant("done"))
    }

    async fn stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let done = self.complete(messages, tools, options).await?;
        let events: Vec<Result<StreamEvent, HarnessError>> = vec![
            Ok(StreamEvent::ContentDelta("done".to_string())),
            Ok(StreamEvent::Completed {
                finish_reason: Some("stop".to_string()),
                usage: None,
            }),
        ];
        let _ = done;
        Ok(futures_util::stream::iter(events).boxed())
    }

    async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        Ok(Vec::new())
    }
}

struct EchoProvider;

#[async_trait]
impl ModelProvider for EchoProvider {
    fn provider_id(&self) -> &str {
        "mock"
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        Ok(Message::assistant("done"))
    }

    async fn stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let events: Vec<Result<StreamEvent, HarnessError>> = vec![
            Ok(StreamEvent::ContentDelta("done".to_string())),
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

/// A child model that reasons and then stops without writing an answer or calling a tool —
/// the shape sub_20261212_175254258_112765_1 returned (4,421 reasoning tokens, no text).
struct SilentProvider;

#[async_trait]
impl ModelProvider for SilentProvider {
    fn provider_id(&self) -> &str {
        "silent"
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        Ok(Message::assistant(crate::types::NO_TEXT_RESPONSE))
    }

    async fn stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let events: Vec<Result<StreamEvent, HarnessError>> = vec![
            Ok(StreamEvent::ReasoningDelta(
                "let me plan the greps first...".to_string(),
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

struct EmptyMemory;

#[async_trait]
impl MemoryEngine for EmptyMemory {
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

    async fn add_note_pointer(&self, _note_id: &str, _pointer: &str) -> Result<(), HarnessError> {
        Ok(())
    }

    async fn remove_note_pointer(&self, _note_id: &str) -> Result<(), HarnessError> {
        Ok(())
    }

    fn format_as_system_prompt(&self, _memories: &[MemoryRecord]) -> String {
        String::new()
    }
}

struct EmptyNotes;

#[async_trait]
impl NotesEngine for EmptyNotes {
    async fn save_note(
        &self,
        _title: &str,
        _content: &str,
        _tags: &[String],
    ) -> Result<Note, HarnessError> {
        unreachable!("not used by this test")
    }

    async fn search_notes(&self, _query: &str, _limit: usize) -> Result<Vec<Note>, HarnessError> {
        Ok(Vec::new())
    }

    async fn list_notes(&self, _limit: usize, _offset: usize) -> Result<Vec<Note>, HarnessError> {
        Ok(Vec::new())
    }

    async fn read_note(&self, _id: &str) -> Result<Note, HarnessError> {
        unreachable!("not used by this test")
    }

    async fn update_note(
        &self,
        _id: &str,
        _title: Option<&str>,
        _content: Option<&str>,
        _tags: Option<&[String]>,
    ) -> Result<Note, HarnessError> {
        unreachable!("not used by this test")
    }

    async fn delete_note(&self, _id: &str) -> Result<bool, HarnessError> {
        unreachable!("not used by this test")
    }
}

/// A provider whose identity is visible, so a test can tell which one a child actually used.
struct NamedProvider(&'static str);

#[async_trait]
impl ModelProvider for NamedProvider {
    fn provider_id(&self) -> &str {
        self.0
    }

    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        Ok(Vec::new())
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        Ok(Message::assistant(self.0))
    }

    async fn stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        let events: Vec<Result<StreamEvent, HarnessError>> = vec![
            Ok(StreamEvent::ContentDelta(self.0.to_string())),
            Ok(StreamEvent::Completed {
                finish_reason: Some("stop".to_string()),
                usage: None,
            }),
        ];
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        Ok(Vec::new())
    }
}

/// The finding: the tool kept the provider it was built with, so a child spawned after `/model`
/// billed the startup model. Children must follow the live binding.
#[tokio::test]
async fn children_run_on_the_provider_the_tool_was_rebound_to() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let delegate = DelegateTaskTool::new(
        Arc::new(NamedProvider("startup")),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config,
    );
    delegate.set_provider(Arc::new(NamedProvider("switched")));

    assert_eq!(delegate.provider().provider_id(), "switched");

    let cancel = CancellationToken::new();
    let result = delegate
        .execute(
            "call_rebound",
            &json!({ "tasks": [{ "goal": "Report which model you are" }], "background": false }),
            &cancel,
        )
        .await
        .expect("blocking spawn succeeds");

    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("switched"),
        "the child replied through the rebound provider: {}",
        result.content
    );
}

#[tokio::test]
async fn a_background_child_reports_start_progress_and_finish() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config,
    );
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_by_callback = seen.clone();
    delegate.set_event_notifier(Arc::new(move |event| {
        let label = match event {
            SubagentTaskEvent::Started { .. } => "started",
            SubagentTaskEvent::Progress { .. } => "progress",
            SubagentTaskEvent::Finished { .. } => "finished",
        };
        seen_by_callback.lock().unwrap().push(label.to_string());
    }));

    let cancel = CancellationToken::new();
    let result = delegate
        .execute(
            "call_background",
            &json!({ "tasks": [{ "goal": "Inspect the delegate path" }] }),
            &cancel,
        )
        .await
        .expect("background spawn succeeds");

    assert!(!result.is_error, "{}", result.content);
    for _ in 0..200 {
        if seen.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let seen = seen.lock().unwrap().clone();
    assert!(seen.contains(&"started".to_string()), "{seen:?}");
    assert!(seen.contains(&"progress".to_string()), "{seen:?}");
    assert!(seen.contains(&"finished".to_string()), "{seen:?}");
}

/// Delivery ownership: a registered completion notifier means the host delivers the result
/// itself (store + wake/steer), so the core must not ALSO push its steer notice — that
/// produced a duplicate when the parent was busy and a stranded, late duplicate when it was
/// idle. With no notifier, the steer notice remains the fallback delivery.
#[tokio::test]
async fn a_registered_notifier_suppresses_the_steer_notice_and_absence_keeps_it() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let notified = Arc::new(Mutex::new(Vec::<String>::new()));
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config.clone(),
    );
    delegate.set_steer_handle(queue.clone());
    let notified_by_callback = notified.clone();
    delegate.set_notifier(Arc::new(move |record| {
        notified_by_callback.lock().unwrap().push(record.id.clone());
    }));

    let cancel = CancellationToken::new();
    delegate
        .execute(
            "call_notified",
            &json!({ "tasks": [{ "goal": "Report back through the notifier" }] }),
            &cancel,
        )
        .await
        .expect("background spawn succeeds");
    for _ in 0..200 {
        if !notified.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        notified.lock().unwrap().len(),
        1,
        "the host notifier ran once"
    );
    // The notifier runs before the steer fallback in the same finish path, so by the time
    // it has fired the fallback decision is already made: the queue must stay empty.
    assert!(
        queue.lock().unwrap().is_empty(),
        "no duplicate steer notice beside a host notifier: {:?}",
        queue.lock().unwrap()
    );

    // Without a notifier the steer queue is the only delivery channel left.
    let fallback = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config,
    );
    fallback.set_steer_handle(queue.clone());
    fallback
        .execute(
            "call_fallback",
            &json!({ "tasks": [{ "goal": "Report back through the steer queue" }] }),
            &cancel,
        )
        .await
        .expect("background spawn succeeds");
    for _ in 0..200 {
        if !queue.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let queued: Vec<String> = queue.lock().unwrap().iter().cloned().collect();
    assert_eq!(
        queued.len(),
        1,
        "the fallback notice arrived exactly once: {queued:?}"
    );
    assert!(queued[0].contains("[SUBAGENT NOTIFICATION]"), "{queued:?}");
}

/// A child belongs to the session that started it: its notice must not land in another
/// session's conversation.
#[tokio::test]
async fn a_child_reports_the_session_that_started_it() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config,
    );
    let owners = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let owners_by_callback = owners.clone();
    delegate.set_event_notifier(Arc::new(move |event| match event {
        SubagentTaskEvent::Started { session, .. } => {
            owners_by_callback.lock().unwrap().push(session);
        }
        SubagentTaskEvent::Finished { record } => {
            owners_by_callback
                .lock()
                .unwrap()
                .push(record.parent_session.clone());
        }
        _ => {}
    }));

    let cancel = CancellationToken::new();
    crate::session_context::scope(
        "session-a",
        None,
        delegate.execute(
            "call_scoped",
            &json!({ "tasks": [{ "goal": "Stay in my session" }] }),
            &cancel,
        ),
    )
    .await
    .expect("background spawn succeeds");

    for _ in 0..200 {
        if owners.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let owners = owners.lock().unwrap().clone();
    assert_eq!(owners.len(), 2, "started and finished reported: {owners:?}");
    for owner in &owners {
        assert_eq!(owner.as_deref(), Some("session-a"), "{owners:?}");
    }
}

#[tokio::test]
async fn a_worker_forks_the_conversation_and_reports_as_a_subagent() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let store = Arc::new(
        SqliteSessionStore::new(Some(tmp.path().join("sessions.db"))).expect("open session store"),
    );
    let source_id = store.ensure_session("s_source").await.unwrap().id;
    store
        .append(
            &source_id,
            &Message::user("the bug is in src/parser.rs"),
            false,
        )
        .await
        .unwrap();

    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        Some(store.clone()),
        config,
    );
    let seen = Arc::new(Mutex::new(Vec::<SubagentTaskEvent>::new()));
    let seen_by_callback = seen.clone();
    delegate.set_event_notifier(Arc::new(move |event| {
        seen_by_callback.lock().unwrap().push(event);
    }));

    let profile = WorkerProfile {
        provider: "nvidia".to_string(),
        model: "tiny-model".to_string(),
        reasoning_effort: Some(ReasoningEffort::Low),
    };
    let child_id = delegate
        .spawn_worker(
            "carbon",
            "fix the failing parser test",
            None,
            &source_id,
            Arc::new(EchoProvider),
            &profile,
        )
        .await
        .expect("worker spawns");

    // The fork is seeded from the source conversation and carries the worker identity + model.
    let record = store.get(&child_id).await.unwrap();
    assert_eq!(record.name, "worker:carbon");
    assert_eq!(
        record.model,
        Some(("nvidia".to_string(), "tiny-model".to_string()))
    );
    let replay = store.replay(&child_id, 100).await.unwrap();
    let history = replay
        .history
        .iter()
        .filter_map(|stored| stored.message.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        history.contains("the bug is in src/parser.rs"),
        "worker replays the caller's conversation: {history}"
    );

    let mut finished = false;
    for _ in 0..300 {
        let done = seen
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, SubagentTaskEvent::Finished { .. }));
        if done {
            finished = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(finished, "worker must report a finish event");

    let record = delegate
        .list_tasks()
        .await
        .into_iter()
        .find(|task| task.id == child_id)
        .expect("worker is recorded as a subagent task");
    assert!(
        record
            .context
            .as_deref()
            .is_some_and(|context| context.starts_with("worker profile:")),
        "the record is marked as a worker for the viewer"
    );
}

#[test]
fn test_delegate_tool_mutating_calls() {
    let dummy = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        Config::default(),
    );

    assert!(dummy.is_mutating());
    assert!(dummy.is_mutating_call(&json!({"action": "spawn", "tasks": [{"goal": "test"}]})));
    assert!(dummy.is_mutating_call(&json!({"tasks": [{"goal": "test"}]})));
    assert!(!dummy.is_mutating_call(&json!({"action": "list"})));
    assert!(!dummy.is_mutating_call(&json!({"action": "poll", "task_id": "sub_1"})));
    assert!(!dummy.is_mutating_call(&json!({"action": "wait", "timeout_secs": 10})));
}

#[tokio::test]
async fn test_subagent_child_approver_fails_closed() {
    use crate::approval::{ApprovalRequest, Approver};
    let approver = NonInteractive::new("delegated subagent");
    let req = ApprovalRequest::default();
    let err = approver.approve(&req).await.unwrap_err();
    assert!(matches!(err, HarnessError::ApprovalRejected(_)));
}

/// A background child has no stdin, but it must still inherit the session's standing answer.
/// `--yes` / `tools.approval = allow` used to be ignored by every delegated child, which denied
/// its writes even though the user had already said yes.
#[tokio::test]
async fn a_delegated_child_honours_the_session_approval_mode() {
    use crate::approval::{ApprovalDecision, ApprovalMode, ApprovalRequest};

    let req = ApprovalRequest::default();

    let allow = super::subagent_approver(ApprovalMode::Allow, None);
    assert_eq!(
        allow.approve(&req).await.unwrap(),
        ApprovalDecision::Run,
        "an allow session must not turn into a denial in the child"
    );

    let deny = super::subagent_approver(ApprovalMode::Deny, None);
    assert_eq!(
        deny.approve(&req).await.unwrap(),
        ApprovalDecision::Deny,
        "a deny session stays denied"
    );

    let ask = super::subagent_approver(ApprovalMode::Ask, None);
    let err = ask.approve(&req).await.unwrap_err();
    assert!(
        matches!(err, HarnessError::ApprovalRejected(_)),
        "ask in the background fails closed: {err}"
    );
}

/// A caller-supplied gate always wins over the mode fallback: the interactive host's approver is
/// the same object the main turn holds, with its live allow-all/plan-mode state.
#[tokio::test]
async fn a_provided_approver_takes_precedence_over_the_mode() {
    use crate::approval::{AllowAll, ApprovalDecision, ApprovalRequest, Approver};

    let req = ApprovalRequest::default();
    let provided: Arc<dyn Approver> = Arc::new(AllowAll);
    let resolved = super::subagent_approver(ApprovalMode::Deny, Some(provided.clone()));

    assert_eq!(
        resolved.approve(&req).await.unwrap(),
        ApprovalDecision::Run,
        "a supplied gate must not be replaced by the mode fallback"
    );
    assert!(
        Arc::ptr_eq(&resolved, &provided),
        "the exact supplied gate is handed to the child"
    );
}

/// Both regular spawn paths read the same field as the worker path through `attached_approver`.
/// Driving a full spawn here would need a model that emits a mutating tool call; the shared seam
/// pins the wiring instead: with a gate attached, an `ask` child no longer gets `NonInteractive`.
#[tokio::test]
async fn a_regular_child_sees_the_attached_session_approver() {
    use crate::approval::{AllowAll, ApprovalDecision, ApprovalRequest, Approver};

    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        Config::default(),
    );
    assert!(
        delegate.attached_approver().is_none(),
        "headless has no gate attached and must stay fail closed"
    );

    let provided: Arc<dyn Approver> = Arc::new(AllowAll);
    delegate.set_worker_approver(provided.clone());
    let attached = delegate
        .attached_approver()
        .expect("interactive host attached its gate");
    assert!(Arc::ptr_eq(&attached, &provided));

    let resolved = super::subagent_approver(ApprovalMode::Ask, Some(attached));
    assert_eq!(
        resolved.approve(&ApprovalRequest::default()).await.unwrap(),
        ApprovalDecision::Run,
        "an ask child with a reachable human must not fall back to NonInteractive"
    );
}

#[tokio::test]
async fn test_watchdog_does_not_timeout_while_tool_is_running() {
    let tracker =
        SubagentActivityTracker::new("sub_tool_busy".to_string(), "tool".to_string(), None, None);
    let cancel = CancellationToken::new();

    // Tool starts: active_tools becomes 1
    tracker.record(SubagentActivity::ToolStarted {
        name: "long_running_tool".to_string(),
        command: "long_running_tool".to_string(),
    });

    let work = async {
        // Sleep longer than the idle timeout
        tokio::time::sleep(Duration::from_millis(80)).await;
        "success"
    };

    let result =
        await_subagent_with_inactivity_timeout(work, &tracker, Duration::from_millis(30), &cancel)
            .await;

    assert!(result.is_ok(), "active tool must prevent idle timeout");
    assert_eq!(result.unwrap(), "success");
    assert!(!cancel.is_cancelled());
}

/// A long reply is clipped for the parent but points at the log that still holds every byte.
#[test]
fn a_long_subagent_reply_is_clipped_and_points_at_the_log() {
    let log = std::path::Path::new("/tmp/luna/jobs/sub_long.log");
    let reply = format!("FINDING{}CONCLUSION", "x".repeat(100_000));

    let clipped = clip_subagent_reply(&reply, log);

    assert!(clipped.len() <= SUBAGENT_REPLY_CHARS);
    assert!(clipped.starts_with("FINDING"), "the opening survives");
    assert!(clipped.ends_with("CONCLUSION"), "the conclusion survives");
    assert!(
        clipped.contains("sub_long.log"),
        "the full report is locatable"
    );
}

/// A reply that already fits is passed through untouched — no marker, no copy.
#[test]
fn a_short_subagent_reply_is_not_rewritten() {
    let log = std::path::Path::new("/tmp/luna/jobs/sub_short.log");
    let reply = "all done";

    assert_eq!(clip_subagent_reply(reply, log), reply);
}

/// A finished child puts its output in the parent's steer notice. A summary-only notice
/// ("completed, poll if you need it") left a parent that never polled with nothing — the
/// notice is all the parent agent ever sees unless it chooses to fetch more.
#[test]
fn a_completed_subagent_notice_inlines_the_reply() {
    let status = SubagentStatus::Completed {
        reply: "a very long investigation report".to_string(),
        finished_at: Utc::now(),
    };

    let notice = subagent_steer_notice("sub_1", "explore the repo", &status, FinishNotice::Summary);

    assert!(notice.contains("sub_1"));
    assert!(notice.contains("completed"));
    assert!(
        notice.contains("a very long investigation report"),
        "the reply reaches the parent agent: {notice}"
    );
    assert!(notice.ends_with("[/SUBAGENT NOTIFICATION]"));
}

/// A failure keeps the reason, but clipped, so a stack trace cannot flood the transcript.
#[test]
fn a_failed_subagent_notice_keeps_a_short_reason() {
    let status = SubagentStatus::Failed {
        error: format!("boom\n{}", "stack ".repeat(500)),
        finished_at: Utc::now(),
    };

    let notice = subagent_steer_notice("sub_2", "build it", &status, FinishNotice::Summary);

    assert!(!notice.contains('\n'), "newlines are flattened");
    assert!(notice.starts_with("[SUBAGENT NOTIFICATION] Subagent [sub_2]"));
    assert!(notice.contains("failed: boom"));
    assert!(
        notice.chars().count() < SUBAGENT_NOTICE_ERROR_CHARS + 120,
        "the error is clipped"
    );
}

/// A very long goal does not turn the one-line notice back into a paragraph.
#[test]
fn a_long_goal_is_clipped_in_the_notice() {
    let status = SubagentStatus::Completed {
        reply: "done".to_string(),
        finished_at: Utc::now(),
    };
    let goal = "g".repeat(5_000);

    let notice = subagent_steer_notice("sub_3", &goal, &status, FinishNotice::Summary);

    assert!(notice.contains("done"), "the reply still travels: {notice}");
    assert!(notice.chars().count() < 400, "notice stays short");
}

/// Workers are read by the user rather than fed back to the parent agent, so their notice keeps
/// the report body exactly as before.
#[test]
fn a_worker_notice_keeps_the_full_report() {
    let status = SubagentStatus::Completed {
        reply: "the full worker report".to_string(),
        finished_at: Utc::now(),
    };

    let notice = subagent_steer_notice("worker_1", "review it", &status, FinishNotice::Full);

    assert!(notice.contains("[/SUBAGENT NOTIFICATION]"));
    assert!(notice.contains("the full worker report"));
}

/// The parent's live block carries a recognisable command without the child's whole argument blob.
#[test]
fn a_tool_started_event_carries_a_one_line_command_summary() {
    let summary = subagent_tool_command(
        "terminal",
        &json!({"command": "cargo test --workspace\n&& echo done", "workdir": "/repo"}),
    );
    assert_eq!(summary, "terminal · cargo test --workspace");

    let summary = subagent_tool_command("read_file", &json!({"path": "src/main.rs"}));
    assert_eq!(summary, "read_file · src/main.rs");

    let long = "x".repeat(SUBAGENT_TOOL_COMMAND_CHARS + 50);
    let summary = subagent_tool_command("shell", &json!({"command": long}));
    assert!(summary.chars().count() <= SUBAGENT_TOOL_COMMAND_CHARS + "shell · ".len());
    assert!(summary.ends_with('…'));

    let summary = subagent_tool_command("skills_list", &json!({}));
    assert_eq!(summary, "skills_list");
}

/// Spawning more than four tasks runs all of them with no concurrency cap.
#[tokio::test]
async fn spawning_more_than_four_tasks_starts_all_without_cap() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config,
    );

    let tasks: Vec<serde_json::Value> = (0..6)
        .map(|i| json!({ "goal": format!("Inspect part {i}") }))
        .collect();
    let cancel = CancellationToken::new();
    let result = delegate
        .execute("call_uncapped", &json!({ "tasks": tasks }), &cancel)
        .await
        .expect("background spawn succeeds");

    assert!(!result.is_error, "{}", result.content);
    assert!(
        result
            .content
            .contains("Dispatched in Background (6 tasks)"),
        "all 6 tasks are dispatched: {}",
        result.content
    );
    assert!(
        !result.content.contains("were not started"),
        "no tasks are dropped: {}",
        result.content
    );

    let second = delegate
        .execute(
            "call_uncapped_second",
            &json!({ "tasks": [{ "goal": "Inspect part 6" }, { "goal": "Inspect part 7" }] }),
            &cancel,
        )
        .await
        .expect("second background spawn succeeds");
    assert!(!second.is_error, "{}", second.content);
    assert!(
        second
            .content
            .contains("Dispatched in Background (2 tasks)"),
        "second batch is not capped by running tasks: {}",
        second.content
    );
    assert!(
        !second.content.contains("were not started"),
        "no tasks are dropped on follow-up spawn: {}",
        second.content
    );
}

/// A blank goal runs a child turn whose whole prompt is `GOAL: ` and shows an empty row afterwards.
#[tokio::test]
async fn an_empty_goal_is_refused_by_name() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config,
    );

    let cancel = CancellationToken::new();
    let result = delegate
        .execute(
            "call_blank_goal",
            &json!({ "tasks": [{ "goal": "fine" }, { "goal": "   " }] }),
            &cancel,
        )
        .await
        .expect("the call itself succeeds");

    assert!(result.is_error, "{}", result.content);
    assert!(result.content.contains("task 2"), "{}", result.content);
    assert!(
        result.content.contains("empty 'goal'"),
        "{}",
        result.content
    );
}

/// `wait` used to sit out the whole five-minute timeout when there was nothing to wait for.
#[tokio::test]
async fn waiting_with_no_tasks_returns_at_once() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config,
    );

    let cancel = CancellationToken::new();
    let started = std::time::Instant::now();
    let result = delegate
        .execute("call_wait_empty", &json!({ "action": "wait" }), &cancel)
        .await
        .expect("wait succeeds");
    let elapsed = started.elapsed();

    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("No subagent tasks"),
        "{}",
        result.content
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "an empty wait returns; it took {elapsed:?}"
    );
}

/// A child that finishes reasoning with no final text must not be reported as completed with
/// the placeholder as its output — the parent would read "(Completed reasoning...)" as the
/// child's whole answer and have nothing to act on.
#[tokio::test]
async fn a_reasoning_only_child_is_failed_not_completed_with_the_placeholder() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");

    let delegate = DelegateTaskTool::new(
        Arc::new(SilentProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config,
    );

    let cancel = CancellationToken::new();
    let result = delegate
        .execute(
            "call_silent",
            &json!({
                "action": "spawn",
                "background": false,
                "tasks": [{ "goal": "audit the crates" }]
            }),
            &cancel,
        )
        .await
        .expect("blocking spawn succeeds");

    assert!(
        result.content.contains("**Status:** Failed"),
        "a reasoning-only child is a failure: {}",
        result.content
    );
    assert!(
        result.content.contains("no final text"),
        "the failure says what happened: {}",
        result.content
    );
    assert!(
        !result.content.contains(crate::types::NO_TEXT_RESPONSE),
        "the placeholder is never handed back as output: {}",
        result.content
    );
}

/// Retention: non-killed children stay addressable for the registry's lifetime — this pins
/// Paused, Completed and Failed keeping every record past the cap, while only an excess of
/// *killed* finished records is pruned (and the pruned ids come back so the caller can drop
/// their ancillary maps). The old test only let Running survive; the registry sites above
/// then also remove the pruned ids' controls/wake contexts/cancels.
#[test]
fn non_killed_finished_children_are_retained_and_only_excess_killed_are_pruned() {
    let mut tasks: HashMap<String, SubagentTaskRecord> = HashMap::new();
    let start = Utc::now();
    for i in 0..(SUBAGENT_FINISHED_HISTORY + 8) {
        let id = format!("sub_{i:03}");
        let status = match i % 3 {
            0 => SubagentStatus::Paused { since: start },
            1 => SubagentStatus::Completed {
                reply: "done".to_string(),
                finished_at: start,
            },
            _ => SubagentStatus::Failed {
                error: "boom".to_string(),
                finished_at: start,
            },
        };
        tasks.insert(
            id.clone(),
            SubagentTaskRecord {
                id,
                goal: format!("task {i}"),
                context: None,
                status,
                started_at: start + chrono::Duration::milliseconds(i as i64),
                log_path: None,
                parent_session: None,
            },
        );
    }
    tasks.insert(
        "sub_running".to_string(),
        SubagentTaskRecord {
            id: "sub_running".to_string(),
            goal: "still working".to_string(),
            context: None,
            status: SubagentStatus::Running,
            started_at: start,
            log_path: None,
            parent_session: None,
        },
    );

    // No killed ids: nothing is prunable, every non-killed record stays addressable.
    let pruned = prune_finished_tasks(&mut tasks, Some(&HashSet::new()));
    assert!(
        pruned.is_empty(),
        "nothing killed, nothing pruned: {pruned:?}"
    );
    assert_eq!(tasks.len(), SUBAGENT_FINISHED_HISTORY + 9);
    assert!(
        tasks.contains_key("sub_000"),
        "oldest paused/completed/failed kept"
    );
    assert!(tasks.contains_key("sub_running"), "running child is kept");

    // Mark the finished ones killed, past the cap: only the oldest killed are pruned.
    // (`Paused` records are never prunable, so convert them to finished first —
    // the killed set below then holds SUBAGENT_FINISHED_HISTORY + 8 finished ids.)
    for record in tasks.values_mut() {
        if matches!(record.status, SubagentStatus::Paused { .. }) {
            record.status = SubagentStatus::Completed {
                reply: "done".to_string(),
                finished_at: start,
            };
        }
    }
    let killed: HashSet<String> = tasks
        .keys()
        .filter(|id| *id != "sub_running")
        .cloned()
        .collect();
    let pruned = prune_finished_tasks(&mut tasks, Some(&killed));
    assert_eq!(pruned.len(), 8, "excess killed finished pruned: {pruned:?}");
    assert!(pruned.contains(&"sub_000".to_string()));
    assert!(!tasks.contains_key("sub_000"), "oldest killed is dropped");
    assert!(
        tasks.contains_key("sub_running"),
        "running child is never pruned"
    );
    let kept_killed = tasks
        .values()
        .filter(|r| !matches!(r.status, SubagentStatus::Running))
        .count();
    assert_eq!(kept_killed, SUBAGENT_FINISHED_HISTORY);
}

/// A pruned killed id must leave nothing behind: `prune_finished_with_cleanup` removes
/// its task record *and* its controls, wake context and cancel token, while a retained
/// (non-killed) completed child keeps all three maps addressable.
#[tokio::test]
async fn pruning_a_killed_child_cleans_its_ancillary_maps() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let config = delegate_test_config(&tmp);
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config.clone(),
    );

    // More killed finished records than the cap, plus one live completed child.
    for i in 0..(SUBAGENT_FINISHED_HISTORY + 4) {
        let id = format!("sub_killed_{i:03}");
        let controls = Arc::new(SubagentControls::new());
        controls.killed.store(true, Ordering::SeqCst);
        delegate.controls.write().await.insert(id.clone(), controls);
        delegate
            .cancels
            .write()
            .await
            .insert(id.clone(), CancellationToken::new());
        delegate.wake_contexts.write().await.insert(
            id.clone(),
            SubagentWakeContext {
                slots: vec![SubagentPoolEntry {
                    client: Arc::new(EchoProvider),
                    effort: None,
                    provider_id: "mock".to_string(),
                    model: "mock".to_string(),
                }],
                config: config.clone(),
                parent_session: None,
                context: None,
                approver: None,
            },
        );
        delegate.tasks_state.write().await.insert(
            id.clone(),
            SubagentTaskRecord {
                id: id.clone(),
                goal: "seeded".to_string(),
                context: None,
                status: SubagentStatus::Completed {
                    reply: "done".to_string(),
                    finished_at: Utc::now(),
                },
                started_at: Utc::now(),
                log_path: None,
                parent_session: None,
            },
        );
    }
    {
        let id = "sub_kept".to_string();
        delegate
            .controls
            .write()
            .await
            .insert(id.clone(), Arc::new(SubagentControls::new()));
        delegate
            .cancels
            .write()
            .await
            .insert(id.clone(), CancellationToken::new());
        delegate.wake_contexts.write().await.insert(
            id.clone(),
            SubagentWakeContext {
                slots: vec![SubagentPoolEntry {
                    client: Arc::new(EchoProvider),
                    effort: None,
                    provider_id: "mock".to_string(),
                    model: "mock".to_string(),
                }],
                config: config.clone(),
                parent_session: None,
                context: None,
                approver: None,
            },
        );
        delegate.tasks_state.write().await.insert(
            id.clone(),
            SubagentTaskRecord {
                id: id.clone(),
                goal: "seeded".to_string(),
                context: None,
                status: SubagentStatus::Completed {
                    reply: "kept".to_string(),
                    finished_at: Utc::now(),
                },
                started_at: Utc::now(),
                log_path: None,
                parent_session: None,
            },
        );
    }

    delegate.prune_finished_with_cleanup().await;

    // The retained completed child is still addressable in every map.
    assert!(delegate.tasks_state.read().await.contains_key("sub_kept"));
    assert!(delegate.controls.read().await.contains_key("sub_kept"));
    assert!(delegate.wake_contexts.read().await.contains_key("sub_kept"));
    assert!(
        delegate.progress_snapshot("sub_kept").await.is_some(),
        "a retained completed child still answers a snapshot"
    );

    // Four excess killed finished records were pruned from the task table…
    let tasks = delegate.tasks_state.read().await;
    let killed_remaining = tasks
        .keys()
        .filter(|id| id.starts_with("sub_killed_"))
        .count();
    assert_eq!(killed_remaining, SUBAGENT_FINISHED_HISTORY, "{tasks:?}");
    drop(tasks);
    // …and whichever ids went are gone from the ancillary maps too.
    let remaining_killed: Vec<String> = delegate
        .tasks_state
        .read()
        .await
        .keys()
        .filter(|id| id.starts_with("sub_killed_"))
        .cloned()
        .collect();
    let pruned_ids: Vec<String> = (0..(SUBAGENT_FINISHED_HISTORY + 4))
        .map(|i| format!("sub_killed_{i:03}"))
        .filter(|id| !remaining_killed.contains(id))
        .collect();
    assert_eq!(
        pruned_ids.len(),
        4,
        "four excess killed pruned: {pruned_ids:?}"
    );
    {
        let controls = delegate.controls.read().await;
        for id in &pruned_ids {
            assert!(
                !controls.contains_key(id),
                "controls leaked for pruned {id}"
            );
        }
    }
    {
        let wake_contexts = delegate.wake_contexts.read().await;
        for id in &pruned_ids {
            assert!(
                !wake_contexts.contains_key(id),
                "wake context leaked for pruned {id}"
            );
        }
    }
    {
        let cancels = delegate.cancels.read().await;
        for id in &pruned_ids {
            assert!(!cancels.contains_key(id), "cancel leaked for pruned {id}");
        }
    }
}

/// Kill is terminal for a finished child too: `kill` on a `Completed`/`Failed` record
/// preserves the result for list/poll, flags the controls killed, drops the wake
/// context and cancel token, and every wake verb refuses afterwards.
#[tokio::test]
async fn kill_on_a_completed_child_is_terminal_and_preserves_the_record() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let config = delegate_test_config(&tmp);
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config.clone(),
    );
    let id = "sub_completed_then_killed".to_string();
    let controls = Arc::new(SubagentControls::new());
    delegate
        .controls
        .write()
        .await
        .insert(id.clone(), controls.clone());
    delegate
        .cancels
        .write()
        .await
        .insert(id.clone(), CancellationToken::new());
    delegate.wake_contexts.write().await.insert(
        id.clone(),
        SubagentWakeContext {
            slots: vec![SubagentPoolEntry {
                client: Arc::new(EchoProvider),
                effort: None,
                provider_id: "mock".to_string(),
                model: "mock".to_string(),
            }],
            config: config.clone(),
            parent_session: None,
            context: None,
            approver: None,
        },
    );
    delegate.tasks_state.write().await.insert(
        id.clone(),
        SubagentTaskRecord {
            id: id.clone(),
            goal: "finish, then kill me".to_string(),
            context: None,
            status: SubagentStatus::Completed {
                reply: "the answer".to_string(),
                finished_at: Utc::now(),
            },
            started_at: Utc::now(),
            log_path: None,
            parent_session: None,
        },
    );

    assert!(
        delegate.kill(&id).await,
        "killing a completed child succeeds"
    );
    assert!(
        controls.killed.load(Ordering::SeqCst),
        "kill flags the controls terminal"
    );
    assert!(
        !delegate.cancels.read().await.contains_key(&id),
        "the finished cancel token is dropped"
    );
    assert!(
        !delegate.wake_contexts.read().await.contains_key(&id),
        "the wake context is dropped so no talk can revive it"
    );

    // The finished record and its result survive for list/poll.
    let record = recorded_task(&delegate, &id).await;
    assert!(
        matches!(&record.status, SubagentStatus::Completed { reply, .. } if reply == "the answer"),
        "the completed result is preserved: {record:?}"
    );
    let cancel = CancellationToken::new();
    let polled = delegate
        .execute(
            "call_poll_killed_completed",
            &json!({ "action": "poll", "task_id": id }),
            &cancel,
        )
        .await
        .expect("poll succeeds");
    assert!(!polled.is_error, "{}", polled.content);
    assert!(polled.content.contains("the answer"), "{}", polled.content);

    // Every wake verb refuses a killed finished child.
    assert!(delegate.talk(&id, "hello").await.is_none(), "talk refuses");
    assert!(
        delegate.queue_message(&id, "hello").await.is_none(),
        "queue refuses"
    );
    assert!(
        delegate.steer(&id, "hello").await.is_none(),
        "steer refuses"
    );
    assert!(
        delegate.interrupt(&id, "hello").await.is_none(),
        "interrupt refuses"
    );
    assert!(delegate.resume(&id).await.is_none(), "resume refuses");
    assert!(
        delegate.resume_full(&id, Some("hello")).await.is_none(),
        "resume_full refuses"
    );
    assert!(!delegate.kill(&id).await, "a second kill is a no-op");

    let record = recorded_task(&delegate, &id).await;
    assert!(
        matches!(&record.status, SubagentStatus::Completed { .. }),
        "no refused wake flipped the preserved record: {record:?}"
    );
}

/// Wake rollback: when `spawn_wake` cannot run (here seeded with no wake context at all,
/// so `spawn_wake` returns `None`), the atomic claim must be rolled back — the record
/// returns to its prior finished status instead of a stuck `Running` ghost, and the
/// caller gets `None`.
#[tokio::test]
async fn a_failed_wake_spawn_rolls_back_to_the_prior_finished_status() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        delegate_test_config(&tmp),
    );
    let id = "sub_wake_rollback".to_string();
    let controls = Arc::new(SubagentControls::new());
    delegate.controls.write().await.insert(id.clone(), controls);
    // Deliberately no wake context: spawn_wake's first lookup misses.
    let finished_at = Utc::now();
    delegate.tasks_state.write().await.insert(
        id.clone(),
        SubagentTaskRecord {
            id: id.clone(),
            goal: "cannot wake me".to_string(),
            context: None,
            status: SubagentStatus::Completed {
                reply: "already done".to_string(),
                finished_at,
            },
            started_at: Utc::now(),
            log_path: None,
            parent_session: None,
        },
    );

    assert!(
        delegate.talk(&id, "keep going").await.is_none(),
        "a wake with no spawn context refuses"
    );
    let record = recorded_task(&delegate, &id).await;
    assert!(
        matches!(&record.status, SubagentStatus::Completed { reply, finished_at: restored }
            if reply == "already done" && restored == &finished_at),
        "the prior finished status is restored, not a Running ghost: {record:?}"
    );
}

/// `implement` no longer spawns anything: it is the planner's hand-off, and the plan it carries is
/// what the executor model applies in the same session. The tool's own result is a receipt, not
/// the work — the turn loop reads the arguments.
#[tokio::test]
async fn implement_hands_the_plan_over_without_spawning_a_child() {
    let implement = ImplementTool::new();
    assert!(
        !implement.is_mutating(),
        "a hand-off writes nothing, so it must not put a question to the human gate"
    );

    let cancel = CancellationToken::new();
    let result = implement
        .execute(
            "call_implement",
            &json!({ "plan": "Fix the parser\n- edit src/parser.rs" }),
            &cancel,
        )
        .await
        .expect("implement succeeds");

    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("plan recorded"),
        "the plan is handed over in this session: {}",
        result.content
    );
    assert!(
        !result.content.contains("executor"),
        "the receipt names no role: {}",
        result.content
    );
    assert!(
        !result.content.contains("implementer") && !result.content.contains("Subagent"),
        "no subagent runs for a hand-off: {}",
        result.content
    );
}

/// Subagent spend used to be invisible in `usage.db`; this delegate row is what the preset editor
/// counts a pool entry's runs by.
#[tokio::test]
async fn a_child_run_is_recorded_as_a_delegate_row() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.usage_db = tmp.path().join("usage.db");
    config.paths.jobs_dir = tmp.path().join("jobs");
    config.paths.todos_dir = tmp.path().join("todos");

    let outcome = TurnOutcome {
        reply: "done".to_string(),
        reasoning: None,
        tool_calls: Vec::new(),
        replayed: None,
        usage: Some(TokenUsage::estimated(30, 10)),
        duration_ms: 42,
        model_calls: 1,
        model_retries: 0,
        handoff: None,
    };

    record_subagent_usage(&config, "nvidia", "nvidia/x", "child-1", &outcome).await;

    let usage_db = config.paths.usage_db.clone();
    let ledger = UsageLedger::open(Some(usage_db)).expect("usage ledger opens");

    let totals = ledger
        .totals(&UsageFilter {
            source: Some(SOURCE_DELEGATE.to_string()),
            ..Default::default()
        })
        .await
        .expect("delegate totals");
    assert_eq!(totals.turns, 1);
    assert_eq!(totals.total_tokens, 40);

    let recent = ledger
        .recent(&UsageFilter::default(), 1)
        .await
        .expect("recent turn");
    let row = &recent[0];
    assert_eq!(row.provider, "nvidia");
    assert_eq!(row.model, "nvidia/x");
    assert_eq!(row.session_id.as_deref(), Some("child-1"));
    assert_eq!(row.source, SOURCE_DELEGATE);
    assert_eq!(row.duration_ms, 42);

    // No reported usage and no billing identity must both stay out of the ledger.
    let mut no_usage = outcome.clone();
    no_usage.usage = None;
    record_subagent_usage(&config, "nvidia", "nvidia/x", "child-2", &no_usage).await;
    record_subagent_usage(&config, "nvidia", "", "child-3", &outcome).await;

    let totals = ledger
        .totals(&UsageFilter::default())
        .await
        .expect("totals after the guards");
    assert_eq!(totals.turns, 1, "neither guard wrote a row");
}

/// A blank plan would hand the executor model no files, symbols or constraints to work from.
#[tokio::test]
async fn a_blank_plan_is_refused_with_the_plan_requirement() {
    let implement = ImplementTool::new();
    let cancel = CancellationToken::new();

    for arguments in [json!({}), json!({ "plan": "   \n\t" })] {
        let result = implement
            .execute("call_blank_plan", &arguments, &cancel)
            .await
            .expect("the call itself succeeds");
        assert!(result.is_error, "{}", result.content);
        assert!(result.content.contains("plan"), "{}", result.content);
        assert!(
            result.content.contains("files and symbols"),
            "{}",
            result.content
        );
        assert!(result.content.contains("constraints"), "{}", result.content);
    }
}

#[tokio::test]
async fn control_actions_require_a_running_task_and_live_channel() {
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        Config::default(),
    );
    // Unknown task: every control is a no-op None (drawer surfaces "not running").
    assert!(delegate.queue_message("sub_missing", "hi").await.is_none());
    assert!(delegate.steer("sub_missing", "hi").await.is_none());
    assert!(delegate.interrupt("sub_missing", "hi").await.is_none());
    assert!(delegate.pause("sub_missing").await.is_none());
    assert!(delegate.resume("sub_missing").await.is_none());
    assert!(delegate.progress_snapshot("sub_missing").await.is_none());
    assert!(
        !delegate.is_mutating_call(&json!({"action": "queue", "task_id": "x", "message": "hi"}))
            || delegate
                .is_mutating_call(&json!({"action": "queue", "task_id": "x", "message": "hi"}))
    );
}

#[tokio::test]
async fn snapshot_counts_tools_streaming_and_pending() {
    let controls = Arc::new(SubagentControls::new());
    controls.note(&SubagentActivity::ToolStarted {
        name: "terminal".to_string(),
        command: "cargo test".to_string(),
    });
    controls.note(&SubagentActivity::ToolOutput {
        name: "terminal".to_string(),
        chunk: "compiling\n".to_string(),
    });
    controls
        .steer_queue
        .lock()
        .unwrap()
        .push_back("focus tests".to_string());
    controls.note_pending();
    let snap = controls.snapshot.lock().unwrap().clone();
    assert_eq!(snap.active_tool.as_deref(), Some("terminal"));
    assert_eq!(snap.tools_started, 1);
    assert_eq!(snap.pending_messages, 1);
    assert!(snap.activity_label.is_some()); // last note wins (tool output line)
}

/// Steer, interrupt and queue are three distinct channels: steer lands in
/// `steer_queue` only (next model call, tool never cut), interrupt goes
/// through the interrupt handle only (cuts the streaming call now), and
/// queue lands in `held_queue` only (invisible until the turn finishes).
#[tokio::test]
async fn steer_interrupt_and_queue_use_separate_channels() {
    let controls = Arc::new(SubagentControls::new());
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        Config::default(),
    );
    let id = "sub_channels".to_string();
    delegate
        .controls
        .write()
        .await
        .insert(id.clone(), controls.clone());
    delegate.tasks_state.write().await.insert(
        id.clone(),
        SubagentTaskRecord {
            id: id.clone(),
            goal: "goal".to_string(),
            context: None,
            status: SubagentStatus::Running,
            started_at: Utc::now(),
            log_path: None,
            parent_session: None,
        },
    );

    // Queue: held only — steer queue and interrupt pending stay empty.
    assert_eq!(
        delegate.queue_message(&id, "after you finish").await,
        Some(SubagentControlOutcome::Queued)
    );
    assert!(
        controls.steer_queue.lock().unwrap().is_empty(),
        "queue must not enter the steer channel"
    );
    assert!(controls.interrupt.drain().is_empty());
    assert_eq!(controls.drain_held(), vec!["after you finish".to_string()]);

    // Steer: steer queue only — no interrupt pending, held untouched.
    assert_eq!(
        delegate.steer(&id, "next call").await,
        Some(SubagentControlOutcome::SteeredNow)
    );
    assert_eq!(
        controls
            .steer_queue
            .lock()
            .unwrap()
            .drain(..)
            .collect::<Vec<_>>(),
        vec!["next call".to_string()]
    );
    assert!(
        controls.interrupt.drain().is_empty(),
        "steer must not cut the call"
    );
    assert!(controls.drain_held().is_empty());

    // Interrupt with no turn streaming: Idle -> held (never steer_queue).
    assert_eq!(
        delegate.interrupt(&id, "stop now").await,
        Some(SubagentControlOutcome::Queued)
    );
    assert!(controls.steer_queue.lock().unwrap().is_empty());
    assert_eq!(controls.drain_held(), vec!["stop now".to_string()]);
}

#[tokio::test]
async fn pause_gate_releases_on_resume() {
    let controls = Arc::new(SubagentControls::new());
    controls.paused.store(true, Ordering::SeqCst);
    let c2 = controls.clone();
    let waiter = tokio::spawn(async move { c2.wait_if_paused().await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!waiter.is_finished());
    controls.paused.store(false, Ordering::SeqCst);
    controls.pause_gate.notify_waiters();
    let _ = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("resume releases the gate");
}

/// A queued message reaches the child only after its running turn finishes:
/// turn 1 must never see it, turn 2 (same session) runs with it as prompt.
#[tokio::test]
async fn queued_message_waits_for_turn_finish_then_runs() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let delegate = DelegateTaskTool::new(
        Arc::new(RecordingProvider { seen: seen.clone() }),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        delegate_test_config(&tmp),
    );
    let finished = capture_finished_records(&delegate);
    let id = spawn_one_background_child(&delegate, "call_queue_waits", "first goal").await;

    // Queue while the first turn may still be running (or just finished):
    // either way turn 1's requests must never contain the held text.
    let _ = delegate.queue_message(&id, "HELD-AFTER-FINISH").await;

    let first = wait_for_finish(&delegate, &id).await;
    assert!(
        matches!(first.status, SubagentStatus::Completed { .. }),
        "{first:?}"
    );
    // The held drain runs a second turn before the runner reports finish.
    let events = wait_for_finished_events(&finished, 1).await;
    assert_eq!(events.len(), 1, "one finish after the held follow-up turn");

    let prompts = seen.lock().unwrap().clone();
    assert!(!prompts.is_empty(), "the child saw at least one request");
    assert!(
        prompts[0].contains("first goal"),
        "turn 1 runs the goal: {prompts:?}"
    );
    assert!(
        prompts
            .iter()
            .skip(1)
            .any(|p| p.contains("HELD-AFTER-FINISH")),
        "held text arrives only in a later turn: {prompts:?}"
    );
    assert!(
        !prompts[0].contains("HELD-AFTER-FINISH"),
        "held text must not leak into turn 1: {prompts:?}"
    );
}

/// Config for the persistent-child tests below: every path a spawn writes to (jobs, todos)
/// lives under the test's temp dir.
fn delegate_test_config(tmp: &tempfile::TempDir) -> Config {
    let mut config = Config::default();
    config.paths.workspace_root = tmp.path().to_path_buf();
    config.paths.todos_dir = tmp.path().join("todos");
    config.paths.jobs_dir = tmp.path().join("jobs");
    config
}

/// Spawn one background child and return the id the spawn result names.
async fn spawn_one_background_child(
    delegate: &DelegateTaskTool,
    call_id: &str,
    goal: &str,
) -> String {
    let cancel = CancellationToken::new();
    let result = delegate
        .execute(call_id, &json!({ "tasks": [{ "goal": goal }] }), &cancel)
        .await
        .expect("background spawn succeeds");
    assert!(!result.is_error, "{}", result.content);
    result
        .content
        .split("**[")
        .nth(1)
        .and_then(|rest| rest.split("]**").next())
        .expect("the spawn result names the child id")
        .to_string()
}

/// Records of every `Finished` event, in arrival order, so a test can tell a first finish
/// from the finish of a woken turn.
fn capture_finished_records(delegate: &DelegateTaskTool) -> Arc<Mutex<Vec<SubagentTaskRecord>>> {
    let finished = Arc::new(Mutex::new(Vec::new()));
    let by_callback = finished.clone();
    delegate.set_event_notifier(Arc::new(move |event| {
        if let SubagentTaskEvent::Finished { record } = event {
            by_callback.lock().unwrap().push(record);
        }
    }));
    finished
}

/// Poll until the child is no longer running or paused, and hand back its record.
async fn wait_for_finish(delegate: &DelegateTaskTool, id: &str) -> SubagentTaskRecord {
    for _ in 0..500 {
        if let Some(record) = delegate
            .list_tasks()
            .await
            .into_iter()
            .find(|task| task.id == id)
        {
            if !matches!(
                record.status,
                SubagentStatus::Running | SubagentStatus::Paused { .. }
            ) {
                return record;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("subagent {id} did not finish");
}

/// Poll until at least `count` finishes have been reported.
async fn wait_for_finished_events(
    finished: &Arc<Mutex<Vec<SubagentTaskRecord>>>,
    count: usize,
) -> Vec<SubagentTaskRecord> {
    for _ in 0..500 {
        let seen = finished.lock().unwrap().clone();
        if seen.len() >= count {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "expected {count} finished event(s), saw {}",
        finished.lock().unwrap().len()
    );
}

/// The record as it stands right now. A wake flips the record back to `Running` before it
/// returns, so this reads the status the wake left behind.
async fn recorded_task(delegate: &DelegateTaskTool, id: &str) -> SubagentTaskRecord {
    delegate
        .list_tasks()
        .await
        .into_iter()
        .find(|task| task.id == id)
        .expect("the child is recorded")
}

/// Persistent children: finishing only drops the cancel token. A completed child keeps its
/// controls and wake context, so `talk` — and `queue`/`steer`, which wake a finished child
/// the same way — flips it back to `Running` and runs a new turn on the same session.
#[tokio::test]
async fn a_completed_child_wakes_on_talk_queue_and_steer_and_runs_again() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        delegate_test_config(&tmp),
    );
    let finished = capture_finished_records(&delegate);
    let id =
        spawn_one_background_child(&delegate, "call_wake_completed", "finish, then wake me").await;

    let first = wait_for_finish(&delegate, &id).await;
    assert!(
        matches!(first.status, SubagentStatus::Completed { .. }),
        "{first:?}"
    );
    assert_eq!(wait_for_finished_events(&finished, 1).await.len(), 1);

    for action in ["talk", "queue", "steer"] {
        let before = finished.lock().unwrap().len();
        let outcome = match action {
            "talk" => delegate.talk(&id, "keep going").await,
            "queue" => delegate.queue_message(&id, "keep going").await,
            _ => delegate.steer(&id, "keep going").await,
        };
        assert_eq!(
            outcome,
            Some(SubagentControlOutcome::ResumedWithMessage),
            "{action} wakes a completed child"
        );
        let running = recorded_task(&delegate, &id).await;
        assert!(
            matches!(running.status, SubagentStatus::Running),
            "{action} flips the child back to Running: {running:?}"
        );
        let events = wait_for_finished_events(&finished, before + 1).await;
        let last = events.last().expect("the woken turn reported its finish");
        assert!(
            matches!(last.status, SubagentStatus::Completed { .. }),
            "{action} ran a new turn to completion: {last:?}"
        );
    }
}

/// A failed child is persistent too: `resume` wakes it on the same session and the new turn
/// runs. Here the woken turn runs on the same silent provider, so it fails again — a second
/// finish with the same reason is what proves the turn actually ran rather than the old
/// record simply lingering.
#[tokio::test]
async fn a_failed_child_wakes_on_resume_and_runs_a_new_turn() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let delegate = DelegateTaskTool::new(
        Arc::new(SilentProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        delegate_test_config(&tmp),
    );
    let finished = capture_finished_records(&delegate);
    let id = spawn_one_background_child(&delegate, "call_wake_failed", "fail, then wake me").await;

    let first = wait_for_finish(&delegate, &id).await;
    assert!(
        matches!(&first.status, SubagentStatus::Failed { error, .. } if error.contains("no final text")),
        "{first:?}"
    );
    assert_eq!(wait_for_finished_events(&finished, 1).await.len(), 1);

    let outcome = delegate.resume(&id).await;
    assert_eq!(outcome, Some(SubagentControlOutcome::ResumedWithMessage));
    let running = recorded_task(&delegate, &id).await;
    assert!(
        matches!(running.status, SubagentStatus::Running),
        "resume flips the failed child back to Running: {running:?}"
    );
    let events = wait_for_finished_events(&finished, 2).await;
    let last = events.last().expect("the woken turn reported its finish");
    assert!(
        matches!(&last.status, SubagentStatus::Failed { error, .. } if error.contains("no final text")),
        "the new turn ran and failed the same way: {last:?}"
    );
}

/// `kill` is the one terminal ending: it flags the controls `killed`, and every wake verb
/// refuses a killed child even though its record also reads `Failed`. The child is seeded
/// directly into the task/control tables — a real spawn would race its finish — with a wake
/// context present, so a `None` here can only come from the killed flag.
#[tokio::test]
async fn kill_is_terminal_talk_queue_steer_and_resume_never_wake() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let config = delegate_test_config(&tmp);
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        config.clone(),
    );
    let id = "sub_killed_terminal".to_string();
    let controls = Arc::new(SubagentControls::new());
    delegate
        .controls
        .write()
        .await
        .insert(id.clone(), controls.clone());
    delegate
        .cancels
        .write()
        .await
        .insert(id.clone(), CancellationToken::new());
    delegate.wake_contexts.write().await.insert(
        id.clone(),
        SubagentWakeContext {
            slots: vec![SubagentPoolEntry {
                client: Arc::new(EchoProvider),
                effort: None,
                provider_id: "mock".to_string(),
                model: "mock".to_string(),
            }],
            config: config.clone(),
            parent_session: None,
            context: None,
            approver: None,
        },
    );
    delegate.tasks_state.write().await.insert(
        id.clone(),
        SubagentTaskRecord {
            id: id.clone(),
            goal: "never wake me".to_string(),
            context: None,
            status: SubagentStatus::Running,
            started_at: Utc::now(),
            log_path: None,
            parent_session: None,
        },
    );

    assert!(delegate.kill(&id).await, "killing a running child succeeds");
    assert!(
        controls.killed.load(Ordering::SeqCst),
        "kill flags the controls terminal"
    );

    assert!(
        delegate.talk(&id, "hello").await.is_none(),
        "talk must not wake a killed child"
    );
    assert!(
        delegate.queue_message(&id, "hello").await.is_none(),
        "queue must not wake a killed child"
    );
    assert!(
        delegate.steer(&id, "hello").await.is_none(),
        "steer must not wake a killed child"
    );
    assert!(
        delegate.resume(&id).await.is_none(),
        "resume must not wake a killed child"
    );
    assert!(
        delegate.resume_full(&id, Some("hello")).await.is_none(),
        "resume_full must not wake a killed child"
    );

    let record = recorded_task(&delegate, &id).await;
    assert!(
        matches!(&record.status, SubagentStatus::Failed { error, .. } if error.as_str() == "killed by user"),
        "no wake flipped the killed record: {record:?}"
    );
}

/// Finishing removes only the cancel token: the controls stay registered, so
/// `progress_snapshot` still answers for a completed or failed child — and a later wake has
/// the same channel to queue into. Only `kill` makes the channel terminal.
#[tokio::test]
async fn controls_survive_finish_so_snapshot_stays_some() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        delegate_test_config(&tmp),
    );

    let completed_id =
        spawn_one_background_child(&delegate, "call_snapshot_done", "finish cleanly").await;
    let done = wait_for_finish(&delegate, &completed_id).await;
    assert!(
        matches!(done.status, SubagentStatus::Completed { .. }),
        "{done:?}"
    );
    let snap = delegate
        .progress_snapshot(&completed_id)
        .await
        .expect("controls survive a completed finish");
    assert!(!snap.paused, "{snap:?}");
    let controls = delegate
        .controls
        .read()
        .await
        .get(&completed_id)
        .cloned()
        .expect("controls retained after finish");
    assert!(
        !controls.killed.load(Ordering::SeqCst),
        "a finished child is not killed"
    );

    delegate.set_provider(Arc::new(SilentProvider));
    let failed_id =
        spawn_one_background_child(&delegate, "call_snapshot_failed", "fail quietly").await;
    let failed = wait_for_finish(&delegate, &failed_id).await;
    assert!(
        matches!(failed.status, SubagentStatus::Failed { .. }),
        "{failed:?}"
    );
    assert!(
        delegate.progress_snapshot(&failed_id).await.is_some(),
        "controls survive a failed finish"
    );
    let controls = delegate
        .controls
        .read()
        .await
        .get(&failed_id)
        .cloned()
        .expect("controls retained after failure");
    assert!(
        !controls.killed.load(Ordering::SeqCst),
        "a failed child is not killed"
    );
}

/// The old blocking path removed controls on finish, so the snapshot then answered
/// `None`/“no live control channel”. Since the persistent-children change the blocking
/// path keeps them too — `spawn_blocking` inserts the controls and the join loop records
/// the finished task without removing them — so the post-return snapshot stays compatible.
/// The background-path test above does not cover this path.
#[tokio::test]
async fn a_blocking_child_keeps_its_snapshot_after_finish() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let delegate = DelegateTaskTool::new(
        Arc::new(EchoProvider),
        Arc::new(EmptyMemory),
        Arc::new(EmptyNotes),
        None,
        delegate_test_config(&tmp),
    );

    let cancel = CancellationToken::new();
    let result = delegate
        .execute(
            "call_snapshot_blocking_done",
            &json!({
                "action": "spawn",
                "background": false,
                "tasks": [{ "goal": "finish blocking, then snapshot" }]
            }),
            &cancel,
        )
        .await
        .expect("blocking spawn succeeds");
    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("**Status:** Completed"),
        "{}",
        result.content
    );

    // The blocking result names the child positionally, not by id; recover the id
    // from the finished task record the join loop stored.
    let record = delegate
        .list_tasks()
        .await
        .into_iter()
        .find(|task| matches!(task.status, SubagentStatus::Completed { .. }))
        .expect("the blocking child is recorded as completed");
    assert_eq!(record.goal, "finish blocking, then snapshot");

    let snap = delegate
        .progress_snapshot(&record.id)
        .await
        .expect("controls survive a blocking finish, so the snapshot stays Some");
    assert!(!snap.paused, "{snap:?}");

    // The `delegate_task(action: "snapshot")` surface agrees with the direct API.
    let via_tool = delegate
        .execute(
            "call_snapshot_blocking_tool",
            &json!({ "action": "snapshot", "task_id": record.id }),
            &cancel,
        )
        .await
        .expect("snapshot action succeeds");
    assert!(!via_tool.is_error, "{}", via_tool.content);
    assert!(via_tool.content.contains("paused"), "{}", via_tool.content);
}
