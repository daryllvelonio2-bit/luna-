//! The turn loop: replay, model calls with retry, tool dispatch through the gate, steering, and
//! the streaming-to-message assembly.

use futures_util::StreamExt;
use serde_json::json;
use std::sync::atomic::Ordering;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::dispatch::DispatchState;
use super::{
    retry_delay_with_jitter, Agent, AgentEvent, FoldPolicy, ReplayNotice, TurnHandoff, TurnOutcome,
    TurnToolCall,
};
use crate::error::HarnessError;
use crate::hooks::HookEvent;
use crate::session::{estimate_tokens, last_fold_seq, StoredMessage};
use crate::traits::*;
use crate::types::*;

/// What is written at the end of a reply the user's next message cut short.
///
/// It is stored, not just displayed: the next request carries the partial assistant message, and a
/// resumed transcript should say why the sentence stops where it does.
const INTERRUPTED_MARKER: &str = "\n\n[interrupted by your next message]";

/// What is written at the end of a reply a failed request cut short: a resumed transcript should
/// say why the sentence stops where it does when the connection dropped mid-answer.
const FAILED_REPLY_MARKER: &str = "\n\n[reply cut off: model request failed]";

/// How many times one model call is re-sent after a retryable failure.
///
/// Four retries, each waiting exactly 5 seconds (see `agent::retry_delay_secs`): long
/// enough for a network reset to land a retry on a fresh IP bucket on its own, bounded
/// enough that a genuinely down provider still surfaces its error quickly instead of
/// parking the turn.
const MODEL_RETRY_LIMIT: u32 = 4;

/// The retryable carrier for a free-route IP-reset resend.
///
/// The bypass toggle changed the public IP mid-call, so the same round can go out again
/// immediately on the fresh bucket. This shape is classified retryable (`is_retryable`
/// matches `"stream error"`) so `complete_with_retry` resends the identical request
/// inside the turn — no cancel, no new turn, nothing persisted or lost. It is never
/// shown to the user as an error unless it exhausts the retry budget.
fn free_reset_resend_error() -> HarnessError {
    HarnessError::ProviderError {
        provider: "opencode-free".to_string(),
        message: "stream error: free route IP changed, resending".to_string(),
    }
}

/// One model call's output, and whether a soft interrupt cut it short.
struct Streamed {
    message: Message,
    interrupted: bool,
    /// The newest usage a provider reported per step. OpenCode runs an inner loop inside one
    /// model call: its per-step usage is the context size, while `message.usage` is the call's
    /// cumulative bill. The gauge and the stored row keep this, the ledger takes the total.
    /// `None` when the provider reported no per-step usage (the message's own usage is the
    /// context then).
    context_usage: Option<TokenUsage>,
}

impl Streamed {
    fn done(message: Message) -> Self {
        Self {
            message,
            interrupted: false,
            context_usage: None,
        }
    }

    fn done_with_context(message: Message, context_usage: Option<TokenUsage>) -> Self {
        Self {
            message,
            interrupted: false,
            context_usage,
        }
    }

    /// A call stopped before it produced anything usable.
    fn cut() -> Self {
        Self {
            message: Message {
                role: Role::Assistant,
                content: None,
                reasoning: None,
                tool_calls: Vec::new(),
                tool_result: None,
                usage: None,
            },
            interrupted: true,
            context_usage: None,
        }
    }
}

/// How a streamed model call stopped.
enum StreamEnd {
    /// The stream ended on its own.
    Ended,
    /// A soft interrupt stopped it; the accumulator holds whatever arrived.
    Interrupted,
    /// The stream errored before producing anything usable; the buffered call can retry.
    Fallback,
    /// No first event arrived within the deadline (dead post-toggle send on
    /// the free route); the caller soft-cancels and resends.
    FirstEventTimeout,
    /// The turn itself was cancelled.
    Cancelled,
}

/// One model call's stream, assembled as it arrives: prose, reasoning, usage, finish reason, and
/// the tool-call fragments keyed by the index the provider assigned them.
#[derive(Default)]
struct StreamAccumulator {
    content: String,
    reasoning: String,
    /// Narration segments closed by a provider-executed tool (`ToolExecuting`). The current
    /// `content`/`reasoning` are the segment after the last such tool — the reply. The observer
    /// already took the closed segments as process text, so they must not prefix the reply.
    segments: Vec<(String, String)>,
    usage: Option<TokenUsage>,
    /// The newest per-step usage. OpenCode's cumulative `Completed` usage must not overwrite it,
    /// or the post-call gauge update jumps past the window.
    context_usage: Option<TokenUsage>,
    finish_reason: Option<String>,
    calls: Vec<(usize, ToolCall)>,
    /// Start stamps for provider-executed calls still in flight, FIFO by name, so each
    /// `ToolExecuted` reports its own elapsed instead of a shared ~0.0s.
    provider_tool_starts: Vec<(String, std::time::Instant)>,
}

impl StreamAccumulator {
    /// Fold one stream event into the accumulator, forwarding it to the observer as it arrives.
    fn apply(
        &mut self,
        observer: Option<&super::AgentObserver>,
        event: StreamEvent,
        executed_tools: &mut Vec<TurnToolCall>,
    ) {
        match event {
            StreamEvent::ReasoningDelta(text) => {
                if let Some(observer) = observer {
                    observer(AgentEvent::ReasoningDelta(text.clone()));
                }
                self.reasoning.push_str(&text);
            }
            StreamEvent::ThinkingEncrypted => {
                if let Some(observer) = observer {
                    observer(AgentEvent::ThinkingEncrypted);
                }
            }
            StreamEvent::ContentDelta(text) => {
                if let Some(observer) = observer {
                    observer(AgentEvent::ContentDelta(text.clone()));
                }
                self.content.push_str(&text);
            }
            StreamEvent::ToolExecuting { name, arguments } => {
                if let Some(observer) = observer {
                    observer(AgentEvent::ToolExecuting {
                        name: name.clone(),
                        arguments: arguments.clone(),
                    });
                }
                self.provider_tool_starts
                    .push((name.clone(), std::time::Instant::now()));
                // Close the narration segment at the tool boundary: prose after this tool is a
                // new segment, and only the final segment becomes the assembled reply.
                self.segments.push((
                    std::mem::take(&mut self.content),
                    std::mem::take(&mut self.reasoning),
                ));
                executed_tools.push(TurnToolCall {
                    name,
                    arguments,
                    output: String::new(),
                    is_error: false,
                    denied: false,
                });
            }
            StreamEvent::ToolExecuted {
                name,
                output,
                is_error,
            } => {
                // Timed per call, FIFO by name: the provider reports executing/executed as
                // separate events, and without a start stamp per call every completion
                // would read the batch's last reset (~0.0s).
                let started_idx = self
                    .provider_tool_starts
                    .iter()
                    .position(|(started_name, _)| started_name == &name);
                let elapsed_secs = started_idx
                    .map(|idx| {
                        self.provider_tool_starts
                            .remove(idx)
                            .1
                            .elapsed()
                            .as_secs_f32()
                    })
                    .unwrap_or(0.0);
                if let Some(observer) = observer {
                    observer(AgentEvent::ToolExecuted {
                        name: name.clone(),
                        output: output.clone(),
                        is_error,
                        elapsed_secs,
                    });
                }
                if let Some(call) = executed_tools
                    .iter_mut()
                    .rev()
                    .find(|c| c.name == name && c.output.is_empty())
                {
                    call.output = output;
                    call.is_error = is_error;
                } else {
                    executed_tools.push(TurnToolCall {
                        name,
                        arguments: serde_json::Value::Null,
                        output,
                        is_error,
                        denied: false,
                    });
                }
            }
            StreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
                signature,
            } => self.merge_call_delta(index, id, name, arguments_delta, signature),
            StreamEvent::Usage(token_usage) => {
                let actual_tokens = token_usage
                    .prompt_tokens
                    .saturating_add(token_usage.completion_tokens);
                self.context_usage = Some(token_usage.clone());
                self.usage = Some(token_usage);
                if let Some(observer) = observer {
                    observer(AgentEvent::ContextTokensUpdated {
                        tokens_used: actual_tokens,
                        reset: false,
                    });
                }
            }
            StreamEvent::SubagentStarted {
                id,
                goal,
                agent_session,
            } => {
                if let Some(observer) = observer {
                    observer(AgentEvent::SubagentStarted {
                        id,
                        goal,
                        agent_session,
                    });
                }
            }
            StreamEvent::SubagentProgress {
                id,
                activity,
                detail,
            } => {
                if let Some(observer) = observer {
                    observer(AgentEvent::SubagentProgress {
                        id,
                        activity,
                        detail,
                    });
                }
            }
            StreamEvent::SubagentFinished { id, ok, summary } => {
                if let Some(observer) = observer {
                    observer(AgentEvent::SubagentFinished { id, ok, summary });
                }
            }
            StreamEvent::Completed {
                usage: event_usage,
                finish_reason: event_finish,
            } => {
                if event_usage.is_some() {
                    self.usage = event_usage;
                }
                // Keep the last reason that names one: the usage frame that closes a Code Assist
                // stream carries none and must not erase `MAX_TOKENS`.
                if event_finish.is_some() {
                    self.finish_reason = event_finish;
                }
            }
        }
    }

    /// Stitch one `ToolCallDelta` onto the fragment slot its index names.
    ///
    /// If a provider omits per-call indices (reporting every call at `0`) and sends a second call
    /// whose `id` or `name` differs from the slot already at `index`, open a fresh slot rather than
    /// overwriting the name onto the previous call's arguments.
    fn merge_call_delta(
        &mut self,
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: Option<String>,
        signature: Option<String>,
    ) {
        let pos = id
            .as_deref()
            .filter(|incoming| !incoming.is_empty())
            .and_then(|incoming| self.calls.iter().position(|(_, call)| call.id == incoming))
            .or_else(|| {
                let pos = self.calls.iter().position(|(i, _)| *i == index)?;
                let existing = &self.calls[pos].1;
                let id_conflict = id
                    .as_deref()
                    .filter(|incoming| !incoming.is_empty())
                    .is_some_and(|incoming| !existing.id.is_empty() && existing.id != incoming);
                let name_conflict = name
                    .as_deref()
                    .filter(|incoming| !incoming.is_empty())
                    .is_some_and(|incoming| !existing.name.is_empty() && existing.name != incoming);
                (!id_conflict && !name_conflict).then_some(pos)
            });

        let slot = match pos {
            Some(pos) => &mut self.calls[pos].1,
            None => {
                let slot_index = if self.calls.iter().any(|(i, _)| *i == index) {
                    self.calls
                        .iter()
                        .map(|(i, _)| *i)
                        .max()
                        .map_or(0, |m| m + 1)
                        .max(index + 1)
                } else {
                    index
                };
                self.calls.push((
                    slot_index,
                    ToolCall {
                        id: String::new(),
                        name: String::new(),
                        arguments: serde_json::Value::Null,
                        signature: None,
                    },
                ));
                let last_idx = self.calls.len() - 1;
                &mut self.calls[last_idx].1
            }
        };
        if let Some(id) = id.filter(|s| !s.is_empty()) {
            slot.id = id;
        }
        if let Some(name) = name.filter(|s| !s.is_empty()) {
            slot.name = name;
        }
        if let Some(signature) = signature {
            slot.signature = Some(signature);
        }
        if let Some(fragment) = arguments_delta {
            // Arguments stream as JSON text, so each fragment is stitched onto the raw string and
            // parsed once at the end.
            let mut raw = match slot.arguments.take() {
                serde_json::Value::String(raw) => raw,
                _ => String::new(),
            };
            raw.push_str(&fragment);
            slot.arguments = serde_json::Value::String(raw);
        }
    }

    /// Finish the collected call fragments into usable calls, in the order the model issued them.
    ///
    /// A tool call whose arguments are not valid JSON was never finished by the provider — the
    /// stream was cut, or the output cap landed mid-object. It must not be run with `{}`: a
    /// truncated `read_file` then reports a misleading missing argument, and a truncated
    /// `write_file`/`patch` would apply the wrong edit. The call is failed so the turn loop's
    /// retry asks again.
    fn assemble_tool_calls(&mut self, provider: &str) -> Result<Vec<ToolCall>, HarnessError> {
        self.calls.sort_by_key(|(index, _)| *index);
        let mut incomplete: Option<(String, String)> = None;
        let tool_calls: Vec<ToolCall> = self
            .calls
            .drain(..)
            .enumerate()
            .map(|(position, (_, mut call))| {
                call.arguments = match call.arguments {
                    // An empty fragment means "no arguments". Trailing junk after a whole value is
                    // ignored rather than treated as truncation; only a value that ends early is
                    // an incomplete call. See `crate::json::parse_tool_arguments`.
                    serde_json::Value::String(raw) => {
                        match crate::json::parse_tool_arguments(&raw) {
                            Ok(value) => value,
                            Err(error) => {
                                incomplete = Some((call.name.clone(), error.to_string()));
                                json!({})
                            }
                        }
                    }
                    value => value,
                };
                if call.id.is_empty() {
                    call.id = format!("call_{}", position);
                }
                call
            })
            .collect();

        if let Some((name, error)) = incomplete {
            warn!(
                tool = %name,
                "dropping incomplete tool call: arguments were not valid JSON ({error})"
            );
            return Err(HarnessError::ProviderError {
                provider: provider.to_string(),
                message: format!(
                    "Model returned an incomplete tool call for '{name}': its arguments were not \
                     valid JSON ({error}). The call was not run."
                ),
            });
        }
        Ok(tool_calls)
    }

    /// Keep only the segment after the last provider-executed tool as the reply; if the stream
    /// ended right after a tool, fall back to the last narration segment instead of an empty reply.
    fn resolve_final_segment(&mut self) {
        if !self.content.trim().is_empty() || !self.reasoning.trim().is_empty() {
            return;
        }
        if let Some((content, reasoning)) = self
            .segments
            .iter()
            .rev()
            .find(|(content, reasoning)| !content.trim().is_empty() || !reasoning.trim().is_empty())
            .cloned()
        {
            self.content = content;
            self.reasoning = reasoning;
        }
    }

    /// The reply for a call a soft interrupt stopped: prose only, never a half-received call.
    fn into_interrupted(mut self) -> Streamed {
        self.resolve_final_segment();
        let content = crate::text::strip_dsml_artifacts(&self.content);
        let message = Message {
            role: Role::Assistant,
            content: (!content.trim().is_empty()).then_some(content),
            reasoning: (!self.reasoning.trim().is_empty()).then_some(self.reasoning),
            tool_calls: Vec::new(),
            tool_result: None,
            usage: self.usage,
        };
        Streamed {
            message,
            interrupted: true,
            context_usage: self.context_usage,
        }
    }

    /// The reply for a completed stream with at least some text or at least one tool call.
    fn into_streamed(mut self, tool_calls: Vec<ToolCall>) -> Streamed {
        self.resolve_final_segment();
        let mut reasoning = std::mem::take(&mut self.reasoning);
        if reasoning.is_empty() {
            for (open_tag, close_tag) in &[("<think>", "</think>"), ("<thought>", "</thought>")] {
                if let Some(start) = self.content.find(open_tag) {
                    if let Some(end) = self.content.find(close_tag) {
                        let think_text =
                            self.content[start + open_tag.len()..end].trim().to_string();
                        let rest = format!(
                            "{}{}",
                            &self.content[..start],
                            &self.content[end + close_tag.len()..]
                        )
                        .trim()
                        .to_string();
                        if !think_text.is_empty() {
                            reasoning = think_text;
                        }
                        self.content = rest;
                        break;
                    }
                }
            }
        }

        // A gateway can echo DeepSeek's DSML scaffolding into the text channel *next to* a perfectly
        // good tool call. That is protocol noise rather than the model speaking, so it must not be
        // stored: otherwise a resumed session replays pages of `…DSML… calls>` that never showed
        // up during the live turn.
        let content = crate::text::strip_dsml_artifacts(&self.content);

        let mut response = Message::assistant(content);
        if response.content.as_deref().unwrap_or("").trim().is_empty() {
            // Nothing but scaffolding (or nothing at all): the turn has no text, only calls.
            response.content = None;
        }
        response.reasoning = if reasoning.is_empty() {
            None
        } else {
            Some(reasoning)
        };
        response.tool_calls = tool_calls;
        response.usage = self.usage;
        Streamed::done_with_context(response, self.context_usage)
    }
}

