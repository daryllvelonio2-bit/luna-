//! What the agent and its delegates report back to the chat screen.
//!
//! These closures capture only what they draw with, so a running turn can emit events without
//! borrowing anything the interactive loop needs.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use colored::Colorize;

use super::render::{
    bounded_tool_output_for, clean_user_query_for_transcript, extract_tool_diff,
    format_live_tool_output, format_tool_call, format_tool_result_for, has_verdict,
    is_diff_or_write_tool, is_non_tool_event, is_pty_tool, right_aligned_user_message,
    OutputBlockKind, TurnProcessItem, BACKGROUND_JOB_RESUME_PREFIX,
    BACKGROUND_SUBAGENT_RESUME_PREFIX, LUNA_LABEL,
};
use super::todo;
use super::turn;
use super::ui::{get_terminal_width, ChatUi};

/// Whether a steer is a harness-owned resume prompt (background job / subagent
/// finished) rather than something the user typed. Those carry a sentinel
/// prefix, are dropped on replay by [`clean_user_query_for_transcript`], and
/// already showed the user a completion notice card — rendering them again as
/// a steer card duplicates that notice with the entire output tail.
pub(crate) fn is_harness_resume_steer(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with(BACKGROUND_JOB_RESUME_PREFIX)
        || trimmed.starts_with(BACKGROUND_SUBAGENT_RESUME_PREFIX)
}

/// The observer the agent calls while a turn runs.
///
/// The handles are the same ones the loop holds: the in-flight tool rows, the mid-turn messages
/// the turn-end handler splits the transcript with, the todo panel's scope, and the flag that
/// tells the composer whether a user-requested fold is rewriting history.
pub(super) fn agent_observer(
    ui: Arc<ChatUi>,
    in_flight_tools: Arc<Mutex<Vec<TurnProcessItem>>>,
    interruptions: Arc<Mutex<Vec<turn::InterruptNotice>>>,
    todo_scope: harness_core::tools::TodoScope,
    compacting: Arc<AtomicBool>,
) -> Arc<dyn Fn(harness_core::AgentEvent) + Send + Sync> {
    let state = ObserverState {
        ui,
        in_flight_tools,
        interruptions,
        todo_scope,
        compacting,
    };
    Arc::new(move |event| state.handle(event))
}

/// The captured handles one agent event is drawn with.
struct ObserverState {
    ui: Arc<ChatUi>,
    in_flight_tools: Arc<Mutex<Vec<TurnProcessItem>>>,
    interruptions: Arc<Mutex<Vec<turn::InterruptNotice>>>,
    todo_scope: harness_core::tools::TodoScope,
    compacting: Arc<AtomicBool>,
}

