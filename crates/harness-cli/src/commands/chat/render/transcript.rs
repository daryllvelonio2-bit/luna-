use std::time::Duration;

use colored::Colorize;
use harness_core::{Message, Role, StoredMessage, ToolCall, TurnToolCall};

use super::blocks::{reasoning_rows, right_aligned_user_message, truncate_to_cells, LUNA_LABEL};
use super::diff::{extract_tool_diff_no_disk, is_diff_or_write_tool};
use super::notices::{BACKGROUND_JOB_RESUME_PREFIX, BACKGROUND_SUBAGENT_RESUME_PREFIX};
use super::results::{format_process_header_for_width, format_tool_result_for};
use super::tools::format_tool_call;

/// Synthetic `tool_name` for settled reasoning segments stored chronologically in `tool_items`.
pub const THINKING_TOOL_NAME: &str = "__thinking__";

/// Synthetic `tool_name` for intermediate assistant prose emitted before a tool call.
pub const ASSISTANT_TEXT_TOOL_NAME: &str = "__assistant_text__";

/// Synthetic `tool_name` for user messages injected/steered into an active turn.
pub const USER_MESSAGE_TOOL_NAME: &str = "__user_message__";

/// Synthetic `tool_name` for a subagent finish notice shown in the transcript.
pub const SUBAGENT_FINISHED_TOOL_NAME: &str = "__subagent_finished__";

/// Synthetic `tool_name` for a background-job finish notice shown in the
/// transcript (same plain arrow design as subagent finishes).
pub const JOB_FINISHED_TOOL_NAME: &str = "__job_finished__";

/// Synthetic `tool_name` for a compaction checkpoint shown in the transcript:
/// the summary row the store kept when older turns were folded for the model.
/// It stands where the fold happened; the folded turns themselves remain
/// visible above it.
pub const COMPACTION_TOOL_NAME: &str = "__compaction__";

/// Formatted tool execution lines for a single tool call (or chronological process event) within a turn's process.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnProcessItem {
    pub tool_name: String,
    pub call_formatted: String,
    pub result_formatted: String,
    pub diff_lines: Vec<String>,
    /// A bounded copy of what the call printed, kept so Ctrl+O / TUI cards can show it after the
    /// live tail is gone. Bounded because a transcript lives for the whole session.
    pub output: String,
    /// Lines dropped from the front of `output` when it was bounded.
    pub output_dropped: usize,
    /// Raw structured tool arguments when known (used by the TUI card renderer).
    pub arguments: Option<serde_json::Value>,
    /// Elapsed seconds for this thinking phase or tool execution when measured live.
    pub duration_secs: Option<f32>,
    /// Whether the tool execution returned an error.
    pub is_error: bool,
    /// Cached `(added, deleted)` counts for `diff_lines`, computed once
    /// when the diff was extracted. `None` means "not computed yet" —
    /// `item_diff_counts` falls back to counting/extraction. Caching avoids
    /// re-running diff extraction on every replay, footer render, and
    /// compaction pre/post sum.
    pub diff_counts: Option<(usize, usize)>,
}

impl TurnProcessItem {
    /// Construct a chronological reasoning segment stored inline alongside tool calls.
    pub fn thinking(text: impl Into<String>) -> Self {
        Self::thinking_with_duration(text, None)
    }

    /// Construct a chronological reasoning segment with its measured elapsed duration.
    pub fn thinking_with_duration(text: impl Into<String>, duration_secs: Option<f32>) -> Self {
        Self {
            tool_name: THINKING_TOOL_NAME.to_string(),
            call_formatted: "💭 Thinking".to_string(),
            result_formatted: String::new(),
            diff_lines: Vec::new(),
            output: text.into(),
            output_dropped: 0,
            arguments: None,
            duration_secs,
            is_error: false,
            diff_counts: None,
        }
    }

    /// Construct an intermediate assistant prose segment emitted before a tool call.
    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self {
            tool_name: ASSISTANT_TEXT_TOOL_NAME.to_string(),
            call_formatted: "💭 Reply".to_string(),
            result_formatted: String::new(),
            diff_lines: Vec::new(),
            output: text.into(),
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }
    }

    /// Construct an injected user message card emitted into an active turn.
    ///
    /// Display text is cleaned ([`clean_user_query_for_transcript`]): a steered /
    /// interrupted message carrying an attached image arrives with its base64 data
    /// URL, which must never dump as thousands of transcript lines. Cleaning here —
    /// the single construction funnel for steer/interrupt/drawer cards — keeps
    /// `output` display-safe while the raw text still goes to the model.
    pub fn user_message(text: impl Into<String>) -> Self {
        let content = clean_user_query_for_transcript(text.into().as_str());
        Self {
            tool_name: USER_MESSAGE_TOOL_NAME.to_string(),
            call_formatted: format!("👤 {}", content.trim()),
            result_formatted: "✓ delivered".to_string(),
            diff_lines: Vec::new(),
            output: content,
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }
    }

    /// Whether this item represents an inline reasoning segment rather than a tool call.
    pub fn is_thinking(&self) -> bool {
        self.tool_name == THINKING_TOOL_NAME
    }

    /// Whether this item represents intermediate assistant prose rather than a tool call.
    pub fn is_assistant_text(&self) -> bool {
        self.tool_name == ASSISTANT_TEXT_TOOL_NAME
    }

    /// Whether this item represents an injected/steered user message rather than a tool call.
    pub fn is_user_message(&self) -> bool {
        self.tool_name == USER_MESSAGE_TOOL_NAME
    }

    /// Construct the finished-subagent notice card: `↳ General finished · <goal>`
    /// title over the child's bounded output. The title lives in
    /// `call_formatted`, the preview body in `output`.
    pub fn subagent_finished(ok: bool, summary: impl Into<String>) -> Self {
        Self::subagent_finished_titled(ok, None, summary)
    }

    pub fn subagent_finished_titled(
        ok: bool,
        agent: Option<String>,
        summary: impl Into<String>,
    ) -> Self {
        let agent = agent
            .map(|a| {
                let a = a.trim();
                if a.is_empty() {
                    "General".to_string()
                } else {
                    a.to_string()
                }
            })
            .unwrap_or_else(|| "General".to_string());
        let title = if ok {
            format!("↳ {agent} finished")
        } else {
            format!("↳ {agent} failed")
        };
        Self {
            tool_name: SUBAGENT_FINISHED_TOOL_NAME.to_string(),
            call_formatted: title,
            result_formatted: String::new(),
            diff_lines: Vec::new(),
            output: summary.into(),
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: !ok,
            diff_counts: None,
        }
    }

    /// Whether this item is a finished-subagent notice.
    pub fn is_subagent_finished(&self) -> bool {
        self.tool_name == SUBAGENT_FINISHED_TOOL_NAME
    }

    /// Construct the finished-background-job notice: `↳ [background job
    /// finished] <status> — <command>` title over the output tail. `failed`
    /// is true unless the status reads completed/success.
    pub fn job_finished(
        id: &str,
        status: &str,
        command: &str,
        output_tail: impl Into<String>,
    ) -> Self {
        let failed = !(status.starts_with("completed") || status.starts_with("success"));
        let cmd = command.trim();
        let cmd_line = cmd.lines().find(|l| !l.trim().is_empty()).unwrap_or(cmd);
        let id_suffix = if id.trim().is_empty() {
            String::new()
        } else {
            format!(" ({})", id.trim())
        };
        let title = if cmd_line.is_empty() {
            format!("↳ [background job finished] {status}{id_suffix}")
        } else {
            format!("↳ [background job finished] {status} — {cmd_line}{id_suffix}")
        };
        Self {
            tool_name: JOB_FINISHED_TOOL_NAME.to_string(),
            call_formatted: title,
            result_formatted: String::new(),
            diff_lines: Vec::new(),
            output: output_tail.into(),
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: failed,
            diff_counts: None,
        }
    }

    /// Whether this item is a finished-background-job notice.
    pub fn is_job_finished(&self) -> bool {
        self.tool_name == JOB_FINISHED_TOOL_NAME
    }

    /// Construct a compaction checkpoint marker: `⊘ Context compacted` header
    /// over the summary text the model kept. Renderers show it collapsed to
    /// the header (expanded reveals the summary body).
    pub fn compaction(summary: impl Into<String>) -> Self {
        Self {
            tool_name: COMPACTION_TOOL_NAME.to_string(),
            call_formatted: "⊘ Context compacted".to_string(),
            result_formatted: String::new(),
            diff_lines: Vec::new(),
            output: summary.into(),
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }
    }

    /// Whether this item is a compaction checkpoint.
    pub fn is_compaction(&self) -> bool {
        self.tool_name == COMPACTION_TOOL_NAME
    }
}