/// Whether a finish reason means the model ran out of output budget rather than finished.
///
/// Gemini spells it `max_tokens` and the OpenAI-compatible routes spell it `length`. Either way
/// the answer was cut off, not withheld, and the same request with the same cap hits it again.
fn is_output_limit(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| {
        reason.eq_ignore_ascii_case("max_tokens") || reason.eq_ignore_ascii_case("length")
    })
}

/// The turn-loop error for a model that answered with nothing at all.
fn empty_answer_error(provider: &str) -> HarnessError {
    HarnessError::ProviderError {
        provider: provider.to_string(),
        message: "Model returned an empty response. The model may be overloaded or unavailable."
            .to_string(),
    }
}

/// The hand-off a round asked for, if any.
///
/// Both hand-offs are read from the call's *arguments*, not from its result: the result is already
/// a transcript row the next model reads, while who runs next is the loop's decision. `implement`
/// is only a hand-off when it carries a plan — a blank one is refused by the tool itself and would
/// otherwise move control for nothing.
fn handoff_from_tool_calls(calls: &[ToolCall]) -> Option<TurnHandoff> {
    calls.iter().find_map(|call| match call.name.as_str() {
        "implement" => {
            let plan = call
                .arguments
                .get("plan")
                .and_then(|plan| plan.as_str())
                .unwrap_or_default()
                .trim();
            (!plan.is_empty()).then(|| TurnHandoff::Executor {
                plan: plan.to_string(),
            })
        }
        // Anything short of an explicit "done" is friction, which sends the turn back to the
        // planner for a repaired plan instead of a wrap-up.
        "hand_back" => Some(TurnHandoff::Planner {
            report: call
                .arguments
                .get("report")
                .and_then(|report| report.as_str())
                .unwrap_or_default()
                .to_string(),
            done: call
                .arguments
                .get("done")
                .and_then(|done| done.as_bool())
                .unwrap_or(false),
        }),
        _ => None,
    })
}

/// The hand-off a round actually earned: the call must also have executed cleanly.
///
/// A banned or denied hand-off tool returns an error result, and honouring its arguments anyway
/// would move control on a plan nobody accepted — an executor phase that emits `implement`
/// would hand off to itself forever. Only a call whose executed record for this round is
/// neither an error nor a denial counts.
fn successful_handoff(calls: &[ToolCall], executed: &[TurnToolCall]) -> Option<TurnHandoff> {
    calls.iter().find_map(|call| {
        let candidate = handoff_from_tool_calls(std::slice::from_ref(call))?;
        executed
            .iter()
            .any(|done| {
                done.name == call.name
                    && done.arguments == call.arguments
                    && !done.is_error
                    && !done.denied
            })
            .then_some(candidate)
    })
}

/// What replaying the session produced for the first request of a turn.
struct OpenedTurn {
    system_text: String,
    active_memories: Option<String>,
    history: Vec<StoredMessage>,
    messages: Vec<Message>,
    replay_notice: Option<ReplayNotice>,
    /// The user prompt this turn answers. For `/continue` this is the last
    /// user message already stored in the session, never a newly written row.
    user_message: Message,
    /// Whether the replay trim dropped rows to fit the model's replay budget.
    /// The turn-open gauge resets on the trimmed vector so it never holds the
    /// untrimmed high-water mark.
    trimmed: bool,
}

/// How a turn gets its opening prompt.
#[derive(Clone, Copy)]
enum TurnInput<'a> {
    /// A fresh user prompt: appended to the store at turn open, as before.
    Prompt(&'a str),
    /// `/continue`: wake the agent on the transcript already stored. Nothing
    /// new is written as a user row, and no prompt-submit hook fires.
    Continue,
}

/// The transcript and tallies a turn's loop carries from round to round.
struct TurnState {
    messages: Vec<Message>,
    user_message: Message,
    user_appended: bool,
    executed_tools: Vec<TurnToolCall>,
    consecutive_failures: usize,
    last_reasoning: Option<String>,
    /// A turn can be several model calls (tool loop, retries); the ledger wants the turn's total,
    /// so every reported usage is folded in here rather than kept per call.
    turn_usage: Option<TokenUsage>,
    /// Completed model calls (rounds that produced a response) so far in this turn.
    model_calls: u32,
    /// Resends after retryable model-call failures so far in this turn.
    /// Provider-internal transport retries below this loop are not counted.
    model_retries: u32,
    loop_rounds: usize,
    doom_loop: super::doom_loop::DoomLoopDetector,
    /// The newest fold this turn starts from. A fold that lands while the turn runs rewrites the
    /// stored transcript, and the checks use this to tell "still over the bar" from "over the bar
    /// a fold has already answered".
    fold_watermark: Option<i64>,
    fold_policy: FoldPolicy,
    /// Set when this turn's tools asked to hand control to the other model. The loop stops after
    /// that round instead of calling the same model again.
    handoff: Option<TurnHandoff>,
}

/// One model call's reply and how much of `executed_tools` that call is responsible for.
struct ModelCall {
    response: Message,
    interrupted: bool,
    context_usage: Option<TokenUsage>,
    tools_before_call: usize,
}

/// Everything a turn needs once its opening work is done.
struct TurnSetup<'a> {
    system_text: String,
    active_memories: Option<String>,
    state: TurnState,
    fold_spawned_at_start: bool,
    turn_started: std::time::Instant,
    replay_notice: Option<ReplayNotice>,
    tools: Vec<ToolDefinition>,
    /// Closes the turn's checkpoint however the turn ends.
    checkpoint: super::CheckpointGuard<'a>,
}