impl ObserverState {
    fn handle(&self, event: harness_core::AgentEvent) {
        match event {
            harness_core::AgentEvent::ReasoningDelta(text) => {
                self.ui.push_reasoning(&text);
            }
            harness_core::AgentEvent::ThinkingEncrypted => {
                self.ui.push_thinking_encrypted();
            }
            harness_core::AgentEvent::QuotaLimitHit { segment_key, ip } => {
                let label = ip
                    .as_deref()
                    .map(|ip| format!(" ({ip})"))
                    .unwrap_or_default();
                self.ui.emit_above(&format!(
                    "{} Zen free limit reached{} — {}.",
                    "•".cyan().bold(),
                    label,
                    if segment_key.is_empty() {
                        "retrying shortly"
                    } else {
                        "retrying shortly; /opencode-free shows this IP's usage"
                    },
                ));
                tracing::warn!(
                    segment = %segment_key,
                    "Zen free limit hit reported to the chat observer"
                );
            }
            harness_core::AgentEvent::QuotaRetryNotice {
                attempt,
                max_retries,
                wait_secs,
            } => {
                self.ui.emit_above(&format!(
                    "{} opencode-free retry {attempt}/{max_retries} in {wait_secs}s — free limit for this IP, resending the same request.",
                    "•".cyan().bold(),
                ));
            }
            harness_core::AgentEvent::ContentDelta(text) => {
                self.ui.push_content(&text);
            }
            harness_core::AgentEvent::ContextTokensUpdated { tokens_used, reset } => {
                if reset {
                    self.ui.reset_context_used(tokens_used);
                } else {
                    self.ui.update_context_used(tokens_used);
                }
            }
            harness_core::AgentEvent::MemorySaved {
                name,
                detail,
                status,
            } => {
                // The detached saver lands after the turn; show what it wrote above the
                // composer until the next turn clears it.
                self.ui
                    .push_memory_notice_with_detail(&name, detail.as_deref(), status.as_str());
            }
            harness_core::AgentEvent::NoteSaved {
                name,
                detail,
                status,
            } => {
                self.ui
                    .push_note_notice_with_detail(&name, detail.as_deref(), status.as_str());
            }
            harness_core::AgentEvent::ToolExecuting { name, arguments } => {
                self.handle_tool_executing(name, arguments);
            }
            harness_core::AgentEvent::ToolOutput { name, chunk } => {
                // The tail under the running call; `todo_list` streams here too,
                // like every other tool — its card is a conversation entry now.
                self.ui.push_tool_output_for(&name, &chunk);
            }
            harness_core::AgentEvent::ToolExecuted {
                name,
                is_error,
                output,
                elapsed_secs,
            } => {
                self.handle_tool_executed(name, is_error, output, elapsed_secs);
            }
            harness_core::AgentEvent::Interrupted {
                text,
                reasoning,
                partial,
            } => {
                self.handle_interrupted(text, reasoning, partial);
            }
            harness_core::AgentEvent::Steered { text } => {
                self.handle_steered(&text);
            }
            // Persistent Work interim reports: shown as progress notices
            // while the turn stays open (they are not final replies).
            harness_core::AgentEvent::PersistentMessage { text } => {
                self.ui.emit_above(&format!("💬 {text}"));
            }
            harness_core::AgentEvent::PersistentHint { text } => {
                self.ui.emit_above(&format!("∞ {text}"));
            }
            harness_core::AgentEvent::CompactionStarted { forced, background } => {
                // Keep compacting flag live for TUI animation and composer queueing.
                self.compacting
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                // Background (automatic) folds are silent: no spinner row, no
                // summary turn in the transcript. Only an explicit `/compact`
                // or an urgent preflight fold — one the turn visibly waits
                // for — shows the compaction line.
                if !background {
                    self.ui.start_compaction(forced);
                }
            }
            harness_core::AgentEvent::CompactionFinished {
                folded,
                error,
                background,
            } => {
                self.handle_compaction_finished(folded, error, background);
            }
            harness_core::AgentEvent::MemoryPassStarted { model } => {
                self.ui.start_memory_distillation(&model);
            }
            harness_core::AgentEvent::MemoryPassFinished { .. } => {
                self.ui.finish_memory_distillation();
            }
            // The TUI surfaces images through the tool rows that produced them; the
            // registry itself is for the web UI's artifact list.
            harness_core::AgentEvent::ArtifactRecorded { .. } => {}
            harness_core::AgentEvent::SubagentStarted { id, goal, .. } => {
                self.ui.start_delegate_task(&id, &goal);
            }
            harness_core::AgentEvent::SubagentProgress {
                id,
                activity,
                detail,
            } => {
                let label = match detail {
                    Some(d) if !d.trim().is_empty() => format!("{activity} · {}", d.trim()),
                    _ => activity,
                };
                self.ui.update_delegate_task(&id, &label);
            }
            harness_core::AgentEvent::SubagentFinished { id, ok, summary } => {
                self.ui.finish_delegate_task_with_result(&id, ok, &summary);
                if self.ui.is_tui_mode() {
                    let mut tools = self
                        .in_flight_tools
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if !tools.iter().any(|t| {
                        t.is_subagent_finished()
                            && t.call_formatted
                                == if ok {
                                    "↳ Subagent finished"
                                } else {
                                    "↳ Subagent failed"
                                }
                            && t.output == summary
                    }) {
                        tools.push(TurnProcessItem::subagent_finished(ok, summary));
                    }
                }
            }
        }
    }

    fn settle_reasoning_for_next_step(&self) {
        if self.ui.is_tui_mode() {
            if let Some((reasoning, secs)) = self.ui.take_live_reasoning_with_duration() {
                self.in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(TurnProcessItem::thinking_with_duration(reasoning, secs));
            }
        } else {
            self.ui.finish_reasoning();
        }
    }

