//! Tool dispatch: the pre/post hooks, the human gate, and how many calls may run at once.
//!
//! One model reply can ask for eight files at once, and the loop used to read them one after
//! another — eight sequential round trips for a list of independent reads. This module keeps the
//! order the model asked in (results, observers, the failure counter and the transcript all see
//! the call order) while running *consecutive read-only* calls together.
//!
//! What may run together is deliberately narrow. A call is batched only when all of this holds:
//!
//! * the tool is read-only for **this call** — `is_mutating_call` on the arguments the gate will
//!   actually see, because `todo_list` reads on `list` and writes on `add`;
//! * no `pre_tool_use` hook denied it (a denial is an ordinary result, recorded in place);
//! * the permission rules and the mutability default answer "run" without asking anyone
//!   ([`GateVerdict::Run`]), so batching can never skip a prompt or reorder one.
//!
//! Everything else — mutating calls, hook denials, anything a rule wants a human to confirm — goes
//! through the gate one call at a time, with any pending batch flushed first so a human is never
//! shown a call out of order.

use tracing::{debug, error, warn};

use std::sync::Arc;

use super::gate::{GateOutcome, GateVerdict};
use super::{Agent, AgentEvent, TurnToolCall};
use crate::error::HarnessError;
use crate::hooks::{HookContext, HookEvent, HookVerdict};
use crate::session::estimate_tokens;
use crate::traits::*;
use crate::types::*;

/// Marker heading the synthetic user message that carries pixels read by `view_image` or
/// `view_artifact`. Transcript renderers use this to keep the attachment folded inside the
/// preceding tool turn instead of showing a fake user prompt box.
pub const TOOL_READ_IMAGE_MARKER: &str = "[image read by view_image]";
use tokio_util::sync::CancellationToken;

/// The turn-loop state a dispatched call has to touch, bundled so the serial and the batched path
/// cannot bookkeep differently.
pub(super) struct DispatchState<'a> {
    pub messages: &'a mut Vec<Message>,
    pub fold_watermark: &'a mut Option<i64>,
    pub system_text: &'a str,
    pub executed_tools: &'a mut Vec<TurnToolCall>,
    pub consecutive_failures: &'a mut usize,
    pub cancel_token: &'a CancellationToken,
    /// Pixels `view_image` produced during this round, held until every tool result is in.
    ///
    /// They cannot ride inside the tool message: the provider serializers lift images from user
    /// turns only. They are also not appended per call, because an interleaved user turn between
    /// two tool results breaks the call/answer adjacency both OpenAI and Gemini require. One user
    /// attachment after the round is the shape every route accepts.
    pub pending_images: &'a mut Vec<String>,
}