impl<P, M, N, R> Agent<P, M, N, R>
where
    P: ModelProvider + 'static,
    M: MemoryEngine + 'static,
    N: NotesEngine + 'static,
    R: ToolRegistry + 'static,
{
    /// The turn's reply only. Kept for callers with no console to report to (the voice pipeline);
    /// [`Agent::run_turn`] is the same run with the compaction and replay facts attached.
    pub async fn run_task(
        &self,
        user_input: &str,
        cancel_token: CancellationToken,
    ) -> Result<String, HarnessError> {
        self.run_turn(user_input, cancel_token)
            .await
            .map(|outcome| outcome.reply)
    }

    /// Run one turn: replay the session, bound the context, call the model until it stops asking
    /// for tools, and append everything to the session store as it happens.
    pub async fn run_turn(
        &self,
        user_input: &str,
        cancel_token: CancellationToken,
    ) -> Result<TurnOutcome, HarnessError> {
        self.run_turn_with_input(TurnInput::Prompt(user_input), cancel_token)
            .await
    }

    /// Continue the session's last exchange without sending anything new.
    ///
    /// This is the turn a user asks for after stopping (or losing) a turn
    /// mid-work: replay the stored transcript exactly as the next normal turn
    /// would see it, then let the model pick up from its last turn. No new
    /// user row is written — the request's tail is whatever the session
    /// already ends with — and no prompt-submit hook fires, because there is
    /// no new prompt. An empty session has nothing to continue and errors
    /// instead of calling the model on an empty conversation.
    pub async fn continue_turn(
        &self,
        cancel_token: CancellationToken,
    ) -> Result<TurnOutcome, HarnessError> {
        self.run_turn_with_input(TurnInput::Continue, cancel_token)
            .await
    }

    async fn run_turn_with_input(
        &self,
        input: TurnInput<'_>,
        cancel_token: CancellationToken,
    ) -> Result<TurnOutcome, HarnessError> {
        // Tool calls carry no session argument, so the turn's session rides in a task-local: a
        // background job started here belongs to this session and must be reported to it, not
        // to whichever session the user happens to be looking at when the job stops. The
        // observer rides along so a tool can speak to the user mid-turn (persistent
        // `send_message`), and the persistent controls so such a tool can tell whether a
        // Work run is armed for this turn.
        match self.session.as_ref() {
            Some(binding) => {
                crate::session_context::scope_with_channels(
                    binding.session_id.clone(),
                    Some(self.steer_queue.clone()),
                    self.observer.clone(),
                    self.persistent.clone(),
                    self.run_turn_inner(input, cancel_token),
                )
                .await
            }
            None => self.run_turn_inner(input, cancel_token).await,
        }
    }

    /// The turn itself, run under the session scope [`Agent::run_turn`] sets.
    async fn run_turn_inner(
        &self,
        input: TurnInput<'_>,
        cancel_token: CancellationToken,
    ) -> Result<TurnOutcome, HarnessError> {
        self.completed_fold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.fold_disabled_this_turn.store(false, Ordering::SeqCst);
        let _reaper_guard = super::FoldReaperGuard(&self.completed_fold);
        // From here until the guard drops, a message can reach the turn without taking the agent
        // lock. Set before the first `await` so a message typed into a just-started turn is
        // queued for it rather than reported as idle.
        let _interrupt_guard = self.interrupt.begin_turn();
        // 1. Replay, bound the context, open the checkpoint and collect the turn's tools.
        let setup = self.begin_turn(input).await?;
        let system_text = setup.system_text;
        let active_memories = setup.active_memories;
        let mut state = setup.state;
        let fold_spawned_at_start = setup.fold_spawned_at_start;
        let turn_started = setup.turn_started;
        let replay_notice = setup.replay_notice;
        let tools = setup.tools;
        let _checkpoint_guard = setup.checkpoint;

        // Unbounded task loop: runs as long as productive progress is made
        loop {
            if let Some(outcome) = self
                .run_round(
                    &mut state,
                    &tools,
                    &system_text,
                    active_memories.as_deref(),
                    fold_spawned_at_start,
                    turn_started,
                    &replay_notice,
                    &cancel_token,
                )
                .await?
            {
                return Ok(outcome);
            }
        }
    }

    /// The turn's opening: replay the session, bound the context, open the checkpoint, and collect
    /// the tools the first request may send.
    ///
    /// The fold is started here and waited for by nobody: this turn runs on the transcript it has,
    /// and the folded transcript is what the next turn replays. The fold is a bound on the *next*
    /// request, so making the user wait out a summariser before their own prompt is even sent buys
    /// nothing. `fold_policy` is the only place the bar is decided (the auto-compact settings when
    /// they are on, else `compact_at_tokens`), and `run_fold` is the only place a fold is written —
    /// a fold that marked rows without writing a summary would replace the turns it removed with
    /// nothing, which reads as the agent losing the conversation.
    async fn begin_turn(&self, input: TurnInput<'_>) -> Result<TurnSetup<'_>, HarnessError> {
        let opened = self.open_turn(input).await?;
        let system_text = opened.system_text;
        let active_memories = opened.active_memories;
        let history = opened.history;
        let replay_notice = opened.replay_notice;
        let mut messages = opened.messages;
        let user_message = opened.user_message;
        let trimmed = opened.trimmed;

        // A fresh prompt is persisted before anything else in the turn can fail: a turn that dies
        // on it (dropped connection, exhausted retries) must still leave the prompt in the store,
        // or a resumed session replays a transcript missing the latest chat. A continued turn
        // (`/continue`) has no new prompt to write — its last user row is already stored.
        if matches!(input, TurnInput::Prompt(_)) {
            self.append(&user_message, false).await?;
            if let Some(content) = user_message.content.as_deref() {
                self.record_user_artifacts(content).await;
            }
        }

        // Publish the size of the vector this turn will actually send. Without this the gauge
        // held its pre-trim high-water mark until the first model call reported back — reading
        // as hundreds of thousands of tokens the model was never shown. A trim rebuilds the
        // vector wholesale, so it resets; an untrimmed replay only seeds the gauge.
        let opening_tokens = estimate_tokens(&messages).tokens;
        self.report_context_tokens(opening_tokens, trimmed);

        let fold_policy = self.fold_policy();
        // The newest fold this turn starts from. A fold that lands while the turn runs rewrites the
        // stored transcript, and the checks use this to tell "still over the bar" from "over the
        // bar a fold has already answered".
        let mut fold_watermark = last_fold_seq(&history);
        let fold_spawned_at_start = self
            .begin_fold(
                &mut messages,
                &history,
                &system_text,
                fold_policy,
                &mut fold_watermark,
            )
            .await;

        // Open this turn's file snapshot after the fold: every return path closes it, including
        // the error ones, so a later turn cannot silently capture into the wrong checkpoint.
        let checkpoint = self.begin_checkpoint_guard(user_message.content.as_deref());

        // Already appended to the store at turn start, above.
        // A turn can be several model calls (tool loop, retries); the ledger wants the turn's
        // total, so every reported usage is folded in later rather than kept per call.
        let turn_started = std::time::Instant::now();
        // A model that cannot call tools is not sent their schemas: every provider that accepts a
        // `tools` array for a model without tool use charges for the tokens, and some reject the
        // request outright.
        let tools = self.turn_tools(&messages).await?;

        debug!(
            "Starting agent task loop for query: '{}'",
            user_message.content.as_deref().unwrap_or("")
        );

        Ok(TurnSetup {
            system_text,
            active_memories,
            state: TurnState {
                messages,
                user_message,
                user_appended: true,
                executed_tools: Vec::new(),
                consecutive_failures: 0,
                last_reasoning: None,
                turn_usage: None,
                model_calls: 0,
                model_retries: 0,
                loop_rounds: 0,
                doom_loop: super::doom_loop::DoomLoopDetector::default(),
                fold_watermark,
                fold_policy,
                handoff: None,
            },
            fold_spawned_at_start,
            turn_started,
            replay_notice,
            tools,
            checkpoint,
        })
    }

    /// One pass of the task loop: adopt a landed fold, re-ask the model, and either act on its tool
    /// calls or conclude the turn. `Ok(None)` means the loop goes round again.
    #[allow(clippy::too_many_arguments)]
    async fn run_round(
        &self,
        state: &mut TurnState,
        tools: &[ToolDefinition],
        system_text: &str,
        active_memories: Option<&str>,
        fold_spawned_at_start: bool,
        turn_started: std::time::Instant,
        replay_notice: &Option<ReplayNotice>,
        cancel_token: &CancellationToken,
    ) -> Result<Option<TurnOutcome>, HarnessError> {
        if cancel_token.is_cancelled() {
            warn!("Task loop cancelled cooperatively");
            return Err(HarnessError::Cancelled);
        }

        // A message that arrived while the previous batch of tools was running is taken here,
        // after the tools have finished and before the model is asked again. This is the one place
        // that deliberately waits: killing a tool the user did not ask to cancel would lose work,
        // and the next model call is the first moment the message can be used.
        self.deliver_queued_interrupts(state).await?;

        let rebound = if state.loop_rounds > 0 {
            self.try_rebind_completed_fold(
                &mut state.messages,
                &mut state.fold_watermark,
                system_text,
            )
            .await
        } else {
            false
        };

        let current_tokens = estimate_tokens(&state.messages).tokens;
        // A fold that landed while this turn ran has just been adopted: the messages below are the
        // folded transcript, so the smaller figure is a measurement of what will be sent, not a
        // stale report the turn will contradict. Without the reset the gauge held its pre-fold
        // high-water mark until the turn boundary, which read as "compaction did nothing".
        self.report_context_tokens(current_tokens, rebound);

        self.fold_if_over_threshold(state, system_text, current_tokens)
            .await;

        let refreshed_tools = if state.loop_rounds > 0 {
            Some(self.turn_tools(&state.messages).await?)
        } else {
            None
        };
        let active_tools = refreshed_tools.as_deref().unwrap_or(tools);

        debug!(
            "Invoking model completion with {} messages and {} tools",
            state.messages.len(),
            active_tools.len()
        );
        let options = CompletionOptions {
            reasoning_effort: self.reasoning_effort,
            session_turn: self.session.is_some(),
            turn_session_id: self.session.as_ref().map(|b| b.session_id.clone()),
            active_memories: active_memories.map(str::to_string),
            ..Default::default()
        };

        // Retrying on transient / overloaded errors with backoff
        let call = self
            .complete_with_retry(state, active_tools, &options, cancel_token)
            .await?;
        let ModelCall {
            mut response,
            interrupted,
            context_usage,
            tools_before_call,
        } = call;

        // A rebound replaced `messages` with the folded transcript and dropped the usage of the
        // prompt that was sent before the fold, so the gauge takes the honest size of what the turn
        // will send next instead of holding the pre-fold high-water mark.
        self.settle_model_call(
            state,
            &mut response,
            context_usage,
            tools_before_call,
            system_text,
        )
        .await?;

        if interrupted {
            // A hard cancel that landed alongside the soft interrupt wins:
            // leave the message in the interrupt channel for the caller to
            // requeue as the next turn instead of consuming it into this
            // (about-to-die) turn, where no model call would ever act on it.
            // The loop-top check turns this into `Err(Cancelled)` next round.
            if !cancel_token.is_cancelled() {
                self.deliver_interrupted_reply(state, response).await?;
            }
            return Ok(None);
        }

        if let Some(ref r) = response.reasoning {
            state.last_reasoning = Some(r.clone());
        }

        // If no tools requested, assistant concluded task
        if response.tool_calls.is_empty() {
            return self
                .conclude_turn(
                    state,
                    &response,
                    fold_spawned_at_start,
                    turn_started,
                    replay_notice.clone(),
                    cancel_token,
                    tools_before_call,
                )
                .await;
        }

        self.dispatch_round_tools(state, response, system_text, cancel_token)
            .await?;
        // A plan handed to the executor, or an execution handed back for review, ends this turn:
        // the caller continues the same session on the other model rather than calling this one
        // again. Nothing else in the round is retried or re-asked.
        if state.handoff.is_some() {
            return Ok(Some(self.handoff_outcome(
                state,
                turn_started,
                replay_notice,
            )));
        }
        Ok(None)
    }

    /// The outcome of a turn that ended by handing control to the other model.
    ///
    /// No reply is written and no `Stop` hook fires: the other model's turn is the answer, and the
    /// transcript already holds the assistant row that asked for the hand-off together with its
    /// tool result, so the session still reads as one continuous conversation.
    fn handoff_outcome(
        &self,
        state: &TurnState,
        turn_started: std::time::Instant,
        replay_notice: &Option<ReplayNotice>,
    ) -> TurnOutcome {
        TurnOutcome {
            reply: String::new(),
            reasoning: state.last_reasoning.clone(),
            tool_calls: state.executed_tools.clone(),
            replayed: replay_notice.clone(),
            usage: state.turn_usage.clone(),
            duration_ms: turn_started.elapsed().as_millis() as u64,
            model_calls: state.model_calls,
            model_retries: state.model_retries,
            handoff: state.handoff.clone(),
        }
    }

    /// Append an assistant row that asked for tools, run them through the gate, then take any
    /// steering queued while they ran.
    async fn dispatch_round_tools(
        &self,
        state: &mut TurnState,
        response: Message,
        system_text: &str,
        cancel_token: &CancellationToken,
    ) -> Result<(), HarnessError> {
        self.ensure_user_prompt(
            &mut state.messages,
            &state.user_message,
            &mut state.user_appended,
        )
        .await?;

        // Append assistant response with tool calls to conversation history
        self.append(&response, false).await?;
        state.messages.push(response.clone());

        // Execute each requested tool call, in the order the model asked for them: consecutive
        // read-only calls run together, and anything the human gate may touch stays serial (see
        // `dispatch.rs` for what that costs and why the boundary is where it is).
        //
        // The hand-off is read from the arguments, but only honoured once the round has run:
        // `implement` and `hand_back` change who is in control, so the round that earned one
        // is the turn's last, while a banned or denied call moves nothing.
        let executed_before = state.executed_tools.len();
        let round_calls = response.tool_calls.clone();
        let mut pending_images = Vec::new();
        {
            let mut dispatch_state = DispatchState {
                messages: &mut state.messages,
                fold_watermark: &mut state.fold_watermark,
                system_text,
                executed_tools: &mut state.executed_tools,
                consecutive_failures: &mut state.consecutive_failures,
                cancel_token,
                pending_images: &mut pending_images,
            };
            self.dispatch_tool_calls(response.tool_calls, &mut dispatch_state)
                .await?;
        }
        self.flush_pending_images(&mut state.messages, pending_images)
            .await?;

        // The round ran to completion first, so the tool results — including the implementer's
        // acknowledgement — are in the transcript before control moves.
        if state.handoff.is_none() {
            state.handoff =
                successful_handoff(&round_calls, &state.executed_tools[executed_before..]);
        }

        // Progress-based doom-loop guard: catch repeated identical calls + outputs
        // across the sliding window before they burn the context window.
        if state.handoff.is_none() {
            match state
                .doom_loop
                .observe_round(&state.executed_tools[executed_before..])
            {
                super::doom_loop::LoopVerdict::Ok => {}
                super::doom_loop::LoopVerdict::Nudge(calls) => {
                    warn!(calls = %calls, "Doom-loop Strike 1: injecting system nudge");
                    let nudge = Message::system(format!(
                        "[doom-loop warning] You already ran {calls} with the same output. \
                         Change approach, edit, or report what is blocking you."
                    ));
                    self.append(&nudge, false).await?;
                    state.messages.push(nudge);
                }
                super::doom_loop::LoopVerdict::Stop { repeats, calls } => {
                    warn!(repeats, calls = %calls, "Doom-loop Strike 2: halting turn");
                    return Err(HarnessError::DoomLoopDetected { repeats, calls });
                }
            }
        }

        // Check for mid-turn steering queued while tools were executing —
        // unless the hard cancel already landed (the batch was cut short).
        // Consuming the steer now would append it to a turn that dies at the
        // loop-top check before any model call reads it, and announcing
        // "delivered" for a message nobody acts on is exactly the lost
        // redirect users report. Left queued, the caller's turn-end drain
        // requeues it as the next turn's prompt.
        if !cancel_token.is_cancelled() {
            self.deliver_pending_steers(state).await?;
        }
        state.loop_rounds = state.loop_rounds.saturating_add(1);
        Ok(())
    }

    /// Replay the session's recent transcript and assemble the first request's vector.
    ///
    /// 1. Replay the session's recent transcript, bounded by `session.resume_max_messages`. Size
    ///    reports a fold has retired are dropped here: they measure a prompt that is no longer
    ///    sent, and every estimate taken from this vector — the gauge, the compaction threshold —
    ///    would otherwise be the size of the folded transcript.
    ///
    /// 1.5 Hooks see the prompt before the model does; a refusal ends the turn unspent.
    /// A continued turn (`/continue`) skips both the new user row and the
    /// prompt-submit hook: the request is the stored transcript as-is, and
    /// its last user message (already in the store) stands in as the turn's
    /// prompt for the loop's bookkeeping.
    async fn open_turn(&self, input: TurnInput<'_>) -> Result<OpenedTurn, HarnessError> {
        let memory_query = match input {
            TurnInput::Prompt(text) => text.to_string(),
            TurnInput::Continue => String::new(),
        };
        let (system_text, active_memories) =
            self.system_prompt_with_memories(&memory_query).await?;
        let (history, replay_notice) = self.load_history().await?;
        let mut messages = Vec::with_capacity(history.len() + 3);
        messages.push(Message::system(system_text.clone()));
        // The trim is measured against the sendable vector (what will be sent), not the raw
        // history: elisions inside `sendable_messages` already shrink it, and only a further
        // drop counts as a trim for the gauge reset.
        let sendable = crate::session::sendable_messages(&history);
        let before = sendable.len();
        let replayed = match crate::agent::replay_token_budget(self.config.context_window) {
            Some(budget) => crate::session::trim_messages_to_tokens(sendable, budget),
            None => sendable,
        };
        let trimmed = replayed.len() < before;
        messages.extend(replayed);
        let user_message = match input {
            TurnInput::Prompt(text) => {
                messages.push(Message::user(text));
                self.emit_hook_event(HookEvent::UserPromptSubmit, Some(text))
                    .await?;
                Message::user(text)
            }
            TurnInput::Continue => {
                let last_user = history
                    .iter()
                    .rev()
                    .find(|stored| stored.message.role == Role::User)
                    .map(|stored| stored.message.clone())
                    .ok_or_else(|| {
                        HarnessError::SessionError(
                            "nothing to continue: this session has no user message yet".to_string(),
                        )
                    })?;
                if messages.len() <= 1 {
                    return Err(HarnessError::SessionError(
                        "nothing to continue: this session has no history yet".to_string(),
                    ));
                }
                last_user
            }
        };
        Ok(OpenedTurn {
            system_text,
            active_memories,
            history,
            messages,
            replay_notice,
            user_message,
            trimmed,
        })
    }

    /// Bound the context before the first request: preflight fold at the hard ceiling, otherwise
    /// start the ordinary background fold. Returns whether a fold was spawned at turn start.
    ///
    /// Past the hard ceiling the request may be refused, so the fold is not left behind: wait for
    /// it and continue on the bounded vector. Below it the ordinary background path runs.
    async fn begin_fold(
        &self,
        messages: &mut Vec<Message>,
        history: &[StoredMessage],
        system_text: &str,
        fold_policy: FoldPolicy,
        fold_watermark: &mut Option<i64>,
    ) -> bool {
        let preflight_folded = self
            .preflight_fold_if_needed(messages, history, system_text, fold_policy, fold_watermark)
            .await;
        if preflight_folded {
            false
        } else {
            self.spawn_fold_if_needed(messages, history, fold_policy)
        }
    }

    /// Open this turn's file snapshot. Every return path closes it, including the error ones, so a
    /// later turn cannot silently capture into the wrong checkpoint.
    fn begin_checkpoint_guard(&self, user_input: Option<&str>) -> super::CheckpointGuard<'_> {
        if let Some(controller) = self.checkpoints.as_ref() {
            controller.begin(
                self.session
                    .as_ref()
                    .map(|binding| binding.session_id.as_str())
                    .unwrap_or("unbound"),
                user_input,
            );
        }
        super::CheckpointGuard {
            controller: self.checkpoints.as_deref(),
        }
    }

    /// Whether `skill_name` is pinned, invoked via `/<skill>`, or loaded via `skill_view` in `messages`.
    fn is_skill_activated(&self, skill_name: &str, messages: &[Message]) -> bool {
        is_skill_activated_for(&self.config, skill_name, messages)
    }

    /// The tools this turn may send: the registry surface minus the runtime toggles and
    /// unactivated skill tools, and none at all for a model that cannot call tools.
    ///
    /// Every provider that accepts a `tools` array for a model without tool use charges for the
    /// tokens, and some reject the request outright. The capability is resolved from the
    /// provider's own model, so this is the model the loop is about to ask.
    async fn turn_tools(&self, messages: &[Message]) -> Result<Vec<ToolDefinition>, HarnessError> {
        let capabilities = self.provider.capabilities();
        let mut tools = self.registry.list_tools().await?;
        // Runtime feature toggles (`/memory off`, `/notes off`, `/skills off`, `/mcp off`) and
        // on-demand skill gates remove unactivated tools from the request entirely.
        tools.retain(|tool| {
            if !self.config.tool_enabled(&tool.name) {
                return false;
            }
            let required = crate::agent::AgentConfig::required_skills_for_tool(&tool.name);
            required.is_empty()
                || required
                    .iter()
                    .any(|skill| self.is_skill_activated(skill, messages))
        });
        // Persistent tools are advertised only while a Work run is armed on
        // this agent: `send_message` is meaningless in an ordinary turn (the
        // reply ends it), and `sleep` — registered only when enabled in
        // tools config — would otherwise advertise a way to stall a normal
        // turn indefinitely. Persistent mode is their intended use.
        let persistent_armed = self
            .persistent
            .as_ref()
            .is_some_and(|controls| controls.is_armed());
        tools.retain(|tool| match tool.name.as_str() {
            crate::tools::SEND_MESSAGE_TOOL | "sleep" => persistent_armed,
            _ => true,
        });
        // Images are always offered: a model that cannot read one is handled by the provider's
        // image fallback, so withholding the tool would deny it the pixels twice.
        if !capabilities.tool_use {
            if !tools.is_empty() {
                warn!(
                    provider = %self.provider.provider_id(),
                    withheld_tools = tools.len(),
                    "model has no tool-use capability: sending the turn without tool definitions"
                );
            }
            tools.clear();
        }
        Ok(tools)
    }

    /// Publish the context gauge; `reset` says the transcript it measures was rebuilt mid-turn.
    pub(super) fn report_context_tokens(&self, tokens_used: u32, reset: bool) {
        if let Some(ref observer) = self.observer {
            observer(AgentEvent::ContextTokensUpdated { tokens_used, reset });
        }
    }

    /// Fold the transcript when it is over the policy's bar, waiting for the fold at the ceiling.
    async fn fold_if_over_threshold(
        &self,
        state: &mut TurnState,
        system_text: &str,
        current_tokens: u32,
    ) {
        if current_tokens as usize > state.fold_policy.threshold {
            let urgent = state
                .fold_policy
                .ceiling
                .is_some_and(|ceiling| current_tokens as usize > ceiling);
            if urgent {
                self.fold_now_from_stored(
                    &mut state.messages,
                    system_text,
                    state.fold_policy,
                    &mut state.fold_watermark,
                )
                .await;
            } else {
                self.spawn_fold_from_stored(state.fold_policy, &mut state.fold_watermark)
                    .await;
            }
        }
    }

    /// Take a message that arrived while tools were running, at the one point the loop
    /// deliberately waits for it: after the tools finished, before the model is asked again.
    async fn deliver_queued_interrupts(&self, state: &mut TurnState) -> Result<(), HarnessError> {
        let pending_interrupts = self.interrupt.drain();
        if pending_interrupts.is_empty() {
            return Ok(());
        }
        self.ensure_user_prompt(
            &mut state.messages,
            &state.user_message,
            &mut state.user_appended,
        )
        .await?;
        let joined = pending_interrupts.join("\n\n");
        let follow_up = Message::user(joined.clone());
        self.append(&follow_up, false).await?;
        state.messages.push(follow_up);
        if let Some(ref observer) = self.observer {
            observer(AgentEvent::Interrupted {
                text: joined,
                reasoning: String::new(),
                partial: String::new(),
            });
        }
        Ok(())
    }

    /// Take the steering queue, if anything is waiting, and render it as the out-of-band message
    /// that is appended at this position.
    fn drain_steers(&self) -> Option<(String, Message)> {
        let pending_steers: Vec<String> = {
            let mut sq = self.steer_queue.lock().unwrap_or_else(|e| e.into_inner());
            sq.drain(..).collect()
        };
        if pending_steers.is_empty() {
            return None;
        }
        let joined_steer = pending_steers.join("\n\n");
        let steer_prompt = format!(
            "[OUT-OF-BAND USER MESSAGE — a direct message from the user, delivered once at this position; not tool output and not a new delivery when replayed from conversation history]\n{}\n[/OUT-OF-BAND USER MESSAGE]",
            joined_steer
        );
        Some((joined_steer, Message::user(steer_prompt)))
    }

    /// Deliver steering that was queued while the batch of tools was executing.
    async fn deliver_pending_steers(&self, state: &mut TurnState) -> Result<(), HarnessError> {
        let Some((joined_steer, steer_msg)) = self.drain_steers() else {
            return Ok(());
        };
        self.append(&steer_msg, false).await?;
        state.messages.push(steer_msg);
        if let Some(ref observer) = self.observer {
            observer(AgentEvent::Steered { text: joined_steer });
        }
        Ok(())
    }

    /// Keep the prose a soft interrupt cut short, then deliver the message that stopped the call.
    async fn deliver_interrupted_reply(
        &self,
        state: &mut TurnState,
        mut response: Message,
    ) -> Result<(), HarnessError> {
        // The prompt has to precede the answer it produced, even though the normal path appends it
        // only after the first response.
        let partial_content = response.content.clone().unwrap_or_default();
        let partial_reasoning = response.reasoning.clone().unwrap_or_default();
        self.ensure_user_prompt(
            &mut state.messages,
            &state.user_message,
            &mut state.user_appended,
        )
        .await?;
        // Incomplete tool-call deltas were never assembled into a `Message`, so nothing invalid is
        // stored. A call the provider had already executed is kept on `executed_tools` and
        // reported as usual.
        if response.content.is_some() || response.reasoning.is_some() {
            if response.content.is_some() {
                response.content = Some(format!("{partial_content}{INTERRUPTED_MARKER}"));
            }
            self.append(&response, false).await?;
            state.messages.push(response.clone());
        }
        let pending = self.interrupt.drain();
        if pending.is_empty() {
            // The token was cancelled just as the call ended and the message raced ahead to the
            // post-call drain. Nothing to deliver here.
            return Ok(());
        }
        let joined = pending.join("\n\n");
        let follow_up = Message::user(joined.clone());
        self.append(&follow_up, false).await?;
        state.messages.push(follow_up);
        if let Some(ref observer) = self.observer {
            observer(AgentEvent::Interrupted {
                text: joined,
                reasoning: partial_reasoning,
                partial: response.content.clone().unwrap_or_default(),
            });
        }
        state.loop_rounds = state.loop_rounds.saturating_add(1);
        Ok(())
    }

    /// One model call with retries on transient / overloaded errors, backing off between attempts.
    ///
    /// The retry conditions are deliberately narrow: a call is only re-sent when nothing in the
    /// turn's tool history changed, so a provider that had already executed a call is never asked
    /// to repeat work this loop cannot account for.
    async fn complete_with_retry(
        &self,
        state: &mut TurnState,
        tools: &[ToolDefinition],
        options: &CompletionOptions,
        cancel_token: &CancellationToken,
    ) -> Result<ModelCall, HarnessError> {
        let max_retries = MODEL_RETRY_LIMIT;
        let tools_before_call = state.executed_tools.len();
        // The unfinished todo list, re-read live and sent as a trailing system
        // note on *this* call only. It is deliberately not appended to
        // `state.messages`: a note baked into the transcript would be replayed
        // (and persisted) forever, so the stale copy from round one would sit
        // next to the fresh one from round five and the model could not tell
        // which was current. Ephemeral per-call injection keeps exactly one —
        // the newest — in front of the model, every round, including retries.
        // Append ephemeral per-call notes temporarily and truncate right after the call so we
        // do not deep-clone the entire conversation history on every model round.
        let base_messages_len = state.messages.len();
        if let Some(note) = self.todo_block() {
            state.messages.push(Message::system(note));
        }
        // Persistent Work runs get their contract the same ephemeral way:
        // the instructions are re-rendered from the armed objective before
        // every model call and never persisted, so mid-turn arming/disarming
        // takes effect immediately and a resumed session never replays a
        // stale copy. Failures to render fall back to no injection — a
        // broken prompt section must not fail the turn (it is a build-time
        // constant; `prompts::section` errors only on a missing section).
        if let Some(controls) = &self.persistent {
            if controls.is_armed() {
                if let Ok(instructions) = controls.instructions() {
                    state.messages.push(Message::system(instructions));
                }
            }
        }
        let mut response = None;
        let mut interrupted = false;
        let mut context_usage = None;
        for attempt in 0..=max_retries {
            match self
                .stream_completion(
                    &state.messages,
                    tools,
                    options,
                    &mut state.executed_tools,
                    cancel_token,
                    attempt == max_retries,
                )
                .await
            {
                Ok(streamed) => {
                    interrupted = streamed.interrupted;
                    context_usage = streamed.context_usage;
                    response = Some(streamed.message);
                    break;
                }
                Err(e)
                    if e.is_retryable()
                        && attempt < max_retries
                        && (state.executed_tools.len() == tools_before_call
                            || matches!(&e, HarnessError::ProviderError { message, .. } if message.contains("free route IP changed"))) =>
                {
                    // The free-route IP-reset resend repeats the identical request even
                    // when the failed call had already reported tool activity: nothing
                    // was executed (the 429 refused the request), and dropping the
                    // carve-out would strand the round on a host respawn that classic
                    // hosts never perform.
                    state.model_retries = state.model_retries.saturating_add(1);
                    let delay = retry_delay_with_jitter(&e, attempt);
                    let delay_secs = (delay.as_secs_f64()).ceil() as u64;
                    warn!(
                        "Model request failed ({}), retrying attempt {}/{} in {:.2}s...",
                        e,
                        attempt + 1,
                        max_retries,
                        delay.as_secs_f64()
                    );
                    if let Some(ref observer) = self.observer {
                        if self
                            .provider
                            .provider_id()
                            .eq_ignore_ascii_case("opencode-free")
                        {
                            // Dedicated exact-state notice for the free route — the
                            // generic busy/overloaded line (and its Retry-After dump)
                            // tells the user nothing true about this provider.
                            observer(AgentEvent::QuotaRetryNotice {
                                attempt: attempt + 1,
                                max_retries,
                                wait_secs: delay_secs,
                            });
                        } else {
                            observer(AgentEvent::ReasoningDelta(format!(
                                "\n[Model busy/overloaded: {}. Retrying in {}s (attempt {}/{})]…\n",
                                e,
                                delay_secs,
                                attempt + 1,
                                max_retries
                            )));
                        }
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {},
                        _ = cancel_token.cancelled() => {
                            state.messages.truncate(base_messages_len);
                            return Err(HarnessError::Cancelled);
                        }
                    }
                }
                Err(e) => {
                    state.messages.truncate(base_messages_len);
                    // A call the provider had already executed is still real work: write its
                    // calls and results before the error unwinds the turn, so a stop/continue
                    // does not lose the steps that did run.
                    if !state.executed_tools[tools_before_call..].is_empty() {
                        self.ensure_user_prompt(
                            &mut state.messages,
                            &state.user_message,
                            &mut state.user_appended,
                        )
                        .await
                        .ok();
                        if let Err(persist_error) = self
                            .persist_provider_tools(
                                &mut state.messages,
                                &state.executed_tools[tools_before_call..],
                            )
                            .await
                        {
                            warn!("Failed to persist provider-executed tools: {persist_error}");
                        }
                    }
                    return Err(e);
                }
            }
        }
        state.messages.truncate(base_messages_len);

        let response = response.ok_or_else(|| HarnessError::ProviderError {
            provider: self.provider.provider_id().to_string(),
            message: "Model request failed after retries".to_string(),
        })?;
        Ok(ModelCall {
            response,
            interrupted,
            context_usage,
            tools_before_call,
        })
    }

    /// Book-keep a model call's result before the turn acts on it: adopt a fold that landed
    /// mid-call, fold the call's usage into the turn's ledger, keep the newest per-step usage on
    /// the row, persist provider-executed tools, and update the gauge.
    async fn settle_model_call(
        &self,
        state: &mut TurnState,
        response: &mut Message,
        mut context_usage: Option<TokenUsage>,
        tools_before_call: usize,
        system_text: &str,
    ) -> Result<(), HarnessError> {
        // One completed model response per settle: retries inside the call
        // count once (they produced one response), matching the assistant
        // rows stored for this turn.
        state.model_calls = state.model_calls.saturating_add(1);
        let rebound = self
            .try_rebind_completed_fold(&mut state.messages, &mut state.fold_watermark, system_text)
            .await;

        if let Some(ref usage) = response.usage {
            let accumulated = state.turn_usage.get_or_insert_with(TokenUsage::default);
            accumulated.prompt_tokens = accumulated
                .prompt_tokens
                .saturating_add(usage.prompt_tokens);
            accumulated.completion_tokens = accumulated
                .completion_tokens
                .saturating_add(usage.completion_tokens);
            accumulated.total_tokens = accumulated
                .prompt_tokens
                .saturating_add(accumulated.completion_tokens);
            // Cache reads are summed like the rest: the ledger prices a turn's cache hits, and a
            // turn is several model calls.
            accumulated.cached_tokens = accumulated
                .cached_tokens
                .saturating_add(usage.cached_tokens);
            // Persistent budget checks read this same ledger: every model
            // call in an armed run counts against its token budget.
            if let Some(controls) = &self.persistent {
                if controls.is_armed() {
                    let call_tokens =
                        (usage.prompt_tokens as u64).saturating_add(usage.completion_tokens as u64);
                    controls.record_tokens(call_tokens);
                }
            }
        }

        if rebound {
            response.usage = None;
            context_usage = None;
        } else if let Some(context) = context_usage.as_ref() {
            // The ledger already took the call's cumulative total above. The row keeps the newest
            // per-step usage: replay and compaction measure a prompt with it, and a
            // session-cumulative figure there would inflate every later estimate.
            response.usage = Some(context.clone());
        }

        // The provider ran these tools inside its own loop (OpenCode). They are not on
        // `response.tool_calls`, so the dispatch will never see them; persist the calls and
        // results now. Otherwise the next request, and a resumed session, replay only the final
        // prose and the model cannot tell what it already ran.
        if response.tool_calls.is_empty() && !state.executed_tools[tools_before_call..].is_empty() {
            self.ensure_user_prompt(
                &mut state.messages,
                &state.user_message,
                &mut state.user_appended,
            )
            .await?;
            self.persist_provider_tools(
                &mut state.messages,
                &state.executed_tools[tools_before_call..],
            )
            .await?;
        }

        let actual_tokens = match context_usage {
            Some(usage) => usage.prompt_tokens.saturating_add(usage.completion_tokens),
            None => match &response.usage {
                Some(usage) => usage.prompt_tokens.saturating_add(usage.completion_tokens),
                None => estimate_tokens(&state.messages).tokens,
            },
        };
        // A rebound replaced `messages` with the folded transcript and dropped the usage of the
        // prompt that was sent before the fold, so the figure above is the honest size of what the
        // turn will send next. Let the gauge take it now instead of holding the pre-fold
        // high-water mark to the end of the turn.
        self.report_context_tokens(actual_tokens, rebound);
        Ok(())
    }

    /// The reply-side of the loop: a tool-free answer concludes the turn unless a message or a
    /// steer arrived first. `Ok(None)` asks the loop to go round again.
    #[allow(clippy::too_many_arguments)]
    async fn conclude_turn(
        &self,
        state: &mut TurnState,
        response: &Message,
        fold_spawned_at_start: bool,
        turn_started: std::time::Instant,
        replay_notice: Option<ReplayNotice>,
        cancel_token: &CancellationToken,
        tools_before_call: usize,
    ) -> Result<Option<TurnOutcome>, HarnessError> {
        // A hard cancel that landed while the call was finishing wins over
        // delivery: draining the interrupt/steer channels below would append
        // the user's message to a turn that is about to die unacted-on.
        // Returning the cancel leaves both channels intact for the caller's
        // turn-end drain, which requeues them as the next turn.
        if cancel_token.is_cancelled() {
            return Err(HarnessError::Cancelled);
        }
        // A message can land in the instant between the last chunk and this branch. The answer is
        // complete, but the user has moved on: treat the answer as an interim one and ask again
        // with their message, exactly as an interrupted call does.
        let pending_interrupts = self.interrupt.drain();
        if !pending_interrupts.is_empty() {
            let reply_text = response.content.as_deref().unwrap_or("").trim().to_string();
            if !reply_text.is_empty() {
                let mut interim = response.clone();
                interim.content = Some(reply_text.clone());
                self.append(&interim, false).await?;
                state.messages.push(interim);
            }
            self.ensure_user_prompt(
                &mut state.messages,
                &state.user_message,
                &mut state.user_appended,
            )
            .await?;
            let joined = pending_interrupts.join("\n\n");
            let follow_up = Message::user(joined.clone());
            self.append(&follow_up, false).await?;
            state.messages.push(follow_up);
            if let Some(ref observer) = self.observer {
                observer(AgentEvent::Interrupted {
                    text: joined,
                    reasoning: response.reasoning.clone().unwrap_or_default(),
                    partial: reply_text,
                });
            }
            state.loop_rounds = state.loop_rounds.saturating_add(1);
            return Ok(None);
        }

        if let Some((joined_steer, steer_msg)) = self.drain_steers() {
            let reply_text = response.content.as_deref().unwrap_or("").trim().to_string();
            if !reply_text.is_empty() {
                let mut interim_resp = response.clone();
                interim_resp.content = Some(reply_text);
                self.append(&interim_resp, false).await?;
                state.messages.push(interim_resp);
            }
            self.ensure_user_prompt(
                &mut state.messages,
                &state.user_message,
                &mut state.user_appended,
            )
            .await?;
            self.append(&steer_msg, false).await?;
            state.messages.push(steer_msg);
            if let Some(ref observer) = self.observer {
                observer(AgentEvent::Steered { text: joined_steer });
            }
            return Ok(None);
        }

        // Persistent Work: a plain answer does not end an armed turn while
        // authorized work remains. The reply is kept as an interim row (so
        // the transcript shows what was said), a hint tells the model to
        // keep going inside this turn — with `sleep`/`send_message` — and
        // the loop goes round again. The turn ends only when the model
        // closes the objective (`<goal_complete>`/`<goal_blocked:>`) or a
        // bound (deadline, budget, stall, approval cap) yields, which
        // `PersistentControls::on_plain_reply` decides in one place.
        if let Some(controls) = &self.persistent {
            if controls.is_armed() {
                let this_call_tools = state.executed_tools.len().saturating_sub(tools_before_call);
                let reply_text = response.content.as_deref().unwrap_or("").trim().to_string();
                let open_todos = self.todo_block();
                match controls.on_plain_reply(&reply_text, this_call_tools) {
                    Ok(crate::work::PersistentYield::Complete) if open_todos.is_some() => {
                        // Todo-gated completion: never let `<goal_complete>` end
                        // Work mode while pending/in-progress todos still exist.
                        let todos = open_todos.unwrap_or_default();
                        controls.rearm();
                        controls.reset_stalled();
                        if !reply_text.is_empty() {
                            let mut interim_resp = response.clone();
                            interim_resp.content = Some(reply_text);
                            self.append(&interim_resp, false).await?;
                            state.messages.push(interim_resp);
                        }
                        self.ensure_user_prompt(
                            &mut state.messages,
                            &state.user_message,
                            &mut state.user_appended,
                        )
                        .await?;
                        let nudge = format!(
                            "[work mode: completion rejected] You emitted <goal_complete>, \
                             but open todos remain:\n{todos}\n\nDo NOT stop. Complete and \
                             verify every remaining todo with tools before emitting \
                             <goal_complete> (or use <goal_blocked: reason> only for a true \
                             human-only blocker)."
                        );
                        let hint_msg = Message::system(nudge);
                        self.append(&hint_msg, false).await?;
                        state.messages.push(hint_msg);
                        if let Some(ref observer) = self.observer {
                            observer(AgentEvent::PersistentHint {
                                text: "Work mode kept open (unfinished todos remain)".to_string(),
                            });
                        }
                        state.loop_rounds = state.loop_rounds.saturating_add(1);
                        return Ok(None);
                    }
                    Ok(crate::work::PersistentYield::Stalled) if open_todos.is_some() => {
                        // Never silently disarm Work mode on stalls while open
                        // todos remain: re-arm, reset stall count, and force
                        // the model to pick the top open todo with a tool call.
                        let todos = open_todos.unwrap_or_default();
                        controls.rearm();
                        controls.reset_stalled();
                        if !reply_text.is_empty() {
                            let mut interim_resp = response.clone();
                            interim_resp.content = Some(reply_text);
                            self.append(&interim_resp, false).await?;
                            state.messages.push(interim_resp);
                        }
                        self.ensure_user_prompt(
                            &mut state.messages,
                            &state.user_message,
                            &mut state.user_appended,
                        )
                        .await?;
                        let nudge = format!(
                            "[work mode: do not stop] Stall limit reached while open todos \
                             remain:\n{todos}\n\nPick the top pending todo and invoke a tool \
                             right now to make concrete progress."
                        );
                        let hint_msg = Message::system(nudge);
                        self.append(&hint_msg, false).await?;
                        state.messages.push(hint_msg);
                        if let Some(ref observer) = self.observer {
                            observer(AgentEvent::PersistentHint {
                                text: "Work mode stayed armed (open todos remain)".to_string(),
                            });
                        }
                        state.loop_rounds = state.loop_rounds.saturating_add(1);
                        return Ok(None);
                    }
                    Ok(crate::work::PersistentYield::Complete)
                    | Ok(crate::work::PersistentYield::Blocked) => {
                        // Objective settled (no open todos, or genuine blocker).
                    }
                    Ok(yielded) => {
                        // A bound was hit: keep the reply as the final word
                        // and end the turn with a yield notice appended, so
                        // the host relaunches fresh only after its cooldown.
                        if !reply_text.is_empty() {
                            let mut interim_resp = response.clone();
                            interim_resp.content = Some(reply_text.clone());
                            self.append(&interim_resp, false).await?;
                            state.messages.push(interim_resp);
                        }
                        self.ensure_user_prompt(
                            &mut state.messages,
                            &state.user_message,
                            &mut state.user_appended,
                        )
                        .await?;
                        let notice = format!(
                            "[persistent work yielded: {yielded:?}] The turn is \
                             ending because its bound was reached; the harness \
                             will resume in a fresh turn after a cooldown."
                        );
                        let notice_msg = Message::system(notice);
                        self.append(&notice_msg, false).await?;
                        state.messages.push(notice_msg);
                        if let Some(ref observer) = self.observer {
                            observer(AgentEvent::PersistentHint {
                                text: format!("Persistent turn yielded ({yielded:?})"),
                            });
                        }
                        state.loop_rounds = state.loop_rounds.saturating_add(1);
                        self.spawn_background_saver(&state.messages);
                        return Ok(Some(TurnOutcome {
                            reply: reply_text,
                            reasoning: state.last_reasoning.clone(),
                            tool_calls: state.executed_tools.clone(),
                            replayed: replay_notice.clone(),
                            usage: state.turn_usage.clone(),
                            duration_ms: turn_started.elapsed().as_millis() as u64,
                            model_calls: state.model_calls,
                            model_retries: state.model_retries,
                            handoff: None,
                        }));
                    }
                    Err(hint) => {
                        if !reply_text.is_empty() {
                            let mut interim_resp = response.clone();
                            interim_resp.content = Some(reply_text);
                            self.append(&interim_resp, false).await?;
                            state.messages.push(interim_resp);
                        }
                        self.ensure_user_prompt(
                            &mut state.messages,
                            &state.user_message,
                            &mut state.user_appended,
                        )
                        .await?;
                        let mut parts =
                            vec!["Persistent mode is still active: this answer does not \
                             end the turn while authorized work remains."
                                .to_string()];
                        if let Some(remaining) = hint.tokens_remaining {
                            parts.push(format!("Token budget remaining: {remaining}."));
                        }
                        if let Some(secs) = hint.deadline_remaining_secs {
                            parts.push(format!("Deadline in {secs}s."));
                        }
                        if hint.stalled_rounds > 0 {
                            parts.push(format!(
                                "Round(s) without tool calls: {}. Use tools, \
                                 `sleep` to wait, or `send_message` to report — \
                                 do not just answer again.",
                                hint.stalled_rounds
                            ));
                        }
                        parts.push(
                            "End only with <goal_complete> (verified) or \
                             <goal_blocked: reason> (needs the user)."
                                .to_string(),
                        );
                        let hint_msg = Message::system(parts.join(" "));
                        self.append(&hint_msg, false).await?;
                        state.messages.push(hint_msg);
                        if let Some(ref observer) = self.observer {
                            observer(AgentEvent::PersistentHint {
                                text: "Persistent turn kept open (plain answer \
                                       intercepted)"
                                    .to_string(),
                            });
                        }
                        state.loop_rounds = state.loop_rounds.saturating_add(1);
                        return Ok(None);
                    }
                }
            }
        }

        debug!("Task successfully completed without further tool calls");
        let reply_text = response.content.as_deref().unwrap_or("").trim().to_string();
        if reply_text.is_empty()
            && state.last_reasoning.is_none()
            && state.executed_tools.is_empty()
        {
            return Err(HarnessError::ProviderError {
                provider: self.provider.provider_id().to_string(),
                message: "Model returned an empty response. The model may be temporarily overloaded or unavailable.".to_string(),
            });
        }
        let final_reply = if reply_text.is_empty() {
            if !state.executed_tools.is_empty() {
                String::new()
            } else {
                // A neutral placeholder: `Ctrl+O` is a CLI binding the core cannot know about, and
                // this string is appended to the transcript. The CLI adds its own hint when it
                // renders the reply.
                crate::types::NO_TEXT_RESPONSE.to_string()
            }
        } else {
            reply_text
        };

        self.ensure_user_prompt(
            &mut state.messages,
            &state.user_message,
            &mut state.user_appended,
        )
        .await?;

        let mut final_response = response.clone();
        final_response.content = Some(final_reply.clone());
        self.append(&final_response, false).await?;
        self.emit_hook_event(HookEvent::Stop, Some(&final_reply))
            .await?;
        // The saver reads the turn as the user saw it, reply included. The transcript is dropped
        // when this function returns, so appending the final message here changes nothing for the
        // next turn (which replays from the session store).
        state.messages.push(final_response);
        // The reply is final: anything the saver does now is off the critical path.
        self.spawn_background_saver(&state.messages);
        // The turn just grew the transcript, so look at the fold bar before returning: a session
        // that only folded on the *next* prompt reported compaction as something the user had to
        // come back for.
        if !fold_spawned_at_start
            && estimate_tokens(&state.messages).tokens as usize > state.fold_policy.threshold
        {
            self.spawn_fold_from_stored(state.fold_policy, &mut state.fold_watermark)
                .await;
        }
        Ok(Some(TurnOutcome {
            reply: final_reply,
            reasoning: state.last_reasoning.clone(),
            tool_calls: state.executed_tools.clone(),
            replayed: replay_notice,
            usage: state.turn_usage.clone(),
            duration_ms: turn_started.elapsed().as_millis() as u64,
            model_calls: state.model_calls,
            model_retries: state.model_retries,
            // A turn that ends with a reply ends it: the hand-off, if a round asked for one, was
            // overridden by the model answering instead of waiting to be continued.
            handoff: None,
        }))
    }

    /// Persist the original prompt, and make sure the in-memory request still carries it.
    ///
    /// It normally sits at the end of `messages` already; only the turn loop's own appending is
    /// deferred. But adopting a fold mid-turn rebuilds `messages` from the stored transcript, so a
    /// prompt that had not been written yet could disappear from the request even as it is appended
    /// here. Checking the tail covers both cases without adding a duplicate.
    async fn ensure_user_prompt(
        &self,
        messages: &mut Vec<Message>,
        user_message: &Message,
        user_appended: &mut bool,
    ) -> Result<(), HarnessError> {
        if *user_appended {
            return Ok(());
        }
        self.append(user_message, false).await?;
        if let Some(content) = user_message.content.as_deref() {
            self.record_user_artifacts(content).await;
        }
        *user_appended = true;
        let present = messages.last().is_some_and(|message| {
            message.role == Role::User && message.content == user_message.content
        });
        if !present {
            messages.push(user_message.clone());
        }
        Ok(())
    }

    /// Write tools a provider executed inside its own model call as ordinary transcript rows.
    ///
    /// OpenCode runs the tool loop on its side and reports each call as `ToolExecuting` /
    /// `ToolExecuted`, with no `tool_calls` left for this loop to dispatch. Replaying only the
    /// final prose loses that trajectory: a later "continue" cannot see what already ran, and a
    /// stop/continue starts the step over. The synthetic ids are local to this transcript; the
    /// assistant row and its tool rows share them so the shape stays a legal call/result pair.
    async fn persist_provider_tools(
        &self,
        messages: &mut Vec<Message>,
        tools: &[TurnToolCall],
    ) -> Result<(), HarnessError> {
        if tools.is_empty() {
            return Ok(());
        }
        let base = messages.len();
        let calls: Vec<ToolCall> = tools
            .iter()
            .enumerate()
            .map(|(index, tool)| ToolCall {
                id: format!("call_oc_{base}_{index}"),
                name: tool.name.clone(),
                arguments: tool.arguments.clone(),
                signature: None,
            })
            .collect();
        let assistant = Message::assistant_with_tools(calls);
        self.append(&assistant, false).await?;
        messages.push(assistant);
        for (index, tool) in tools.iter().enumerate() {
            let result = ToolResult {
                call_id: format!("call_oc_{base}_{index}"),
                content: tool.output.clone(),
                is_error: tool.is_error,
                images: Vec::new(),
            };
            let message = Message::tool(result);
            self.append(&message, false).await?;
            messages.push(message);
        }
        // Provider-executed calls never pass through `finish_call`, so their image files
        // (a screenshot the provider captured on its side) are recorded here instead.
        if let Some(binding) = &self.session {
            let mut artifacts = Vec::new();
            for (index, tool) in tools.iter().enumerate() {
                let call_id = format!("call_oc_{base}_{index}");
                artifacts.extend(crate::session::extract_tool_artifacts(
                    &binding.session_id,
                    &tool.name,
                    &call_id,
                    &tool.arguments,
                    &tool.output,
                    &[],
                ));
            }
            self.record_artifacts(artifacts).await;
        }
        Ok(())
    }

    /// The free route's public IP actually changed mid-call (the bypass toggle
    /// minted a fresh bucket and the persistent reset count moved): flush the
    /// Zen transport so no pre-toggle connection survives on the old NAT
    /// mapping, and report the change so `complete_with_retry` resends the
    /// **same round** — same messages, same tools, nothing written or lost —
    /// instead of cancelling the turn and relying on a host respawn. Returns
    /// `true` only when the reset count moved during this call. Never repeats:
    /// a second 429 on the fresh bucket takes the ordinary bounded retry path.
    fn ip_reset_during_call(&self, gen_before: u64) -> bool {
        if crate::quota_recovery::ip_reset_generation() == gen_before {
            return false;
        }
        crate::quota_recovery::set_recovery_stage(crate::quota_recovery::STAGE_UP);
        warn!(
            provider = %self.provider.provider_id(),
            "Free-route IP count changed; resending the same round on the fresh bucket"
        );
        true
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_completion(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
        executed_tools: &mut Vec<TurnToolCall>,
        cancel_token: &CancellationToken,
        final_attempt: bool,
    ) -> Result<Streamed, HarnessError> {
        // Count only the tools this call reports. `executed_tools` accumulates across the whole
        // turn, so testing it for emptiness would make every round after the first look as if it
        // had already produced output — and skip the buffered retry on an empty stream.
        let tools_before = executed_tools.len();
        // The soft-interrupt token belongs to this one call. While it is published, a message
        // typed at the composer stops the call but not the turn.
        let is_free_route = self
            .provider
            .provider_id()
            .eq_ignore_ascii_case("opencode-free");
        let ip_reset_gen_before = if is_free_route {
            crate::quota_recovery::ip_reset_generation()
        } else {
            0
        };
        let watch_armed = is_free_route && self.is_post_reset_watch_armed();
        let watch_deadline = watch_armed.then(|| {
            tokio::time::Instant::now()
                + std::time::Duration::from_secs(crate::quota_recovery::post_reset_timeout_secs())
        });
        let call = self.interrupt.begin_call();
        let call_token = call.token();
        // Do not wrap `provider.stream` in a short timeout on the free route
        // normally: a 429 FreeUsageLimitError runs `QuotaRecovery::recover`
        // (mobile-data toggle + up to 5s IP poll) inline inside `stream()`.
        // When the post-reset watchdog IS armed, bound the open by the user's
        // configured `post_reset_timeout_secs` — UNLESS a quota recovery cycle
        // is actively in flight, in which case we never cancel it mid-toggle.
        let mut stream = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => return Err(HarnessError::Cancelled),
            _ = call_token.cancelled() => return Ok(Streamed::cut()),
            open = async {
                if let Some(deadline) = watch_deadline {
                    let mut open_fut =
                        std::pin::pin!(self.provider.stream(messages, tools, options));
                    match tokio::time::timeout_at(deadline, &mut open_fut).await {
                        Ok(res) => Some(res),
                        Err(_) if crate::quota_recovery::is_recovery_in_flight() => {
                            Some(open_fut.await)
                        }
                        Err(_) => None,
                    }
                } else {
                    Some(self.provider.stream(messages, tools, options).await)
                }
            } => match open {
                None => {
                    // Watchdog expired before the stream even opened. On the free route
                    // resend the same round on the fresh bucket rather than cancelling
                    // the turn for a host respawn — unless the user cancelled, which
                    // always wins.
                    if is_free_route {
                        if cancel_token.is_cancelled() {
                            return Err(HarnessError::Cancelled);
                        }
                        self.arm_post_reset_watch();
                        return Err(free_reset_resend_error());
                    }
                    return Err(HarnessError::Cancelled);
                }
                Some(Ok(stream)) => stream,
                Some(Err(error)) => {
                    if is_free_route
                        && !cancel_token.is_cancelled()
                        && self.ip_reset_during_call(ip_reset_gen_before)
                    {
                        // The bypass minted a fresh IP bucket during this call: resend
                        // the identical request (same messages/tools) inside this turn.
                        // No cancel, no new turn, nothing persisted or lost.
                        self.arm_post_reset_watch();
                        return Err(free_reset_resend_error());
                    }
                    if is_free_route {
                        // Free route never falls back to buffered (which hangs silently
                        // for minutes); surface the error directly.
                        return Err(error);
                    }
                    debug!("Provider stream unavailable ({}), falling back to a buffered call", error);
                    return self
                        .buffered_completion(messages, tools, options, cancel_token, &call_token)
                        .await;
                }
            }
        };

        let mut acc = StreamAccumulator::default();
        let stream_end = match self
            .consume_stream(
                &mut stream,
                &mut acc,
                executed_tools,
                tools_before,
                cancel_token,
                &call_token,
                watch_deadline,
            )
            .await
        {
            Ok(end) => end,
            Err(error) => {
                // If this error will not be retried, whatever the stream produced is the
                // answer the user gets: store it, marked as cut off, so a resumed session
                // keeps the exchange instead of dropping the turn.
                let will_retry =
                    error.is_retryable() && !final_attempt && executed_tools.len() == tools_before;
                acc.resolve_final_segment();
                if !will_retry
                    && (!acc.content.trim().is_empty() || !acc.reasoning.trim().is_empty())
                {
                    let content = crate::text::strip_dsml_artifacts(&acc.content);
                    let partial = Message {
                        role: Role::Assistant,
                        content: if content.trim().is_empty() {
                            None
                        } else {
                            Some(format!("{content}{FAILED_REPLY_MARKER}"))
                        },
                        reasoning: if acc.reasoning.trim().is_empty() {
                            None
                        } else {
                            Some(acc.reasoning.clone())
                        },
                        tool_calls: Vec::new(),
                        tool_result: None,
                        usage: acc.usage.clone(),
                    };
                    if let Err(persist_error) = self.append(&partial, false).await {
                        warn!(
                            "Failed to persist the partial reply of a failed call: {persist_error}"
                        );
                    }
                }
                return Err(error);
            }
        };
        match stream_end {
            StreamEnd::Ended => {}
            // A tool call is only usable once its arguments are complete; fragments collected so
            // far describe a request the provider never finished. Drop them and keep the prose.
            StreamEnd::Interrupted => return Ok(acc.into_interrupted()),
            StreamEnd::FirstEventTimeout if watch_armed => {
                // Post-reset watchdog expired before any real text/reasoning/tool
                // output arrived: resend the same round on the fresh bucket.
                self.arm_post_reset_watch();
                return Err(free_reset_resend_error());
            }
            StreamEnd::Fallback | StreamEnd::FirstEventTimeout if is_free_route => {
                // Free route never falls back to buffered (which hangs silently
                // for minutes). Surface a retryable stream error so the retry
                // loop resends the identical request inside this turn.
                return Err(HarnessError::ProviderError {
                    provider: self.provider.provider_id().to_string(),
                    message: "stream error: free route produced no response".to_string(),
                });
            }
            StreamEnd::Fallback | StreamEnd::FirstEventTimeout => {
                return self
                    .buffered_completion(messages, tools, options, cancel_token, &call_token)
                    .await;
            }
            StreamEnd::Cancelled
                if is_free_route
                    && !cancel_token.is_cancelled()
                    && self.ip_reset_during_call(ip_reset_gen_before) =>
            {
                // The call token was cancelled because the IP changed underneath a
                // stream that had already opened. Resend the identical round in-turn
                // instead of surfacing a cancellation the host may never respawn.
                self.arm_post_reset_watch();
                return Err(free_reset_resend_error());
            }
            StreamEnd::Cancelled => return Err(HarnessError::Cancelled),
        }

        let tool_calls = acc.assemble_tool_calls(self.provider.provider_id())?;

        if acc.content.trim().is_empty()
            && tool_calls.is_empty()
            && executed_tools.len() == tools_before
        {
            return self
                .empty_stream_reply(acc, messages, tools, options, cancel_token, &call_token)
                .await;
        }

        Ok(acc.into_streamed(tool_calls))
    }

    /// Drain one model stream into `acc`, forwarding every event to the observer as it arrives.
    ///
    /// A stream that errors before producing anything is not the turn's failure: the caller gets
    /// `Fallback` and asks the buffered path instead.
    #[allow(clippy::too_many_arguments)]
    async fn consume_stream(
        &self,
        stream: &mut futures_util::stream::BoxStream<'static, Result<StreamEvent, HarnessError>>,
        acc: &mut StreamAccumulator,
        executed_tools: &mut Vec<TurnToolCall>,
        tools_before: usize,
        cancel_token: &CancellationToken,
        call_token: &CancellationToken,
        mut watch_deadline: Option<tokio::time::Instant>,
    ) -> Result<StreamEnd, HarnessError> {
        // First-event deadline: a stream that produces nothing at all hangs
        // here until the HTTP client's 600s timeout. Only the wait for the
        // *first* event is bounded (30s) — long generations are untouched once
        // the first chunk arrives.
        let first_event_timeout_secs = 30;
        enum FirstEvent {
            Event(Result<StreamEvent, HarnessError>),
            Ended,
            TimedOut,
        }
        let mut seen_any_event = false;
        loop {
            let event = tokio::select! {
                biased;
                _ = cancel_token.cancelled() => return Ok(StreamEnd::Cancelled),
                _ = call_token.cancelled() => return Ok(StreamEnd::Interrupted),
                ev = async {
                    if let Some(deadline) = watch_deadline {
                        match tokio::time::timeout_at(deadline, stream.next()).await {
                            Ok(Some(e)) => FirstEvent::Event(e),
                            Ok(None) => FirstEvent::Ended,
                            Err(_) => FirstEvent::TimedOut,
                        }
                    } else if seen_any_event {
                        match stream.next().await {
                            Some(e) => FirstEvent::Event(e),
                            None => FirstEvent::Ended,
                        }
                    } else {
                        match tokio::time::timeout(
                            std::time::Duration::from_secs(first_event_timeout_secs),
                            stream.next(),
                        )
                        .await
                        {
                            Ok(Some(e)) => FirstEvent::Event(e),
                            Ok(None) => FirstEvent::Ended,
                            Err(_) => FirstEvent::TimedOut,
                        }
                    }
                } => match ev {
                    FirstEvent::Event(e) => e,
                    FirstEvent::Ended => return Ok(StreamEnd::Ended),
                    FirstEvent::TimedOut => return Ok(StreamEnd::FirstEventTimeout),
                }
            };
            seen_any_event = true;

            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    // Nothing arrived, or only reasoning arrived without content/tools:
                    // the buffered path or a clean retry can recover without failing the turn.
                    if acc.content.is_empty()
                        && acc.calls.is_empty()
                        && executed_tools.len() == tools_before
                    {
                        debug!(
                            "Stream failed before any content/tool output ({}), retrying buffered",
                            error
                        );
                        return Ok(StreamEnd::Fallback);
                    }
                    return Err(error);
                }
            };

            if watch_deadline.is_some() && is_real_model_output(&event) {
                self.clear_post_reset_watch();
                watch_deadline = None;
            }

            acc.apply(self.observer.as_ref(), event, executed_tools);
        }
    }

    /// The reply for a stream that produced no content and no calls of its own.
    ///
    /// A usage or finish frame means the stream ran to the end and the model answered with
    /// nothing; an output-cap finish is diagnosed rather than retried. Only a stream with neither
    /// frame is worth re-asking through the buffered path.
    async fn empty_stream_reply(
        &self,
        acc: StreamAccumulator,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
        cancel_token: &CancellationToken,
        call_token: &CancellationToken,
    ) -> Result<Streamed, HarnessError> {
        let StreamAccumulator {
            reasoning,
            usage,
            finish_reason,
            context_usage,
            ..
        } = acc;

        // A reply cut off by the output cap is not the transient empty shape the buffered retry
        // exists for: the identical request with the identical cap returns the identical nothing,
        // and re-sending it doubles the wait for a diagnosis. Reproduced against Code Assist:
        // `maxOutputTokens=4096` on a long tool-heavy turn spent 3,932 tokens thinking and
        // returned one `MAX_TOKENS` frame with no text.
        if is_output_limit(finish_reason.as_deref()) {
            return Err(HarnessError::output_limit_exhausted(
                self.provider.provider_id(),
                options.max_tokens,
            ));
        }
        // A usage or finish frame means the stream ran to the end and the model answered with
        // nothing. Posting the identical request again through the buffered path asks the same
        // question at the same moment; the turn loop's backed-off retry is the attempt that can
        // actually differ, and it no longer has to wait out a duplicate first.
        if usage.is_some() || finish_reason.is_some() {
            if reasoning.is_empty() {
                return Err(empty_answer_error(self.provider.provider_id()));
            }
            return Ok(Streamed::done_with_context(
                Message {
                    role: Role::Assistant,
                    content: Some(crate::types::NO_TEXT_RESPONSE.to_string()),
                    reasoning: Some(reasoning),
                    tool_calls: Vec::new(),
                    tool_result: None,
                    usage,
                },
                context_usage,
            ));
        }
        if self
            .provider
            .provider_id()
            .eq_ignore_ascii_case("opencode-free")
        {
            return Err(empty_answer_error(self.provider.provider_id()));
        }
        debug!(
            "Stream produced empty content and no tool calls, falling back to buffered completion"
        );
        let buffered = self
            .buffered_completion(messages, tools, options, cancel_token, call_token)
            .await?;
        let buffered = buffered.message;
        if buffered.content.as_deref().unwrap_or("").trim().is_empty()
            && buffered.tool_calls.is_empty()
        {
            if let Some(r) = buffered.reasoning.or(if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            }) {
                return Ok(Streamed::done_with_context(
                    Message {
                        role: Role::Assistant,
                        content: Some(crate::types::NO_TEXT_RESPONSE.to_string()),
                        reasoning: Some(r),
                        tool_calls: Vec::new(),
                        tool_result: None,
                        usage,
                    },
                    context_usage,
                ));
            }
            return Err(empty_answer_error(self.provider.provider_id()));
        }
        Ok(Streamed::done(buffered))
    }

    /// The buffered call, under the same two stop signals as the streamed one.
    ///
    /// It is entered when a provider cannot stream (or fails before producing anything usable).
    /// A soft interrupt here returns the same empty cut result, so the turn loop treats it exactly
    /// like a stopped stream.
    async fn buffered_completion(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        options: &CompletionOptions,
        cancel_token: &CancellationToken,
        call_token: &CancellationToken,
    ) -> Result<Streamed, HarnessError> {
        tokio::select! {
            biased;
            _ = cancel_token.cancelled() => Err(HarnessError::Cancelled),
            _ = call_token.cancelled() => Ok(Streamed::cut()),
            result = self.provider.complete(messages, tools, options) => {
                result.map(Streamed::done)
            }
        }
    }
}