/// How many lines of a finished tool's output the transcript retains for Ctrl+O.
pub(crate) const MAX_RETAINED_OUTPUT_LINES: usize = 40;

/// Hard cap on retained output characters, so a single-line payload cannot pin megabytes.
pub(crate) const MAX_RETAINED_OUTPUT_CHARS: usize = 8 * 1024;

fn format_memory_search_display(val: &serde_json::Value) -> Option<String> {
    let results = val.get("results").and_then(|r| r.as_array());
    let notes = val.get("notes").and_then(|n| n.as_array());
    if results.is_none() && notes.is_none() {
        return None;
    }
    let mut lines = Vec::new();
    if let Some(recs) = results {
        for r in recs {
            let subj = r.get("subject").and_then(|s| s.as_str()).unwrap_or("");
            let obj = r.get("object").and_then(|o| o.as_str()).unwrap_or("");
            if !subj.is_empty() && !obj.is_empty() {
                lines.push(format!("• [Memory] {subj}: {obj}"));
            } else if let Some(txt) = r.get("text").and_then(|t| t.as_str()) {
                let first = txt.lines().next().unwrap_or(txt);
                lines.push(format!("• [Memory] {first}"));
            }
        }
    }
    if let Some(note_arr) = notes {
        for n in note_arr {
            let title = n
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or("Untitled");
            let summary = n
                .get("summary_pointer")
                .and_then(|s| s.as_str())
                .unwrap_or("");
            if !summary.is_empty() && summary != title {
                lines.push(format!("• [Note] \"{title}\" — {summary}"));
            } else {
                lines.push(format!("• [Note] \"{title}\""));
            }
        }
    }
    if lines.is_empty() {
        let q = val.get("query").and_then(|q| q.as_str()).unwrap_or("");
        if !q.is_empty() {
            lines.push(format!("No memories or notes found for \"{q}\"."));
        } else {
            lines.push("0 memories or notes found.".to_string());
        }
    }
    Some(lines.join("\n"))
}

/// Keep the newest lines of a tool result, plus a count of what was dropped.
///
/// The end of a build or test run is where the verdict is; the beginning is already represented by
/// [`format_tool_result`]'s first-line summary.
pub fn bounded_tool_output_for(tool_name: Option<&str>, output: &str) -> (String, usize) {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return (String::new(), 0);
    }

    if tool_name == Some("memory_search") || trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(formatted) = format_memory_search_display(&val) {
                return (formatted, 0);
            }
        }
    }

    let is_shell = tool_name
        .map(|t| {
            matches!(t, "terminal" | "shell" | "bash" | "exec" | "pty")
                || super::tools::is_pty_tool(t)
        })
        .unwrap_or(false);

    if !is_shell && (trimmed.starts_with('{') || trimmed.starts_with('[')) {
        let lines: Vec<&str> = trimmed.lines().collect();
        let end = lines.len().min(MAX_RETAINED_OUTPUT_LINES);
        let mut kept = lines[..end].join("\n");
        let dropped = lines.len() - end;
        if kept.len() > MAX_RETAINED_OUTPUT_CHARS {
            let mut cut = MAX_RETAINED_OUTPUT_CHARS;
            while cut > 0 && !kept.is_char_boundary(cut) {
                cut -= 1;
            }
            kept = kept[..cut].to_string();
        }
        return (kept, dropped);
    }

    let lines: Vec<&str> = trimmed.lines().collect();
    let start = lines.len().saturating_sub(MAX_RETAINED_OUTPUT_LINES);
    let mut kept = lines[start..].join("\n");
    let mut dropped = start;

    if kept.len() > MAX_RETAINED_OUTPUT_CHARS {
        // Trim from the front on a character boundary: the tail is what matters.
        let mut cut = kept.len() - MAX_RETAINED_OUTPUT_CHARS;
        while cut < kept.len() && !kept.is_char_boundary(cut) {
            cut += 1;
        }
        dropped += kept[..cut].matches('\n').count();
        kept = kept[cut..].to_string();
    }

    (kept, dropped)
}