    fn handle_tool_executing(&self, name: String, arguments: serde_json::Value) {
        self.settle_reasoning_for_next_step();
        if self.ui.is_tui_mode() {
            if let Some(prose) = self.ui.take_live_content() {
                self.in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(TurnProcessItem::assistant_text(prose));
            }
        } else {
            self.ui.clear_live_content();
        }
        // A todo call reads as the task it acts on, not as the arguments it was sent.
        let call_fmt = if name == "todo_list" {
            todo::format_call(&arguments, &self.todo_scope)
        } else {
            format_tool_call(&name, &arguments)
        };
        let diff_lines = if is_diff_or_write_tool(&name) {
            extract_tool_diff(&name, &arguments)
        } else {
            Vec::new()
        };
        let diff_counts = Some(crate::commands::chat::render::count_diff_lines(&diff_lines));
        {
            self.ui.begin_block(OutputBlockKind::Tool);
            // The call goes into the live region the instant it is invoked, so a slow tool is
            // visible while it runs; `ToolExecuted` below finalizes the same line into the
            // transcript with its verdict.
            self.ui.start_activity(&call_fmt, &name, &arguments);
            if is_pty_tool(&name) {
                self.ui.begin_pty_activity(&name, &arguments);
            }
            self.in_flight_tools
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(TurnProcessItem {
                    tool_name: name.clone(),
                    call_formatted: call_fmt,
                    result_formatted: String::new(),
                    diff_lines,
                    output: String::new(),
                    output_dropped: 0,
                    arguments: Some(arguments),
                    duration_secs: None,
                    is_error: false,
                    diff_counts,
                });
        }
    }

    fn handle_tool_executed(
        &self,
        name: String,
        is_error: bool,
        output: String,
        elapsed_secs: f32,
    ) {
        if name == "todo_list" {
            // Refresh the session snapshot (discarded for display now — the card
            // shows the list); keep the snapshot plumbing warm for other hosts.
            todo::refresh_panel(&self.ui, &self.todo_scope);
        }
        // The event carries this call's own measured time. The activity clock is only a
        // fallback for routes that report none (remote hydration of a finished call):
        // one shared clock reset by the last parallel start is what made batches read 0.0s.
        let elapsed_secs = if elapsed_secs > 0.0 {
            Some(elapsed_secs)
        } else {
            self.ui.activity_elapsed_secs_for(&name)
        };
        self.ui.finish_activity(&name);
        if is_pty_tool(&name) {
            self.ui.record_pty_output(&name, is_error, &output);
        }
        let status = if is_error {
            " (failed)".red().to_string()
        } else {
            " (success)".green().to_string()
        };
        // Precompute outside the lock: both depend only on (name, is_error,
        // output), never on locked state. Holding `in_flight_tools` across
        // formatting (incl. possible JSON parses) stalls every frame that
        // clones the vec to render.
        let pre_result = format_tool_result_for(Some(&name), is_error, &output);
        let (pre_bounded, pre_dropped) = bounded_tool_output_for(Some(&name), &output);
        let (line, diff_to_show) = {
            let mut tools = self
                .in_flight_tools
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // When multiple tool calls run in parallel, in_flight_tools holds all of them.
            // Match the first in-flight tool call that hasn't received a verdict yet,
            // preserving call order. Using tools.last_mut() repeatedly updated the last
            // tool in the batch, appending duplicate verdicts and printing it multiple times.
            // Prefer the pending call with this name: parallel completions need not land
            // in call order, and stamping the wrong row would put this call's duration
            // (and verdict) on a sibling instead.
            let target_idx = tools
                .iter()
                .position(|it| {
                    it.tool_name == name
                        && !is_non_tool_event(&it.call_formatted)
                        && !has_verdict(&it.call_formatted)
                })
                .or_else(|| {
                    tools.iter().position(|it| {
                        !is_non_tool_event(&it.call_formatted) && !has_verdict(&it.call_formatted)
                    })
                });
            let target = target_idx.and_then(|idx| tools.get_mut(idx));
            if let Some(item) = target {
                item.call_formatted.push_str(&status);
                item.result_formatted = pre_result;
                item.output = pre_bounded;
                item.output_dropped = pre_dropped;
                item.is_error = is_error;
                item.duration_secs = elapsed_secs;
                // The classic emit path below is the only consumer of the
                // cloned diff; in TUI mode the items render from the vec
                // itself, so cloning up to 2000 lines per completion was
                // pure waste.
                let diff = if !is_error && !self.ui.is_tui_mode() && is_diff_or_write_tool(&name) {
                    item.diff_lines.clone()
                } else {
                    Vec::new()
                };
                (item.call_formatted.clone(), diff)
            } else {
                (
                    format_tool_result_for(Some(&name), is_error, &output),
                    Vec::new(),
                )
            }
        };
        if self.ui.is_tui_mode() {
            self.ui.notify_tui();
            return;
        }
        self.ui.emit_above(&line);
        // Tool/diff output is always capped at 10 lines by default (expandable for detail);
        // `display.block_limit` controls thinking blocks instead.
        // `todo_list` reads as a checklist in the transcript, not raw `[id] status`
        // lines: same glyphs the TUI card uses (core `TodoStatus::glyph`).
        let live_output = if name == "todo_list" && !is_error {
            todo::format_result_lines(&output)
        } else {
            format_live_tool_output(Some(&name), is_error, &output, Some(10))
        };
        for out_line in live_output {
            self.ui.emit_above(&out_line);
        }
        if !diff_to_show.is_empty() {
            self.ui.emit_above(&diff_to_show.join("\n"));
        }
    }