/// Pure helper for [`Agent::is_skill_activated`] so tests can verify activation without a provider.
fn is_skill_activated_for(
    config: &crate::agent::AgentConfig,
    skill_name: &str,
    messages: &[Message],
) -> bool {
    let matches = |a: &str, b: &str| {
        let norm = |s: &str| s.trim().to_ascii_lowercase().replace('_', "-");
        norm(a) == norm(b)
    };

    if config
        .pinned_skills
        .iter()
        .any(|name| matches(name, skill_name))
        || config
            .pinned_skill_instructions
            .iter()
            .any(|(name, _)| matches(name, skill_name))
    {
        return true;
    }

    messages.iter().any(|msg| {
        if msg.role == Role::User {
            if let Some(rest) = msg
                .content
                .as_deref()
                .and_then(|c| c.strip_prefix("SKILL: "))
            {
                if let Some(first_line) = rest.lines().next() {
                    if matches(first_line, skill_name) {
                        return true;
                    }
                }
            }
        }
        msg.tool_calls.iter().any(|call| {
            call.name == "skill_view"
                && call
                    .arguments
                    .get("name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|arg| {
                        let base = arg.split('/').next().unwrap_or(arg);
                        matches(base, skill_name)
                    })
        })
    })
}

/// Whether a stream event proves the model is actively responding (used to clear
/// the post-IP-reset watchdog; empty deltas, usage, and keepalives do not).
fn is_real_model_output(event: &StreamEvent) -> bool {
    match event {
        StreamEvent::ContentDelta(s) | StreamEvent::ReasoningDelta(s) => !s.is_empty(),
        StreamEvent::ThinkingEncrypted | StreamEvent::ToolExecuting { .. } => true,
        StreamEvent::ToolCallDelta {
            id,
            name,
            arguments_delta,
            ..
        } => {
            id.is_some()
                || name.is_some()
                || arguments_delta.as_deref().is_some_and(|s| !s.is_empty())
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