/// Measured facts about one finished turn, rendered as the dimmed footer
/// under its reply (`8:46:12pm → 8:47:03pm · 51.0s · 13.5k tok (↑12.1k ↓1.4k)
/// · 5 rounds · avg 10.2s/round · 3 tools · avg 1.8s/tool · 27.4 tok/s`).
///
/// Every field is optional-by-construction: unknown is `None`, never `0`.
/// A cancelled turn knows its clock but not its tokens; a replayed turn
/// knows neither and carries no `TurnStats` at all. Invariant: a present
/// `TurnStats` with `duration == 0` and no times is a replay artefact and
/// renders nothing (guarded in [`format_turn_footer`] and the TUI footer).
#[derive(Clone, Debug, PartialEq)]
pub struct TurnStats {
    pub started_at: Option<chrono::DateTime<chrono::Local>>,
    pub finished_at: Option<chrono::DateTime<chrono::Local>>,
    pub duration: Duration,
    /// `None` = provider reported nothing (not zero).
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub cached_tokens: Option<u32>,
    /// Completed model calls in the turn (`TurnOutcome::model_calls`).
    pub rounds: Option<u32>,
    /// Model-call resends after retryable failures. `0` stays hidden; the
    /// legacy default for replayed/hand-built stats is also zero.
    pub model_retries: u32,
    /// Tool calls that ran, counted from the turn's process items.
    pub tool_count: usize,
    /// Sum of measured per-item tool durations (live items only).
    pub tool_time: Duration,
    /// Priced cost for this turn in USD, captured at settle from the
    /// configured price table. `None` means pricing is unknown (or usage
    /// was not reported): the footer hides it rather than claiming $0.
    pub cost_usd: Option<f64>,
}

impl TurnStats {
    /// Total tokens when both halves are known; prompt-only turns still get
    /// a total so the footer never shows a split without a sum.
    ///
    /// A reported `0` counts as unknown, not a sum: the remote settle path
    /// wraps the wire `u32`s in `Some(..)` unconditionally, where `0` is the
    /// unreported default (the same convention `cached_tokens`/`rounds`
    /// already apply there). Without this, an unreported turn renders a fake
    /// `0 tok` instead of honouring "unknown is `None`, never `0`".
    pub fn total_tokens(&self) -> Option<u32> {
        match (self.prompt_tokens, self.completion_tokens) {
            (Some(p), Some(c)) => {
                let total = p.saturating_add(c);
                (total > 0).then_some(total)
            }
            (Some(p), None) => (p > 0).then_some(p),
            (None, Some(c)) => (c > 0).then_some(c),
            (None, None) => None,
        }
    }

    /// Completion tokens per second of wall time. Completion-only is the
    /// honest generation rate: prompt tokens are prefill, and wall time
    /// includes tool execution, so a total-based rate would mislead.
    /// Guards match the TUI footer's long-standing rule: no rate below
    /// 50ms (noise) or with zero completion tokens.
    pub fn tokens_per_second(&self) -> Option<f64> {
        let secs = self.duration.as_secs_f64();
        let completion = self.completion_tokens?;
        if secs <= 0.05 || completion == 0 {
            return None;
        }
        Some(completion as f64 / secs)
    }

    /// Wall time split evenly across rounds, when the round count is known.
    pub fn avg_per_round(&self) -> Option<Duration> {
        let rounds = self.rounds?;
        if rounds == 0 || self.duration.is_zero() {
            return None;
        }
        Some(self.duration / rounds)
    }

    /// Measured tool time split evenly across tool calls.
    pub fn avg_per_tool(&self) -> Option<Duration> {
        if self.tool_count == 0 || self.tool_time.is_zero() {
            return None;
        }
        Some(self.tool_time / self.tool_count as u32)
    }

    /// Cached share of prompt tokens, only when the provider reported cache
    /// and it is a real subset. `0.0` with `cached == 0` means "reported
    /// none cached" and is hidden by the formatter, never shown as a fake.
    pub fn cached_share(&self) -> Option<f64> {
        let prompt = self.prompt_tokens?;
        let cached = self.cached_tokens?;
        if prompt == 0 || cached == 0 || cached > prompt {
            return None;
        }
        Some(cached as f64 / prompt as f64)
    }
}

/// One part of a turn-stats footer. The classic REPL joins parts with
/// ` · ` into one dimmed line; the TUI maps each part to a span with its
/// own colour (diff counts stay green/red). Keeping the parts in one place
/// is what stops the two footers from drifting apart.
#[derive(Clone, Debug, PartialEq)]
pub enum FooterPart {
    /// `8:46:12pm → 8:47:03pm` (date-prefixed when the turn crosses midnight).
    TimeRange(String),
    /// `51.0s` / `1m 12s`.
    Duration(String),
    /// `13.5k tok` — prompt + completion.
    TotalTokens(String),
    /// `↑12.1k` prompt tokens.
    PromptTokens(String),
    /// `↓1.4k` completion tokens.
    CompletionTokens(String),
    /// `38% cached` — only when cache reads were reported and > 0.
    CachedShare(String),
    /// `5 rounds` and, when retries occurred, `2 retries`.
    Rounds(u32),
    /// `2 retries` — only for a positive count.
    Retries(u32),
    /// `avg 10.2s/round`.
    AvgPerRound(String),
    /// `3 tools`.
    ToolCount(usize),
    /// `avg 1.8s/tool`.
    AvgPerTool(String),
    /// `27.4 tok/s` — completion-only generation rate.
    TokensPerSecond(f64),
    /// `$0.0123` — only when the model's price is known.
    Cost(f64),
}

impl FooterPart {
    /// The plain-text form used by the classic REPL footer line.
    pub fn as_text(&self) -> String {
        match self {
            FooterPart::TimeRange(s)
            | FooterPart::Duration(s)
            | FooterPart::TotalTokens(s)
            | FooterPart::PromptTokens(s)
            | FooterPart::CompletionTokens(s)
            | FooterPart::CachedShare(s)
            | FooterPart::AvgPerRound(s)
            | FooterPart::AvgPerTool(s) => s.clone(),
            FooterPart::Rounds(n) => {
                if *n == 1 {
                    "1 round".to_string()
                } else {
                    format!("{n} rounds")
                }
            }
            FooterPart::Retries(n) => {
                if *n == 1 {
                    "1 retry".to_string()
                } else {
                    format!("{n} retries")
                }
            }
            FooterPart::ToolCount(n) => {
                if *n == 1 {
                    "1 tool".to_string()
                } else {
                    format!("{n} tools")
                }
            }
            FooterPart::TokensPerSecond(tps) => format!("{tps:.1} tok/s"),
            FooterPart::Cost(cost) => format!("${cost:.4}"),
        }
    }
}