    fn handle_interrupted(&self, text: String, reasoning: String, partial: String) {
        let shown = clean_user_query_for_transcript(&text);
        // The reasoning produced before the cut is already in the live region; settle it so
        // it stays on screen instead of disappearing when the next call starts.
        self.settle_reasoning_for_next_step();
        let tool_count;
        if self.ui.is_tui_mode() {
            let prose = self.ui.take_live_content();
            {
                let mut tools = self
                    .in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(prose) = prose {
                    if !prose.trim().is_empty() {
                        tools.push(TurnProcessItem::assistant_text(prose));
                    }
                } else if !partial.trim().is_empty() {
                    tools.push(TurnProcessItem::assistant_text(&partial));
                }
                if !tools
                    .iter()
                    .any(|t| t.is_user_message() && t.output == shown)
                {
                    tools.push(TurnProcessItem::user_message(&shown));
                }
                tool_count = tools.len();
            }
            self.ui.notify_tui();
        } else {
            // Reply text is not streamed live, so the part the model had written would go
            // unseen. Show it now, before the user's line that cut it off.
            if !partial.trim().is_empty() {
                self.ui.begin_block(OutputBlockKind::Reply);
                self.ui.emit_above(&format!(
                    "{}\n{}",
                    LUNA_LABEL.bold().green(),
                    partial.trim_end()
                ));
            }
            // The agent has already appended this as a user turn; echo it in the same place a
            // normally submitted line appears.
            self.ui.begin_block(OutputBlockKind::User);
            self.ui
                .emit_above(&right_aligned_user_message(&shown, get_terminal_width()));
            tool_count = self
                .in_flight_tools
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len();
        }
        self.interruptions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(turn::InterruptNotice {
                text: shown,
                reasoning,
                partial,
                tool_count,
                at: std::time::Instant::now(),
            });
    }

    fn handle_steered(&self, text: &str) {
        // Harness-owned resume steers (background job/subagent finished) carry a
        // sentinel prefix: `clean_user_query_for_transcript` drops them on replay,
        // and the completion's own notice card already told the user. Rendering
        // the full payload as a steer card would duplicate that notice with the
        // entire output tail. The model still receives the steer text.
        if is_harness_resume_steer(text) {
            return;
        }
        self.settle_reasoning_for_next_step();
        // Display text is cleaned at `user_message` construction; dedupe against
        // the cleaned form too, or a repeat steer would stack a second card.
        let shown = clean_user_query_for_transcript(text);
        let steer = format!("Steer: {shown}");
        let line = format!(
            "{} Delivered steer into turn: {}",
            "⏩".cyan().bold(),
            shown
        );
        let mut tools = self
            .in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !tools
            .iter()
            .any(|t| t.is_user_message() && (t.output == text || t.output == steer))
        {
            tools.push(TurnProcessItem::user_message(steer));
        }
        self.ui.emit_above(&line);
    }

    fn handle_compaction_finished(
        &self,
        folded: Option<harness_core::CompactionNotice>,
        error: Option<String>,
        background: bool,
    ) {
        self.compacting
            .store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(err) = error {
            self.ui.finish_compaction();
            if !background {
                self.ui
                    .set_transient_error(Some(format!("Compaction failed: {err}")));
            }
        } else if let Some(notice) = folded {
            // A background (automatic) fold still rewrites the stored
            // transcript, so the panel must resync — but the summary text
            // itself is not surfaced as a turn: `apply_compaction_completed`
            // appends it whenever a result is taken, so only hand it a
            // result when the fold was visible (explicit `/compact` or an
            // urgent preflight the turn waited for). The fold kind comes from
            // the event itself, never from the spinner row: a resync or live
            // state reset can clear the row while the fold is still running,
            // and an explicit `/compact` must still show its summary.
            if !background {
                self.ui.finish_compaction_with_result(notice.clone());
            } else {
                self.ui.finish_compaction();
            }
            self.ui.defer_context_drop();
        } else {
            self.ui.finish_compaction();
        }
    }
}
