//! Thin `Arc<dyn …>` adapter wrappers for the delegate tool.
//!
//! The subagent pool is heterogeneous: its members may run on different providers and hold
//! different memory/notes engines than the parent session. These wrappers pair a shared engine
//! handle with the delegate-side hooks (activity notifications, idle tracking, transcript
//! logging) so one generic pool entry can drive any backend.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream::{BoxStream, StreamExt};

use crate::error::HarnessError;
use crate::traits::{MemoryEngine, ModelProvider, NotesEngine};
use crate::types::{CompletionOptions, MemoryRecord, Message, Note, StreamEvent, ToolDefinition};

use super::{SubagentActivity, SubagentActivityTracker, SubagentControls, SubagentLogger};

// `SubagentActivityTracker` and `SubagentLogger` stay private to `delegate.rs`; this child
// module reaches them through `super`, which Rust allows for ancestor-private items.

type SubagentActivityNotifier = Arc<dyn Fn(SubagentActivity) + Send + Sync>;

/// A provider that forwards every call to the child's backend while reporting streaming
/// activity, tracking liveness, and teeing the transcript into the subagent log.
#[derive(Clone)]
pub(super) struct DynProvider {
    pub(super) inner: Arc<dyn ModelProvider>,
    pub(super) activity: Option<SubagentActivityNotifier>,
    pub(super) tracker: Option<SubagentActivityTracker>,
    pub(super) logger: Option<SubagentLogger>,
    pub(super) controls: Option<Arc<SubagentControls>>,
}

#[async_trait]
impl ModelProvider for DynProvider {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }
    async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
        self.inner.fetch_models().await
    }
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<Message, HarnessError> {
        if let Some(ref c) = self.controls {
            c.wait_if_paused().await;
        }
        if let Some(ref activity) = self.activity {
            activity(SubagentActivity::ModelStreaming);
        }
        let res = self.inner.complete(messages, tools, options).await;
        if let Ok(ref msg) = res {
            if let Some(ref text) = msg.content {
                if let Some(ref l) = self.logger {
                    l.append_line(text);
                }
            }
        }
        res
    }
    async fn stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
    ) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
        if let Some(ref c) = self.controls {
            c.wait_if_paused().await;
        }
        if let Some(ref activity) = self.activity {
            activity(SubagentActivity::ModelStreaming);
        }
        let stream = self.inner.stream(messages, tools, options).await?;
        let tracker = self.tracker.clone();
        let logger = self.logger.clone();
        Ok(stream
            .map(move |event| {
                if let Ok(event) = &event {
                    if let Some(ref t) = tracker {
                        t.touch();
                    }
                    if let StreamEvent::ContentDelta(delta) = event {
                        if let Some(ref l) = logger {
                            l.append(delta);
                        }
                    }
                }
                event
            })
            .boxed())
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
        self.inner.embed(texts).await
    }
}

/// Passthrough handle to the child session's memory engine.
#[derive(Clone)]
pub(super) struct DynMemory(pub(super) Arc<dyn MemoryEngine>);

#[async_trait]
impl MemoryEngine for DynMemory {
    async fn retrieve(&self, query: &str, limit: usize) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.0.retrieve(query, limit).await
    }
    async fn retrieve_cards(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.0.retrieve_cards(query, limit).await
    }
    async fn retrieve_cards_scoped(
        &self,
        query: &str,
        project_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>, HarnessError> {
        self.0
            .retrieve_cards_scoped(query, project_filter, limit)
            .await
    }
    async fn list_projects(&self) -> Result<Vec<String>, HarnessError> {
        self.0.list_projects().await
    }
    async fn save(&self, record: &MemoryRecord) -> Result<(), HarnessError> {
        self.0.save(record).await
    }
    async fn update(&self, id: &str, updated: &MemoryRecord) -> Result<(), HarnessError> {
        self.0.update(id, updated).await
    }
    async fn forget(&self, id: &str) -> Result<(), HarnessError> {
        self.0.forget(id).await
    }
    async fn add_note_pointer(&self, note_id: &str, pointer: &str) -> Result<(), HarnessError> {
        self.0.add_note_pointer(note_id, pointer).await
    }
    async fn remove_note_pointer(&self, note_id: &str) -> Result<(), HarnessError> {
        self.0.remove_note_pointer(note_id).await
    }
    async fn get_record(&self, id: &str) -> Result<Option<MemoryRecord>, HarnessError> {
        self.0.get_record(id).await
    }
    fn format_as_system_prompt(&self, memories: &[MemoryRecord]) -> String {
        self.0.format_as_system_prompt(memories)
    }
}

/// Passthrough handle to the child session's notes engine.
#[derive(Clone)]
pub(super) struct DynNotes(pub(super) Arc<dyn NotesEngine>);

#[async_trait]
impl NotesEngine for DynNotes {
    async fn save_note(
        &self,
        title: &str,
        content: &str,
        tags: &[String],
    ) -> Result<Note, HarnessError> {
        self.0.save_note(title, content, tags).await
    }
    async fn search_notes(&self, query: &str, limit: usize) -> Result<Vec<Note>, HarnessError> {
        self.0.search_notes(query, limit).await
    }
    async fn list_notes(&self, limit: usize, offset: usize) -> Result<Vec<Note>, HarnessError> {
        self.0.list_notes(limit, offset).await
    }
    async fn read_note(&self, id: &str) -> Result<Note, HarnessError> {
        self.0.read_note(id).await
    }
    async fn update_note(
        &self,
        id: &str,
        title: Option<&str>,
        content: Option<&str>,
        tags: Option<&[String]>,
    ) -> Result<Note, HarnessError> {
        self.0.update_note(id, title, content, tags).await
    }
    async fn delete_note(&self, id: &str) -> Result<bool, HarnessError> {
        self.0.delete_note(id).await
    }
}