/// Short token count for footers: `999`, `1.0k`, `12.3k`, `1.2M`.
///
/// Sub-10k counts stay exact — that is where digits still matter. This is
/// the footer surface's one formatter (the status line's `humanize_tokens`
/// keeps its own `K`/`M` dialect for the composer gauge).
pub fn humanize_footer_tokens(count: u32) -> String {
    if count >= 1_000_000 {
        let m = count as f64 / 1_000_000.0;
        if count.is_multiple_of(1_000_000) {
            format!("{}M", count / 1_000_000)
        } else {
            let rounded = (m * 10.0).round() / 10.0;
            if rounded.fract() == 0.0 {
                format!("{}M", rounded as u64)
            } else {
                format!("{:.1}M", rounded)
            }
        }
    } else if count >= 10_000 {
        let k = count as f64 / 1_000.0;
        if k >= 100.0 || count.is_multiple_of(1_000) {
            format!("{}k", k.round() as u64)
        } else {
            let rounded = (k * 10.0).round() / 10.0;
            if rounded.fract() == 0.0 {
                format!("{}k", rounded as u64)
            } else {
                format!("{:.1}k", rounded)
            }
        }
    } else {
        count.to_string()
    }
}

/// Compact duration for footer parts: `0.4s`, `51.0s`, `1m 12s`.
pub fn format_footer_duration(dur: Duration) -> String {
    let secs = dur.as_secs_f64();
    if dur.as_secs() >= 60 {
        super::notices::format_elapsed_secs(dur.as_secs())
    } else if secs < 10.0 {
        format!("{secs:.1}s")
    } else {
        format!("{secs:.0}s")
    }
}

/// `8:46:12pm` local clock time.
fn format_clock(t: chrono::DateTime<chrono::Local>) -> String {
    t.format("%-I:%M:%S%p").to_string().to_lowercase()
}

/// The ordered parts of a turn's stats footer, or empty when there is
/// nothing honest to show (replayed artefact: zero duration, no times,
/// no tokens). Zero-guards live here so both surfaces inherit them:
/// no tok/s under 50ms or with zero completion, no averages over zero
/// rounds/tools, no cached share unless cache reads were reported.
pub fn turn_footer_parts(stats: &TurnStats) -> Vec<FooterPart> {
    let mut parts = Vec::new();
    let has_times = stats.started_at.is_some() || stats.finished_at.is_some();
    let has_tokens = stats.total_tokens().is_some();
    if !has_times && stats.duration.is_zero() && !has_tokens {
        return parts;
    }

    if let (Some(start), Some(finish)) = (stats.started_at, stats.finished_at) {
        let range = if start.date_naive() != finish.date_naive() {
            format!(
                "{} → {}",
                start
                    .format("%b %-d %-I:%M:%S%p")
                    .to_string()
                    .to_lowercase(),
                format_clock(finish)
            )
        } else {
            format!("{} → {}", format_clock(start), format_clock(finish))
        };
        parts.push(FooterPart::TimeRange(range));
    } else if let Some(start) = stats.started_at {
        parts.push(FooterPart::TimeRange(format_clock(start)));
    }

    if !stats.duration.is_zero() {
        parts.push(FooterPart::Duration(format_footer_duration(stats.duration)));
    }

    if let Some(total) = stats.total_tokens() {
        parts.push(FooterPart::TotalTokens(format!(
            "{} tok",
            humanize_footer_tokens(total)
        )));
    }
    if let Some(prompt) = stats.prompt_tokens.filter(|n| *n > 0) {
        parts.push(FooterPart::PromptTokens(format!(
            "↑{}",
            humanize_footer_tokens(prompt)
        )));
    }
    if let Some(completion) = stats.completion_tokens.filter(|n| *n > 0) {
        parts.push(FooterPart::CompletionTokens(format!(
            "↓{}",
            humanize_footer_tokens(completion)
        )));
    }
    if let Some(share) = stats.cached_share() {
        parts.push(FooterPart::CachedShare(format!(
            "{}% cached",
            (share * 100.0).round() as u32
        )));
    }
    if let Some(rounds) = stats.rounds.filter(|n| *n > 0) {
        parts.push(FooterPart::Rounds(rounds));
    }
    if stats.model_retries > 0 {
        parts.push(FooterPart::Retries(stats.model_retries));
    }
    if let Some(avg) = stats.avg_per_round() {
        parts.push(FooterPart::AvgPerRound(format!(
            "avg {}/round",
            format_footer_duration(avg)
        )));
    }
    if stats.tool_count > 0 {
        parts.push(FooterPart::ToolCount(stats.tool_count));
    }
    if let Some(avg) = stats.avg_per_tool() {
        parts.push(FooterPart::AvgPerTool(format!(
            "avg {}/tool",
            format_footer_duration(avg)
        )));
    }
    if let Some(tps) = stats.tokens_per_second() {
        parts.push(FooterPart::TokensPerSecond(tps));
    }
    if let Some(cost) = stats.cost_usd.filter(|c| c.is_finite() && *c >= 0.0) {
        parts.push(FooterPart::Cost(cost));
    }
    parts
}

/// The classic REPL's one-line footer: parts joined with ` · `, truncated
/// to the terminal width (the tail drops first — the time range and
/// duration at the front are the parts nobody can recompute).
pub fn format_turn_footer(stats: &TurnStats, width: usize) -> Option<String> {
    let parts = turn_footer_parts(stats);
    if parts.is_empty() {
        return None;
    }
    let joined = parts
        .iter()
        .map(|p| p.as_text())
        .collect::<Vec<_>>()
        .join(" · ");
    if width == 0 || dialoguer::console::measure_text_width(&joined) <= width {
        Some(joined)
    } else {
        Some(super::blocks::truncate_to_cells(&joined, width))
    }
}