impl<P, M, N, R> Agent<P, M, N, R>
where
    P: ModelProvider + 'static,
    M: MemoryEngine + 'static,
    N: NotesEngine + 'static,
    R: ToolRegistry + 'static,
{
    /// Build the sink that turns a running tool's output into [`AgentEvent::ToolOutput`].
    ///
    /// The name is bound here, not by the tool: a tool reports text, the agent knows which call it
    /// belongs to, and the UI matches it to the activity row it is already showing.
    fn progress_sink(&self, name: &str) -> Option<ToolProgress> {
        let observer = self.observer.clone()?;
        let name = name.to_string();
        Some(Arc::new(move |chunk: &str| {
            observer(AgentEvent::ToolOutput {
                name: name.clone(),
                chunk: chunk.to_string(),
            });
        }))
    }

    /// Run every tool call the model asked for, in the order it asked for them, with consecutive
    /// read-only calls in flight together.
    pub(super) async fn dispatch_tool_calls(
        &self,
        calls: Vec<ToolCall>,
        state: &mut DispatchState<'_>,
    ) -> Result<(), HarnessError> {
        let mut batch: Vec<(ToolCall, serde_json::Value)> = Vec::new();

        for tool_call in calls {
            if state.cancel_token.is_cancelled() {
                return Err(HarnessError::Cancelled);
            }

            debug!(
                "Dispatching tool call: '{}' (call id: {})",
                tool_call.name, tool_call.id
            );

            // A tool hidden from the request can still arrive if the model saw it earlier in the
            // conversation or a provider replays a stale call. Reject it here rather than letting
            // the registry run something the user just turned off.
            if !self.config.tool_enabled(&tool_call.name) {
                let result = ToolResult::error(
                    &tool_call.id,
                    format!(
                        "tool '{}' is disabled for this session; turn it back on with a slash command",
                        tool_call.name
                    ),
                );
                self.finish_call(&tool_call, &tool_call.arguments, result, true, 0.0, state)
                    .await?;
                continue;
            }

            // Hooks run before the human gate and can only narrow the call: a denial replaces its
            // result, an argument rewrite is what the gate and the tool then see. A hook can never
            // approve what the gate would refuse, so the two cannot disagree.
            let (effective_arguments, hook_denial) = self.pre_tool_hook(&tool_call).await;
            let gated = ToolCall {
                arguments: effective_arguments.clone(),
                ..tool_call.clone()
            };

            let runnable_alone = hook_denial.is_some()
                || !self.call_is_read_only(&gated).await
                || !matches!(self.gate_verdict(&gated).await, GateVerdict::Run);

            if !runnable_alone {
                // The batch ran to its width: hand it over before taking another call, so the
                // concurrency bound is a bound on what is in flight, not on the run length.
                let max_parallel = self.config.max_parallel_tool_calls.clamp(1, 32);
                if batch.len() >= max_parallel {
                    let full = std::mem::take(&mut batch);
                    self.run_read_only_batch(full, state).await?;
                }
                batch.push((gated, effective_arguments));
                continue;
            }

            // A call the gate may put to a human waits for the read-only calls before it: results
            // are appended in call order, and a prompt that arrived out of order would be a
            // different question about a different transcript.
            let pending = std::mem::take(&mut batch);
            self.run_read_only_batch(pending, state).await?;
            self.run_gated_call(&tool_call, gated, effective_arguments, hook_denial, state)
                .await?;
        }

        let pending = std::mem::take(&mut batch);
        self.run_read_only_batch(pending, state).await
    }

    /// Whether this exact call may run beside another one.
    ///
    /// Fail closed: a registry that cannot say is not permission to run concurrently. The
    /// check is on the *call*, not the tool, so a tool with a read action and a write action is
    /// only batched for the read one.
    async fn call_is_read_only(&self, call: &ToolCall) -> bool {
        match self.registry.is_mutating_call(call).await {
            Ok(mutating) => !mutating,
            Err(error) => {
                warn!(
                    "Cannot tell whether tool '{}' mutates ({}): running it alone",
                    call.name, error
                );
                false
            }
        }
    }

    /// Run `pre_tool_use` for one call: the arguments the gate and the tool will see, and the
    /// denial when a hook refused the call.
    async fn pre_tool_hook(&self, tool_call: &ToolCall) -> (serde_json::Value, Option<String>) {
        let mut effective_arguments = tool_call.arguments.clone();
        let mut hook_denial: Option<String> = None;
        if let Some(hooks) = self.hooks.as_ref() {
            let context = HookContext {
                session_id: self.session.as_ref().map(|b| b.session_id.as_str()),
                tool: Some(tool_call.name.as_str()),
                arguments: Some(&tool_call.arguments),
                ..HookContext::default()
            };
            let hook_outcome = hooks.run(HookEvent::PreToolUse, &context).await;
            for note in &hook_outcome.notes {
                debug!(tool = %tool_call.name, "pre_tool_use hook: {}", note);
            }
            match hook_outcome.verdict {
                HookVerdict::Deny(reason) => {
                    warn!(tool = %tool_call.name, "pre_tool_use hook denied the call: {}", reason);
                    hook_denial = Some(reason);
                }
                HookVerdict::ProceedWith(arguments) => {
                    debug!(tool = %tool_call.name, "pre_tool_use hook rewrote the arguments");
                    effective_arguments = arguments;
                }
                HookVerdict::Proceed => {}
            }
        }
        (effective_arguments, hook_denial)
    }

    /// Run calls whose gate verdict is already "run": no prompt is possible, so they may share the
    /// turn. The tool bodies run together; everything downstream of them stays in call order.
    async fn run_read_only_batch(
        &self,
        batch: Vec<(ToolCall, serde_json::Value)>,
        state: &mut DispatchState<'_>,
    ) -> Result<(), HarnessError> {
        if batch.is_empty() {
            return Ok(());
        }

        let cancel = state.cancel_token.clone();
        for (call, _) in &batch {
            if let Some(ref observer) = self.observer {
                observer(AgentEvent::ToolExecuting {
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                });
            }
        }

        // Each call is timed where it runs, not where the batch started: stamping every
        // call from one shared start (reset per `ToolExecuting`) made parallel calls read ~0.0s.
        let results: Vec<(Result<ToolResult, HarnessError>, f32)> = if batch.len() == 1 {
            let (call, _) = &batch[0];
            let progress = self.progress_sink(&call.name);
            let started = std::time::Instant::now();
            let outcome = self
                .registry
                .execute_with_progress(call, &cancel, progress.as_ref())
                .await;
            vec![(outcome, started.elapsed().as_secs_f32())]
        } else {
            debug!(
                calls = batch.len(),
                "Running {} read-only tool calls together",
                batch.len()
            );
            let futures = batch.iter().map(|(call, _)| {
                let call = call.clone();
                let token = cancel.clone();
                let progress = self.progress_sink(&call.name);
                async move {
                    let started = std::time::Instant::now();
                    let outcome = self
                        .registry
                        .execute_with_progress(&call, &token, progress.as_ref())
                        .await;
                    (outcome, started.elapsed().as_secs_f32())
                }
            });
            tokio::select! {
                _ = cancel.cancelled() => return Err(HarnessError::Cancelled),
                results = futures_util::future::join_all(futures) => results,
            }
        };

        for ((tool_call, effective_arguments), (outcome, elapsed_secs)) in
            batch.into_iter().zip(results)
        {
            let execution_result = match outcome {
                Ok(res) => res,
                Err(error) => {
                    error!("Tool execution error for '{}': {}", tool_call.name, error);
                    ToolResult::error(&tool_call.id, error.to_string())
                }
            };
            self.finish_call(
                &tool_call,
                &effective_arguments,
                execution_result,
                false,
                elapsed_secs,
                state,
            )
            .await?;
        }
        Ok(())
    }

    /// One call through the human gate. This is the path a mutating call, a hook denial, or
    /// anything a permission rule wants confirmed takes — alone, in order.
    async fn run_gated_call(
        &self,
        tool_call: &ToolCall,
        gated: ToolCall,
        effective_arguments: serde_json::Value,
        hook_denial: Option<String>,
        state: &mut DispatchState<'_>,
    ) -> Result<(), HarnessError> {
        let gate_outcome = match hook_denial {
            Some(reason) => GateOutcome::Denied(format!("hook: {reason}")),
            None => self.gate_decision(&gated, state.messages).await,
        };
        let is_denial = matches!(gate_outcome, GateOutcome::Denied(_));
        // Timed from execution, not from the gate: time spent waiting on the approval
        // prompt is not time the tool ran.
        let mut elapsed_secs = 0.0f32;
        let outcome: Result<ToolResult, HarnessError> = match gate_outcome {
            GateOutcome::Denied(reason) => {
                warn!(tool = %tool_call.name, "approval denied: {}", reason);
                Ok(ToolResult::error(
                    &tool_call.id,
                    format!("approval denied: {reason}"),
                ))
            }
            GateOutcome::Run(edited) => {
                if let Some(ref observer) = self.observer {
                    observer(AgentEvent::ToolExecuting {
                        name: tool_call.name.clone(),
                        arguments: tool_call.arguments.clone(),
                    });
                }
                let call = ToolCall {
                    arguments: edited.unwrap_or_else(|| effective_arguments.clone()),
                    ..tool_call.clone()
                };
                let progress = self.progress_sink(&tool_call.name);
                let started = std::time::Instant::now();
                let outcome = self
                    .registry
                    .execute_with_progress(&call, state.cancel_token, progress.as_ref())
                    .await;
                elapsed_secs = started.elapsed().as_secs_f32();
                outcome
            }
        };

        let execution_result = match outcome {
            Ok(res) => res,
            Err(error) => {
                error!("Tool execution error for '{}': {}", tool_call.name, error);
                ToolResult::error(&tool_call.id, error.to_string())
            }
        };

        self.finish_call(
            tool_call,
            &effective_arguments,
            execution_result,
            is_denial,
            elapsed_secs,
            state,
        )
        .await
    }

    /// Put the pixels read by `view_image` into the conversation as one user attachment.
    ///
    /// A tool result is text on every route this harness speaks, so an image cannot ride inside
    /// it. A user turn carrying a whole-line data URL is the form the CLI paste path, the web
    /// composer and every provider serializer already agree on — Gemini turns it into
    /// `inlineData`, OpenAI into an `image_url` part, and Codex into `input_image`. Appending it
    /// after the round (rather than between tool results) keeps the call/answer pairing intact.
    pub(super) async fn flush_pending_images(
        &self,
        messages: &mut Vec<Message>,
        images: Vec<String>,
    ) -> Result<(), HarnessError> {
        if images.is_empty() {
            return Ok(());
        }

        debug!(
            count = images.len(),
            "Attaching tool-read images to the conversation"
        );
        let mut content = format!("{TOOL_READ_IMAGE_MARKER}\n");
        for image in images {
            content.push_str(&image);
            content.push('\n');
        }

        let message = Message::user(content);
        self.append(&message, false).await?;
        messages.push(message);
        Ok(())
    }

    /// Everything that happens to a call once its result exists: the `post_tool_use` hook, the
    /// observer, the turn's record of it, the failure guardrail, the note-pointer bridge, and the
    /// transcript append. One body for the batched and the gated path, so both report the same
    /// turn and neither can quietly skip the guards.
    async fn finish_call(
        &self,
        tool_call: &ToolCall,
        effective_arguments: &serde_json::Value,
        execution_result: ToolResult,
        is_denial: bool,
        elapsed_secs: f32,
        state: &mut DispatchState<'_>,
    ) -> Result<(), HarnessError> {
        // `post_tool_use` can replace what the model reads without changing what the tool did: a
        // redaction or truncation hook whose output was discarded would be a guardrail that
        // silently guards nothing, which is worse than no hook at all.
        let mut execution_result = execution_result;

        self.clip_tool_result(&mut execution_result);
        self.apply_post_tool_use_hook(tool_call, effective_arguments, &mut execution_result)
            .await;

        if let Some(ref observer) = self.observer {
            observer(AgentEvent::ToolExecuted {
                name: tool_call.name.clone(),
                output: execution_result.content.clone(),
                is_error: execution_result.is_error,
                elapsed_secs,
            });
        }

        state.executed_tools.push(TurnToolCall {
            name: tool_call.name.clone(),
            arguments: tool_call.arguments.clone(),
            output: execution_result.content.clone(),
            is_error: execution_result.is_error,
            denied: is_denial,
        });

        self.track_tool_failure(
            tool_call,
            is_denial,
            &execution_result,
            state.consecutive_failures,
        )?;

        // Persistent stall/pause accounting: denied calls advance the
        // approval streak the plain-reply gate reads; runs that were
        // allowed reset it. Errors that are not denials are neither.
        if let Some(controls) = &self.persistent {
            if controls.is_armed() {
                if is_denial {
                    controls.record_denial();
                } else if !execution_result.is_error {
                    controls.record_approval();
                }
            }
        }

        self.bridge_note_pointer(tool_call, &mut execution_result)
            .await;

        // The artifact registry sees the pixels and any image file the answer names
        // (`desktop_screenshot`) before the pixels move into their user attachment.
        // `view_artifact` is exempt: it only fetches a record that already exists, and
        // recording its result again would mint a duplicate under a generated label.
        if tool_call.name != "view_artifact" {
            if let Some(binding) = &self.session {
                let artifacts = crate::session::extract_tool_artifacts(
                    &binding.session_id,
                    &tool_call.name,
                    &tool_call.id,
                    effective_arguments,
                    &execution_result.content,
                    &execution_result.images,
                );
                self.record_artifacts(artifacts).await;
            }
        }

        // Pixels are moved out before the tool row is stored: the base64 belongs in one user
        // attachment, not duplicated in the tool result row and replayed as text forever.
        state.pending_images.append(&mut execution_result.images);

        // Add tool result to conversation history
        let tool_message = Message::tool(execution_result);
        self.append(&tool_message, false).await?;
        state.messages.push(tool_message);

        let rebound = self
            .try_rebind_completed_fold(state.messages, state.fold_watermark, state.system_text)
            .await;

        let current_tokens = estimate_tokens(state.messages).tokens;
        // A fold grew the live transcript from `state.messages`, which the rebind has just
        // replaced with what the store now holds. Let the gauge fall to that size during the turn
        // rather than waiting for the boundary.
        self.report_context_tokens(current_tokens, rebound);

        Ok(())
    }

    /// Never allow an unbounded tool result (from any tool, MCP, or plugin) to blow past model
    /// context limits. The middle is dropped rather than the tail: a long build log or listing is
    /// mostly repetition, while its last lines carry the outcome. Results this large are rare; the
    /// median is around 1 KB.
    fn clip_tool_result(&self, execution_result: &mut ToolResult) {
        const MAX_TOOL_RESULT_CHARS: usize = 100_000;
        const TOOL_RESULT_CLIPPED: &str =
            "\n\n[tool output clipped: middle omitted to protect the context window]\n\n";
        if execution_result.content.len() > MAX_TOOL_RESULT_CHARS {
            execution_result.content = crate::tools::clip_middle(
                &execution_result.content,
                MAX_TOOL_RESULT_CHARS,
                TOOL_RESULT_CLIPPED,
            );
        }
    }

    /// Run the `post_tool_use` hook and let its replacement text (if any) stand in for the result.
    async fn apply_post_tool_use_hook(
        &self,
        tool_call: &ToolCall,
        effective_arguments: &serde_json::Value,
        execution_result: &mut ToolResult,
    ) {
        let Some(hooks) = self.hooks.as_ref() else {
            return;
        };
        let event = if execution_result.is_error {
            HookEvent::PostToolUseFailure
        } else {
            HookEvent::PostToolUse
        };
        let context = HookContext {
            session_id: self.session.as_ref().map(|b| b.session_id.as_str()),
            tool: Some(tool_call.name.as_str()),
            arguments: Some(effective_arguments),
            message: Some(execution_result.content.as_str()),
            reason: execution_result
                .is_error
                .then_some(execution_result.content.as_str()),
        };
        let hook_outcome = hooks.run(event, &context).await;
        for note in &hook_outcome.notes {
            debug!(tool = %tool_call.name, "{} hook: {}", event.as_str(), note);
        }
        if let HookVerdict::ProceedWith(replacement) = hook_outcome.verdict {
            match crate::hooks::replacement_text(&replacement) {
                Some(text) => {
                    debug!(
                        tool = %tool_call.name,
                        "{} hook replaced the result the model sees ({} -> {} chars)",
                        event.as_str(),
                        execution_result.content.chars().count(),
                        text.chars().count()
                    );
                    execution_result.content = text;
                }
                None => warn!(
                    tool = %tool_call.name,
                    "{} hook returned a payload with no \"content\"; ignoring it",
                    event.as_str()
                ),
            }
        }
    }

    /// Track consecutive non-working calls (failure thrashing guardrail). Human/policy denials are
    /// intentional choices, not malfunctioning tool thrashing.
    fn track_tool_failure(
        &self,
        tool_call: &ToolCall,
        is_denial: bool,
        execution_result: &ToolResult,
        consecutive_failures: &mut usize,
    ) -> Result<(), HarnessError> {
        if execution_result.is_error && !is_denial {
            *consecutive_failures += 1;
            warn!(
                "Tool '{}' failed (consecutive failures: {}/{})",
                tool_call.name, consecutive_failures, self.config.max_consecutive_failures
            );

            if *consecutive_failures >= self.config.max_consecutive_failures {
                error!(
                    "Halt triggered: {} consecutive tool failures exceeded threshold",
                    consecutive_failures
                );
                return Err(HarnessError::ConsecutiveFailuresExceeded {
                    failures: *consecutive_failures,
                    last_tool: tool_call.name.clone(),
                });
            }
        } else {
            // Reset consecutive failures on successful execution
            if *consecutive_failures > 0 {
                debug!(
                    "Resetting consecutive failures counter from {} to 0",
                    consecutive_failures
                );
            }
            *consecutive_failures = 0;
        }
        Ok(())
    }

    /// Keep the memory note-pointer bridge in step with `save_note`/`update_note`/`delete_note`.
    async fn bridge_note_pointer(&self, tool_call: &ToolCall, execution_result: &mut ToolResult) {
        // If a note was saved or updated successfully, ensure memory pointer bridge is updated
        if (tool_call.name == "save_note" || tool_call.name == "update_note")
            && !execution_result.is_error
        {
            if let Ok(note) = serde_json::from_str::<Note>(&execution_result.content) {
                debug!(
                    "Registering 1-5 word note pointer: '{}' -> '{}'",
                    note.id, note.summary_pointer
                );
                if let Err(e) = self
                    .memory
                    .add_note_pointer(&note.id, &note.summary_pointer)
                    .await
                {
                    warn!("Failed to add note pointer to memory: {}", e);
                }
                // Compact the tool result stored in conversation history so the full note body
                // (already present in the assistant's tool call arguments) is not duplicated in
                // context on every subsequent turn.
                execution_result.content = serde_json::json!({
                    "status": if tool_call.name == "save_note" { "saved" } else { "updated" },
                    "id": note.id,
                    "title": note.title,
                    "summary_pointer": note.summary_pointer,
                    "tags": note.tags,
                    "content_chars": note.content.chars().count(),
                    "updated_at": note.updated_at,
                })
                .to_string();
            }
        }

        // ...and if a note was deleted, drop its pointer so memory holds no dangling reference to a
        // document that no longer exists.
        if tool_call.name == "delete_note" && !execution_result.is_error {
            if let Ok(removed) =
                serde_json::from_str::<serde_json::Value>(&execution_result.content)
            {
                let deleted = removed.get("status").and_then(|s| s.as_str()) == Some("deleted");
                if deleted {
                    if let Some(note_id) = removed.get("note_id").and_then(|n| n.as_str()) {
                        debug!("Removing note pointer for deleted note '{}'", note_id);
                        if let Err(e) = self.memory.remove_note_pointer(note_id).await {
                            warn!("Failed to remove note pointer from memory: {}", e);
                        }
                    }
                }
            }
        }
    }
}