/// One completed turn in the chat session, holding its query, intermediate reasoning, tool calls, and final reply.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnRecord {
    pub user_query: String,
    pub reasoning: Option<String>,
    pub tools: Vec<TurnToolCall>,
    pub tool_items: Vec<TurnProcessItem>,
    pub duration: Duration,
    pub reply: String,
    /// Output of a slash command (not a model turn): drawn verbatim, dismissed with Esc.
    pub command_output: bool,
    /// Measured turn facts for the stats footer. `None` for replayed
    /// history, slash output, and subagent spawn cards — those render no
    /// footer rather than inventing zeros.
    pub stats: Option<TurnStats>,
}

/// Extract user guidance from an out-of-band user message envelope.
pub(crate) fn extract_out_of_band_steer(content: &str) -> Option<String> {
    const START_TAG: &str = "[OUT-OF-BAND USER MESSAGE";
    const END_TAG: &str = "[/OUT-OF-BAND USER MESSAGE]";
    let start_pos = content.find(START_TAG)?;
    let after_start = &content[start_pos..];
    let body_start = if let Some(newline_pos) = after_start.find('\n') {
        start_pos + newline_pos + 1
    } else if let Some(bracket_pos) = after_start.find(']') {
        start_pos + bracket_pos + 1
    } else {
        start_pos + START_TAG.len()
    };
    let body = if let Some(end_pos) = content.find(END_TAG) {
        if end_pos >= body_start {
            &content[body_start..end_pos]
        } else {
            &content[body_start..]
        }
    } else {
        &content[body_start..]
    };
    Some(body.trim().to_string())
}

/// Clean up raw user queries stored in session history for human-readable transcript display.
///
/// Historical user messages stored in SQLite include attached image base64 data URLs
/// (which multimodal models require for vision), plan mode prompt banners, and temp file paths.
/// When replaying or displaying transcripts, these raw payloads must not be dumped as thousands
/// of lines of base64 text into the terminal.
pub fn clean_user_query_for_transcript(raw: &str) -> String {
    if raw.trim().is_empty() {
        return raw.to_string();
    }

    // A turn the harness started for itself is not something the user said. The prompt exists
    // only to carry the completion to the model; the transcript already has the notification.
    let trimmed_start = raw.trim_start();
    if trimmed_start.starts_with(BACKGROUND_JOB_RESUME_PREFIX)
        || trimmed_start.starts_with(BACKGROUND_SUBAGENT_RESUME_PREFIX)
        || trimmed_start.starts_with(harness_core::GOAL_ITERATION_PREFIX)
    {
        return String::new();
    }

    // Collapse the structured iteration-1 goal prompt back to `/goal <objective>` on replay.
    // The prompt is built from `prompts.md`; a checkout that carries CRLF is parsed as LF here.
    let normalized;
    let goal_text = if trimmed_start.contains('\r') {
        normalized = trimmed_start.replace("\r\n", "\n");
        normalized.as_str()
    } else {
        trimmed_start
    };
    if goal_text.starts_with("Autonomous Goal Mode (iteration 1/") {
        if let Some(after_obj) = goal_text.split("\n\nObjective:\n").nth(1) {
            let objective = after_obj
                .split("\n\nExecution contract:")
                .next()
                .unwrap_or(after_obj)
                .trim();
            if !objective.is_empty() {
                return format!("/goal {objective}");
            }
        }
    }

    // 1. Strip plan mode instruction prefix if present
    let mut text = raw;
    if let Some(rest) = text.strip_prefix("[PLAN MODE ACTIVE:") {
        if let Some(end) = rest.find(']') {
            text = rest[end + 1..].trim_start_matches(['\r', '\n']);
        }
    }

    // 2. Strip saved file paths from markers if present: [image: ... saved to ...] -> [image: ...]
    let text = crate::commands::prompt_images::strip_image_saved_paths(text);

    // If there's no data URL, return trimmed text — unless the payload arrived
    // with its `data:` prefix already stripped upstream (mid-turn steer/interrupt
    // submission extracts the base64 body), leaving a bare wrapped-base64 block.
    // Collapse any run of 3+ consecutive bare-base64 lines to a single `[image]`.
    if !text.contains("data:image/") {
        let lines: Vec<&str> = text.lines().collect();
        let mut out: Vec<String> = Vec::with_capacity(lines.len());
        let mut run = 0usize;
        for line in &lines {
            if is_bare_base64_line(line.trim()) {
                run += 1;
                if run == 1 {
                    out.push("[image]".to_string());
                }
            } else {
                run = 0;
                out.push(line.to_string());
            }
        }
        return collapse_blank_lines(&out.join("\n"));
    }

    let has_image_marker = text.contains("[image");

    let mut in_data_url = false;
    let mut out_lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if is_whole_data_url(trimmed) {
            in_data_url = true;
            if !has_image_marker {
                out_lines.push("[image]".to_string());
            }
            continue;
        }

        if in_data_url {
            if is_base64_continuation(trimmed) {
                continue;
            } else {
                in_data_url = false;
            }
        }

        if line.contains("data:image/") {
            out_lines.push(replace_data_urls_in_line(line));
        } else {
            out_lines.push(line.to_string());
        }
    }

    let joined = out_lines.join("\n");
    collapse_blank_lines(&joined)
}

pub(crate) fn is_whole_data_url(trimmed: &str) -> bool {
    let stripped = trimmed.trim_matches(|c: char| "\"'`<>".contains(c));
    stripped.starts_with("data:image/")
        && stripped.contains(";base64,")
        && !stripped.chars().any(char::is_whitespace)
}

pub(crate) fn is_base64_continuation(trimmed: &str) -> bool {
    let stripped = trimmed.trim_matches(|c: char| "\"'`<>".contains(c));
    !stripped.is_empty()
        && stripped.len() >= 4
        && stripped
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
}

/// A long whitespace-free token in the base64 alphabet: one wrapped line of a
/// bare base64 payload whose `data:` prefix was stripped upstream. Run-length
/// gating in the caller (3+ consecutive) keeps single long tokens (hashes, ids)
/// intact as prose.
pub(crate) fn is_bare_base64_line(trimmed: &str) -> bool {
    trimmed.len() >= 40
        && !trimmed.chars().any(char::is_whitespace)
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
}

pub(crate) fn replace_data_urls_in_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find("data:image/") {
        let (before, after_start) = rest.split_at(start);
        out.push_str(before);
        let end = after_start
            .find(char::is_whitespace)
            .unwrap_or(after_start.len());
        let (token, tail) = after_start.split_at(end);
        if token.contains(";base64,") {
            let trimmed = token.trim_end_matches(|c: char| ".,;:!?)'\"`]}".contains(c));
            let punct = &token[trimmed.len()..];
            out.push_str("[image]");
            out.push_str(punct);
        } else {
            out.push_str(token);
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

pub(crate) fn collapse_blank_lines(text: &str) -> String {
    let mut result = Vec::new();
    let mut prev_blank = false;
    for line in text.lines() {
        let is_blank = line.trim().is_empty();
        if is_blank {
            if !prev_blank {
                result.push("");
                prev_blank = true;
            }
        } else {
            result.push(line);
            prev_blank = false;
        }
    }
    result.join("\n").trim().to_string()
}

/// Parse historical stored messages into structured `TurnRecord`s for collapsible rendering.
pub fn parse_turns_from_history(history: &[StoredMessage]) -> Vec<TurnRecord> {
    let mut turns = Vec::new();
    let mut current_query: Option<String> = None;
    let mut current_reasoning: Option<String> = None;
    let mut current_tools: Vec<TurnProcessItem> = Vec::new();
    let mut current_reply: Option<String> = None;

    for stored in history {
        match stored.message.role {
            Role::User => apply_user_message(
                &stored.message,
                &mut turns,
                &mut current_query,
                &mut current_reasoning,
                &mut current_tools,
                &mut current_reply,
            ),
            Role::Assistant => apply_assistant_message(
                &stored.message,
                &mut current_reasoning,
                &mut current_tools,
                &mut current_reply,
            ),
            Role::Tool => apply_tool_message(&stored.message, &mut current_tools),
            Role::System => {
                // A compaction checkpoint (`is_summary` rows only ever arrive
                // via `replay_display`, in seq order where the fold happened):
                // close the open turn, then stand the marker as its own turn.
                if stored.is_summary {
                    let summary = stored
                        .message
                        .content
                        .as_deref()
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if current_query.is_some()
                        || current_reasoning.is_some()
                        || !current_tools.is_empty()
                        || current_reply.is_some()
                    {
                        turns.push(build_turn(
                            current_query.take().unwrap_or_default(),
                            current_reasoning.take(),
                            std::mem::take(&mut current_tools),
                            current_reply.take().unwrap_or_default(),
                        ));
                    }
                    turns.push(build_turn(
                        String::new(),
                        None,
                        vec![TurnProcessItem::compaction(summary)],
                        String::new(),
                    ));
                }
            }
        }
    }

    // A history that opens inside a turn — the replay window landed past the user message that
    // anchors it — still holds Luna's words. Dropping them would leave the resumed session
    // showing nothing at all, so the leftover becomes a turn of its own with no user line.
    if current_query.is_some()
        || current_reasoning.is_some()
        || !current_tools.is_empty()
        || current_reply.is_some()
    {
        turns.push(build_turn(
            current_query.unwrap_or_default(),
            current_reasoning,
            current_tools,
            current_reply.unwrap_or_default(),
        ));
    }

    turns
}

/// One completed turn from the fragments accumulated so far.
fn build_turn(
    user_query: String,
    reasoning: Option<String>,
    tool_items: Vec<TurnProcessItem>,
    reply: String,
) -> TurnRecord {
    TurnRecord {
        user_query,
        reasoning,
        tools: Vec::new(),
        tool_items,
        duration: Duration::ZERO,
        reply,
        command_output: false,
        // Replayed history carries no measured facts: no footer, never zeros.
        stats: None,
    }
}

/// Fold a user message into the turn being built: an out-of-band steer joins the current turn's
/// process, and a real query closes the turn before opening the next one.
fn apply_user_message(
    msg: &Message,
    turns: &mut Vec<TurnRecord>,
    current_query: &mut Option<String>,
    current_reasoning: &mut Option<String>,
    current_tools: &mut Vec<TurnProcessItem>,
    current_reply: &mut Option<String>,
) {
    if let Some(content) = msg.content.as_deref() {
        if is_tool_read_image_message(content) {
            // Pixels attached by `view_image` / `view_artifact` belong to the
            // preceding tool call — keep them folded inside the same turn instead
            // of splitting the process block or showing a fake user prompt box.
            return;
        }
        if let Some(item) = steer_item(content) {
            current_tools.push(item);
            return;
        }
    }
    if let Some(q) = current_query.take() {
        turns.push(build_turn(
            q,
            current_reasoning.take(),
            std::mem::take(current_tools),
            current_reply.take().unwrap_or_default(),
        ));
    }
    *current_query = msg.content.as_deref().map(clean_user_query_for_transcript);
}

/// True for synthetic user messages appended by `view_image` / `view_artifact` to hand image
/// pixels back to the model. They are part of the preceding tool step, not a user turn.
fn is_tool_read_image_message(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed == harness_core::TOOL_READ_IMAGE_MARKER
        || trimmed
            .strip_prefix(harness_core::TOOL_READ_IMAGE_MARKER)
            .is_some_and(|rest| rest.starts_with('\n'))
}

/// An out-of-band steer is part of the running turn, not a new one.
fn steer_item(content: &str) -> Option<TurnProcessItem> {
    let steer_text = extract_out_of_band_steer(content)?;
    Some(TurnProcessItem {
        tool_name: "steer".to_string(),
        call_formatted: format!(
            "{} Steered into active turn: {}",
            "⏩".cyan().bold(),
            steer_text
        ),
        result_formatted: String::new(),
        diff_lines: Vec::new(),
        output: String::new(),
        output_dropped: 0,
        arguments: None,
        duration_secs: None,
        is_error: false,
        diff_counts: None,
    })
}

/// Fold an assistant message into the turn: reasoning, intermediate prose, tool calls, then reply text.
fn apply_assistant_message(
    msg: &Message,
    current_reasoning: &mut Option<String>,
    current_tools: &mut Vec<TurnProcessItem>,
    current_reply: &mut Option<String>,
) {
    if let Some(r) = &msg.reasoning {
        if !r.trim().is_empty() {
            if !current_tools.is_empty() {
                current_tools.push(TurnProcessItem::thinking(r.clone()));
            } else if let Some(cur_r) = current_reasoning {
                cur_r.push('\n');
                cur_r.push_str(r);
            } else {
                *current_reasoning = Some(r.clone());
            }
        }
    }
    if !msg.tool_calls.is_empty() {
        if let Some(content) = &msg.content {
            if !content.trim().is_empty() {
                current_tools.push(TurnProcessItem::assistant_text(content.trim().to_string()));
            }
        }
        for call in &msg.tool_calls {
            current_tools.push(tool_call_item(call));
        }
    } else if let Some(content) = &msg.content {
        if !content.trim().is_empty() {
            if let Some(cur_reply) = current_reply {
                cur_reply.push_str("\n\n");
                cur_reply.push_str(content);
            } else {
                *current_reply = Some(content.clone());
            }
        }
    }
}

/// The formatted call for one stored tool call, with its diff when it is a patch or write tool.
///
/// Replay-only: this builds items from stored history, so write diffs use the no-disk variant
/// (the file on disk already holds the written content at replay time). The live observer
/// keeps the disk-reading `extract_tool_diff` in `observers.rs`.
fn tool_call_item(call: &ToolCall) -> TurnProcessItem {
    let diff_lines = if is_diff_or_write_tool(&call.name) {
        extract_tool_diff_no_disk(&call.name, &call.arguments)
    } else {
        Vec::new()
    };
    // Cache the counts now: replay used to re-extract (disk read + similar
    // diff) on every footer render and compaction pre/post sum.
    let diff_counts = Some(super::diff::count_diff_lines(&diff_lines));
    TurnProcessItem {
        tool_name: call.name.clone(),
        call_formatted: format_tool_call(&call.name, &call.arguments),
        result_formatted: String::new(),
        diff_lines,
        output: String::new(),
        output_dropped: 0,
        arguments: Some(call.arguments.clone()),
        duration_secs: None,
        is_error: false,
        diff_counts,
    }
}

/// Attach a tool result to the call it answers, stamping its verdict once.
fn apply_tool_message(msg: &Message, current_tools: &mut [TurnProcessItem]) {
    let Some(res) = msg.tool_result.as_ref() else {
        return;
    };
    let status = if res.is_error {
        " (failed)".red().to_string()
    } else {
        " (success)".green().to_string()
    };
    if let Some(target) = current_tools
        .iter_mut()
        .find(|it| !is_non_tool_event(&it.call_formatted) && !has_verdict(&it.call_formatted))
    {
        target.call_formatted.push_str(&status);
        target.result_formatted =
            format_tool_result_for(Some(&target.tool_name), res.is_error, &res.content);
        (target.output, target.output_dropped) =
            bounded_tool_output_for(Some(&target.tool_name), &res.content);
        target.is_error = res.is_error;
    }
}

/// Renders all completed turns into the transcript.
/// When `expanded` is false, intermediate processes (reasoning + tools) collapse into a single line.
/// When `expanded` is true (toggled via Ctrl+O), full reasoning and tool logs are rendered inline.
pub fn render_all_turns(turns: &[TurnRecord], expanded: bool, width: usize) {
    for line in render_turn_lines(turns, expanded, width) {
        println!("{line}");
    }
}

/// The transcript as physical rows, one entry per terminal line.
///
/// [`render_all_turns`] prints this vector; the background-task viewer paints the same rows in
/// its own frame. Sharing the vector is what keeps a delegated child's conversation identical to
/// the parent CLI transcript instead of a second, log-shaped renderer.
pub fn render_turn_lines(turns: &[TurnRecord], expanded: bool, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for (i, turn) in turns.iter().enumerate() {
        if i > 0 {
            lines.push(String::new());
        }
        push_user_turn(&mut lines, turn, width);
        push_process_turn(&mut lines, turn, expanded, width);
        push_turn_reply(&mut lines, turn, width);
    }
    lines
}

/// The user's own message, right-aligned. A turn that carries no user line (the replay opened
/// inside a turn) shows Luna's side alone: there was no user message to put on the right.
fn push_user_turn(lines: &mut Vec<String>, turn: &TurnRecord, width: usize) {
    if !turn.user_query.trim().is_empty() {
        push_rows(lines, &right_aligned_user_message(&turn.user_query, width));
    }
}

/// The collapsed process header, plus the reasoning and tool log when expanded.
fn push_process_turn(lines: &mut Vec<String>, turn: &TurnRecord, expanded: bool, width: usize) {
    // A lone compaction checkpoint renders as its own one-line divider (body
    // only when expanded), never as a "process" header with a tool count.
    if turn.tool_items.len() == 1 {
        if let Some(marker) = turn.tool_items.first().filter(|it| it.is_compaction()) {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(format!(
                "  {} {}",
                "⊘".dimmed(),
                marker.call_formatted.dimmed()
            ));
            if expanded && !marker.output.trim().is_empty() {
                for row in marker.output.lines() {
                    lines.push(format!("    {}", row.dimmed()));
                }
            }
            return;
        }
    }
    let has_reasoning = turn
        .reasoning
        .as_ref()
        .map(|r| !r.trim().is_empty())
        .unwrap_or(false)
        || turn
            .tool_items
            .iter()
            .any(|it| it.is_thinking() && !it.output.trim().is_empty());
    let has_tools = !turn.tools.is_empty() || turn.tool_items.iter().any(|it| !it.is_thinking());
    if !(has_reasoning || has_tools) {
        return;
    }

    lines.push(String::new());
    let tool_names = turn_tool_names(turn);
    let tools_count = if !turn.tools.is_empty() {
        turn.tools.len()
    } else {
        tool_names.len()
    };

    push_rows(
        lines,
        &format_process_header_for_width(
            expanded,
            tools_count,
            &tool_names,
            Some(turn.duration),
            has_reasoning,
            width,
        ),
    );

    if expanded {
        push_expanded_process(lines, turn, width);
    }
}

/// The tool names the header summarises, from the structured calls or — for a replayed history
/// that only kept formatted lines — from the call text itself.
fn turn_tool_names(turn: &TurnRecord) -> Vec<String> {
    if !turn.tools.is_empty() {
        turn.tools.iter().map(|t| t.name.clone()).collect()
    } else {
        turn.tool_items
            .iter()
            .filter(|it| !it.is_thinking() && !it.is_assistant_text() && !it.is_user_message())
            .filter_map(|it| {
                let plain = dialoguer::console::strip_ansi_codes(&it.call_formatted);
                if plain.starts_with('⏩')
                    || plain.starts_with('✖')
                    || plain.starts_with('✔')
                    || plain.starts_with('💭')
                    || plain.starts_with('👤')
                {
                    None
                } else {
                    plain.split_whitespace().nth(1).map(|s| s.to_string())
                }
            })
            .collect()
    }
}

/// The expanded body of the process: the reasoning rows, then one block per tool call.
fn push_expanded_process(lines: &mut Vec<String>, turn: &TurnRecord, width: usize) {
    if let Some(r) = &turn.reasoning {
        if !r.trim().is_empty() {
            for row in reasoning_rows(r, width) {
                push_rows(lines, &row);
            }
        }
    }
    for item in &turn.tool_items {
        if item.is_thinking() {
            if !item.output.trim().is_empty() {
                for row in reasoning_rows(&item.output, width) {
                    push_rows(lines, &row);
                }
            }
        } else if item.is_assistant_text() {
            if !item.output.trim().is_empty() {
                push_rows(lines, item.output.trim());
            }
        } else if item.is_user_message() {
            if !item.output.trim().is_empty() {
                push_rows(lines, &right_aligned_user_message(&item.output, width));
            }
        } else if item.is_subagent_finished() || item.is_job_finished() {
            push_rows(lines, item.call_formatted.trim());
            if !item.output.trim().is_empty() {
                push_rows(lines, item.output.trim());
            }
        } else {
            push_tool_item(lines, item, width);
        }
    }
}

/// One tool call, its diff, its verdict line and the output retained for Ctrl+O.
fn push_tool_item(lines: &mut Vec<String>, item: &TurnProcessItem, width: usize) {
    if item.call_formatted.is_empty() {
        return;
    }
    let mut call = item.call_formatted.clone();
    if !has_verdict(&call) && !is_non_tool_event(&call) {
        let is_err = item.result_formatted.contains('✖');
        let status = if is_err {
            " (failed)".red().to_string()
        } else {
            " (success)".green().to_string()
        };
        call.push_str(&status);
    }
    push_rows(lines, &call);
    for diff_line in &item.diff_lines {
        push_rows(lines, diff_line);
    }
    // The retained result: a one-line verdict/summary always, then the bounded body when there
    // is more to it. This is what keeps a failing build's last lines — and an MCP tool's output
    // — available after the live tail clears.
    if !item.result_formatted.is_empty() {
        push_rows(lines, &item.result_formatted);
    }
    if !item.output.is_empty() && item.output.lines().count() > 1 {
        push_retained_output(lines, item, width);
    }
}

/// The bounded tail of a tool's output, under the folded line count.
fn push_retained_output(lines: &mut Vec<String>, item: &TurnProcessItem, width: usize) {
    if item.output_dropped > 0 {
        lines.push(format!(
            "  {} {}",
            "…".dimmed(),
            format!(
                "{} earlier line{}",
                item.output_dropped,
                if item.output_dropped == 1 { "" } else { "s" }
            )
            .dimmed()
        ));
    }
    for row in item.output.lines() {
        lines.push(format!(
            "  {} {}",
            "│".dimmed(),
            truncate_to_cells(row, width.saturating_sub(4).max(8)).dimmed()
        ));
    }
}

/// Luna's side of the turn: a blank line, the label, the reply, then the
/// dimmed stats footer (`8:46:12pm → 8:47:03pm · 51s · 13.5k tok · …`).
/// Slash-command output and replayed turns carry no stats and stay bare.
fn push_turn_reply(lines: &mut Vec<String>, turn: &TurnRecord, width: usize) {
    if !turn.reply.is_empty() {
        lines.push(String::new());

        push_rows(lines, &LUNA_LABEL.bold().green().to_string());
        push_rows(lines, reply_for_display(&turn.reply));
    }
    if !turn.command_output {
        if let Some(stats) = &turn.stats {
            if let Some(footer) = format_turn_footer(stats, width.saturating_sub(2)) {
                lines.push(format!("  {}", footer.dimmed()));
            }
            // Cancelled/interrupted turns know their clock but not their
            // tokens: mark them so they never read as completed turns.
            let interrupted = stats.prompt_tokens.is_none()
                && stats.completion_tokens.is_none()
                && stats.duration > std::time::Duration::ZERO;
            if interrupted {
                lines.push("  (interrupted)".dimmed().to_string());
            }
        }
    }
}

/// Add a rendered block as physical rows, so a block that already contains newlines does not make
/// the viewer's scroll arithmetic count one row where the terminal draws several.
pub(crate) fn push_rows(lines: &mut Vec<String>, text: &str) {
    lines.extend(text.split('\n').map(str::to_string));
}

/// The core stores a neutral placeholder when a model reasons but emits no text. `Ctrl+O` is this
/// host's binding, so the hint is added at render time instead of being written into the transcript
/// and sent back to the provider on every later turn.
pub fn reply_for_display(reply: &str) -> &str {
    if reply == harness_core::types::NO_TEXT_RESPONSE {
        "(The model completed reasoning but produced no text output. Press Ctrl+O to inspect reasoning.)"
    } else {
        reply
    }
}

/// Whether a formatted line is a non-tool event (steer, approval rejection, thinking, etc.)
pub fn is_non_tool_event(call: &str) -> bool {
    let plain = dialoguer::console::strip_ansi_codes(call);
    plain.starts_with('⏩')
        || plain.starts_with('✖')
        || plain.starts_with('✔')
        || plain.starts_with('💭')
        || plain.starts_with('👤')
}

/// Whether a formatted call already carries a verdict.
///
/// The verdict is written in colour, so the string ends in the reset escape rather than
/// in "(success)": comparing the *visible* text is what keeps a call from being
/// stamped with its verdict twice — once when the tool returned, once when the
/// transcript was drawn.
pub fn has_verdict(call: &str) -> bool {
    let plain = dialoguer::console::strip_ansi_codes(call);
    let trimmed = plain.trim_end();
    trimmed.ends_with("(success)") || trimmed.ends_with("(failed)")
}

/// The transcript.
///
/// The todo panel is not part of it: the panel is chrome, drawn above the composer, so
/// it stays put while the conversation scrolls under it.
pub fn render_transcript(turns: &[TurnRecord], expanded: bool, width: usize) {
    render_all_turns(turns, expanded, width);
}
