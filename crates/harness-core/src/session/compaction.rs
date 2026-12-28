//! Bounded context: the token estimate, the fold boundary, and the one model call that writes a
//! durable handoff checkpoint for the turns that no longer fit.

use tracing::debug;

use super::StoredMessage;
use crate::error::HarnessError;
use crate::traits::ModelProvider;
use crate::types::{CompletionOptions, Message, Role};

/// Characters per token in the fallback estimate. Four is the usual ratio for English prose under
/// BPE tokenizers; on prose samples the estimate lands within
/// [`HEURISTIC_TOLERANCE`] of the provider-reported count. It is only ever used when no
/// provider-reported usage is available — the reported figure always wins, so the threshold never
/// compares a guess against a fact.
pub const CHARS_PER_TOKEN: usize = 4;

/// Characters attributed to an inline image data URL in heuristic token estimation.
/// At [`CHARS_PER_TOKEN`] = 4, this approximates ~250 tokens per image (Gemini: ~258 tokens,
/// OpenAI/Anthropic vision tiles: ~250-768 tokens).
pub const HEURISTIC_IMAGE_CHARS: usize = 1_000;

/// Documented relative tolerance between the character heuristic and a provider-reported count on
/// prose. Asserted by the estimator test.
pub const HEURISTIC_TOLERANCE: f64 = 0.25;

/// Budget for the summary call.
///
/// The harness model under test is a reasoning model: the reasoning tokens come out of the
/// same budget as the answer, and a budget of a few dozen tokens is swallowed by
/// `reasoning_content` and yields `content: null` (AGENT_RULES §2). A thousand tokens is
/// not always enough either — a long transcript makes the model think for thousands of
/// tokens before it writes the summary, and the summary then never arrives. So the call
/// gets room for the reasoning plus the summary, and a summary that comes back empty is
/// retried with more.
const COMPACTION_MAX_TOKENS: u32 = 4096;

/// The budget the retry uses when the first summary came back empty.
const COMPACTION_RETRY_MAX_TOKENS: u32 = 16_384;

/// The summary text of a response, when it carries one.
///
/// A reasoning model can spend its whole budget on reasoning and answer with nothing; the
/// provider layer then fills the gap with a marker that says so. That marker is not a
/// summary: a compaction that wrote it into the transcript would have replaced the whole
/// session with a sentence about reasoning.
fn usable_summary(response: &Message) -> Option<String> {
    let text = response.content.as_deref()?.trim();
    if text.is_empty() || text == crate::types::NO_TEXT_RESPONSE {
        return None;
    }
    Some(normalize_summary(text))
}

/// The sections a checkpoint must carry, in order.
///
/// `COMPACTION_INSTRUCTION` in `prompts.md` names the same headings in the same order. Keeping
/// the list here lets the prompt change be asserted instead of trusted, and gives a future
/// reader of the persisted summary a fixed shape to look for.
pub const CHECKPOINT_SECTIONS: [&str; 8] = [
    "Objective",
    "Requirements",
    "Decisions",
    "Work State",
    "Todo State",
    "Next Move",
    "Relevant Files",
    "Important Context",
];

/// Upper bound on one checkpoint written back into the transcript.
///
/// The prompt asks for under 500 words, so this is a safety valve rather than a target: a model
/// that rambles still cannot make the summary cost the transcript it replaced. A summary is
/// replayed on every later request, so it has to stay smaller than the turns it stands in for.
const SUMMARY_MAX_CHARS: usize = 12_000;

/// What replaces the tail of a checkpoint that blew past [`SUMMARY_MAX_CHARS`].
const SUMMARY_TRUNCATED: &str =
    "\n… [checkpoint truncated: one summary must stay smaller than the turns it replaces]";

/// Clean up the shape a model returns, without discarding its content.
///
/// Models occasionally answer with a fenced block or a sentence before the first heading even
/// when the instruction says not to. Unwrapping and cutting that preamble is safe; a checkpoint
/// that ignored the template entirely is kept whole, because a plain summary is still a better
/// transcript replacement than running on the unfolded history.
fn normalize_summary(raw: &str) -> String {
    let mut text = raw.trim();

    // ```markdown\n## Objective …\n```
    if text.starts_with("```") {
        if let Some(newline) = text.find('\n') {
            let body = text[newline + 1..].trim_end();
            if let Some(unfenced) = body.strip_suffix("```") {
                text = unfenced.trim();
            }
        }
    }

    if let Some(start) = checkpoint_start(text) {
        text = text[start..].trim_start();
    }

    bound_summary(text)
}

/// Byte offset of the first line that is one of the checkpoint headings.
fn checkpoint_start(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let hashes = trimmed.chars().take_while(|&ch| ch == '#').count();
        if (1..=3).contains(&hashes) {
            let title = trimmed[hashes..].trim();
            if CHECKPOINT_SECTIONS
                .iter()
                .any(|section| title.eq_ignore_ascii_case(section))
            {
                return Some(offset);
            }
        }
        offset += line.len();
    }
    None
}

/// Keep a checkpoint inside [`SUMMARY_MAX_CHARS`], cutting on a line boundary when possible.
fn bound_summary(text: &str) -> String {
    if text.chars().count() <= SUMMARY_MAX_CHARS {
        return text.to_string();
    }

    let mut out = String::with_capacity(SUMMARY_MAX_CHARS + SUMMARY_TRUNCATED.len());
    let mut used = 0;
    for line in text.split_inclusive('\n') {
        let count = line.chars().count();
        if used + count > SUMMARY_MAX_CHARS {
            break;
        }
        out.push_str(line);
        used += count;
    }
    if out.is_empty() {
        // One unbroken line larger than the whole budget: keep its head so the checkpoint still
        // says something instead of becoming a bare truncation marker.
        out.extend(text.chars().take(SUMMARY_MAX_CHARS));
    }
    let end = out.trim_end().len();
    out.truncate(end);
    out.push_str(SUMMARY_TRUNCATED);
    out
}

/// Where an estimate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateSource {
    /// Provider-reported usage: fact.
    Reported,
    /// The [`CHARS_PER_TOKEN`] character heuristic: an approximation.
    Heuristic,
}

/// The transcript size the compaction threshold compares against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Estimate {
    pub tokens: u32,
    pub source: EstimateSource,
}

/// Count effective characters of text for token estimation, substituting a fixed character count
/// for base64 data URLs rather than counting hundreds of thousands of raw base64 bytes as prose tokens.
pub fn text_content_chars(text: &str) -> usize {
    if !text.contains("data:image/") {
        return text.len();
    }
    let mut chars = 0;
    let mut rest = text;
    while let Some(start) = rest.find("data:image/") {
        chars += rest[..start].len();
        let after_start = &rest[start..];
        let end = after_start
            .find(char::is_whitespace)
            .unwrap_or(after_start.len());
        if after_start[..end].contains(";base64,") {
            chars += HEURISTIC_IMAGE_CHARS;
        } else {
            chars += end;
        }
        rest = &after_start[end..];
    }
    chars += rest.len();
    chars
}

/// Characters that will be sent for one message: content, reasoning, tool call names, arguments
/// and thought signatures, and the tool result.
///
/// Every field here reaches the provider. Reasoning is replayed as a thought part by the
/// Antigravity route and as `reasoning_content` by the OpenAI-compatible one; a Gemini thought
/// signature is opaque, megabytes in a long session, and replayed beside its call. Leaving either
/// out understated a long transcript badly enough that the fold bar could be crossed without the
/// estimator noticing.
pub(crate) fn message_chars(message: &Message) -> usize {
    let mut chars = message
        .content
        .as_ref()
        .map_or(0, |s| text_content_chars(s));
    if let Some(reasoning) = &message.reasoning {
        // Reasoning tokens are typically denser than English prose (~2 chars/token vs 4 chars/token).
        chars += reasoning.len().saturating_mul(2);
    }
    if let Some(result) = &message.tool_result {
        // `Message::tool` stores the same answer in `content` and in `tool_result.content`, and
        // every serializer sends it once. Counting both doubles every tool result in the
        // estimate — the fold boundary then plans against a transcript twice the size of the
        // one that is sent (see `render_stored`, which already renders it once).
        if message.content.as_deref() != Some(result.content.as_str()) {
            chars += text_content_chars(&result.content);
        }
    }
    for call in &message.tool_calls {
        chars += call.name.len() + json_chars(&call.arguments);
        if let Some(signature) = &call.signature {
            // Signatures are dense opaque strings; weight them equivalently.
            chars += signature.len().saturating_mul(2);
        }
    }
    chars
}

/// Approximate serialized size of a JSON value without building the string.
///
/// `Value::to_string()` on a tool-call argument copies every string body in it (a `write_file`
/// call carries the whole file), and estimation runs over the whole transcript per tool round —
/// that allocation-dominated pass is what this replaces. The count ignores escaping inside
/// strings and object punctuation beyond the structural minimum, which is fine for a heuristic
/// whose unit is already "about four chars per token".
fn json_chars(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Null => 4,
        serde_json::Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        serde_json::Value::Number(n) => n.to_string().len(),
        serde_json::Value::String(s) => s.len() + 2,
        serde_json::Value::Array(items) => {
            2 + items.iter().map(json_chars).sum::<usize>() + items.len().saturating_sub(1)
        }
        serde_json::Value::Object(map) => {
            2 + map
                .iter()
                .map(|(key, val)| key.len() + 3 + json_chars(val))
                .sum::<usize>()
                + map.len().saturating_sub(1)
        }
    }
}

/// Per-message heuristic tokens, computed once per message.
///
/// Fold-boundary scans used to re-sum `heuristic_tokens` over every suffix for every candidate
/// turn — O(messages × turns) estimations, each re-walking the suffix's messages. The prefix
/// sums built from this vector make every suffix sum O(1) while preserving the exact
/// per-message rounding the old loops summed.
fn per_message_tokens(history: &[StoredMessage]) -> Vec<usize> {
    history
        .iter()
        .map(|stored| heuristic_tokens(std::slice::from_ref(&stored.message)) as usize)
        .collect()
}

/// Prefix sums of per-message tokens: `prefix[i]` is the token total of `history[..i]`.
fn token_prefix_sums(per_message: &[usize]) -> Vec<usize> {
    let mut prefix = Vec::with_capacity(per_message.len() + 1);
    prefix.push(0);
    for &tokens in per_message {
        prefix.push(prefix.last().copied().unwrap_or(0) + tokens);
    }
    prefix
}

/// The character heuristic over a whole slice. Every message costs at least one token, so an empty
/// vector is the only zero.
pub fn heuristic_tokens(messages: &[Message]) -> u32 {
    let chars: usize = messages.iter().map(message_chars).sum();
    let tokens = chars.div_ceil(CHARS_PER_TOKEN);
    if messages.is_empty() {
        0
    } else {
        tokens.max(1) as u32
    }
}

/// Size of the conversation: provider-reported usage when the transcript carries it, the character
/// heuristic otherwise.
///
/// `Message::usage` on an assistant reply is the usage of the request that produced it, so it
/// covers every message up to and including that reply. Anything appended after it (tool results,
/// the new user line) is added with the heuristic — the result is one number, whether or not a
/// provider made the call, and that number is what [`crate::AgentConfig::compact_at_tokens`]
/// compares against.
pub fn estimate_tokens(messages: &[Message]) -> Estimate {
    let heuristic = heuristic_tokens(messages);
    if let Some((index, usage)) = messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| message.usage.as_ref().map(|usage| (index, usage)))
    {
        let reported = usage.prompt_tokens.saturating_add(usage.completion_tokens);
        let tail = heuristic_tokens(&messages[index + 1..]);
        let reported_total = reported.saturating_add(tail);
        // A reported figure is the size of the request that produced it. When the vector has
        // since been trimmed or elided below that request, the number describes a prompt no
        // longer sent — the gauge would show history the model cannot see, and the fold bar
        // would never fire. Trust it only while it is consistent with the vector in hand; the
        // heuristic over what is actually sent is then the honest size.
        if reported_total >= heuristic.saturating_mul(2) / 3 {
            return Estimate {
                tokens: reported_total,
                source: EstimateSource::Reported,
            };
        }
    }

    Estimate {
        tokens: heuristic,
        source: EstimateSource::Heuristic,
    }
}

/// Move the cut back until it no longer separates a tool call from its results.
///
/// The harness sends the transcript verbatim, and a provider rejects a `tool` message that
/// answers no call: the assistant row that asked for the tools and the rows that carry the
/// answers have to travel together, on one side of the cut or the other. NVIDIA answers such
/// a request with `HTTP 400 {"message":"Invalid request"}`.
///
/// Two cuts break that. One leaves the first kept row a tool result whose call sits in the
/// folded part. The other folds an assistant's call while its answers stay in the kept tail —
/// the cut a stale fold snapshot produces, because the answers arrive while the summariser is
/// still thinking, and the fold was planned on the transcript as it was before the call.
fn snap_to_round_boundary(history: &[StoredMessage], boundary: usize) -> usize {
    let mut boundary = boundary.min(history.len());

    // The kept tail may not open on a tool result: walk back to the assistant that asked for
    // it, so the call travels with its answers.
    if boundary < history.len() && history[boundary].message.role == Role::Tool {
        while boundary > 0 {
            boundary -= 1;
            let row = &history[boundary].message;
            if row.role == Role::Assistant && !row.tool_calls.is_empty() {
                break;
            }
        }
        if boundary < history.len() && history[boundary].message.role == Role::Tool {
            // A result with no call above it belongs to no round: the tail cannot open on it
            // at all, so the cut goes to the start of the transcript.
            boundary = 0;
        }
    }

    // The folded part may not end with a call whose answers are kept: those answers would
    // arrive with nothing to answer.
    while boundary > 0 {
        let row = &history[boundary - 1].message;
        if row.role == Role::Assistant && !row.tool_calls.is_empty() {
            boundary -= 1;
        } else {
            break;
        }
    }

    boundary
}

/// Index of the first message that must stay verbatim: the start of the `keep_recent_turns`-th user
/// turn counted from the end. `0` means nothing can be folded (the transcript holds no more turns
/// than we are keeping).
///
/// A turn is a user message plus everything up to the next user message — the unit the summary
/// line counts.
///
/// The turn rule alone is not enough: a turn is not a fixed size. One turn carrying a large tool
/// result or an inline image holds as many tokens as a hundred short turns, so a transcript can be
/// far over budget while holding no more turns than we keep — and then the turn rule has nothing
/// to fold, which leaves the user with a context they cannot shrink. So when the turn rule comes
/// up empty, the boundary moves to the most recent stretch of *messages* that fits
/// [`FALLBACK_KEEP_TOKENS`], and the rest is folded.
pub fn fold_boundary(
    history: &[StoredMessage],
    keep_recent_turns: impl Into<Option<usize>>,
) -> usize {
    let keep_recent_turns = keep_recent_turns.into();
    if let Some(keep_recent_turns) = keep_recent_turns {
        let user_indices: Vec<usize> = history
            .iter()
            .enumerate()
            .filter(|(_, stored)| stored.message.role == Role::User)
            .map(|(index, _)| index)
            .collect();

        if user_indices.len() > keep_recent_turns {
            let b = snap_to_round_boundary(
                history,
                user_indices[user_indices.len() - keep_recent_turns],
            );
            if !history[..b].iter().all(|s| s.is_summary) {
                return b;
            }
        }
    }

    let b = snap_to_round_boundary(history, budget_boundary(history, FALLBACK_KEEP_TOKENS));
    if b > 0 && !history[..b].iter().all(|s| s.is_summary) {
        b
    } else {
        oldest_foldable_boundary(history, FALLBACK_KEEP_TOKENS)
    }
}

/// Choose a fold boundary that compacts approximately `percent`% of the transcript tokens,
/// keeping whole user turns where possible and falling back to tool-round boundaries
/// when a single turn dominates the context.
pub fn fold_boundary_percent(history: &[StoredMessage], percent: usize) -> usize {
    if history.is_empty() {
        return 0;
    }
    let percent = percent.clamp(1, 90);
    let per_message = per_message_tokens(history);
    let prefix = token_prefix_sums(&per_message);
    let total: usize = prefix.last().copied().unwrap_or(0);
    if total == 0 {
        return 0;
    }
    let target_fold = (total * percent) / 100;
    let budget = total.saturating_sub(target_fold);

    let user_indices: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, stored)| stored.message.role == Role::User)
        .map(|(index, _)| index)
        .collect();

    // Prefer keeping whole user turns that fit within the budget
    let mut chosen_user_idx = None;
    for &u_idx in user_indices.iter().rev() {
        let kept_tokens: usize = total - prefix[u_idx];
        if kept_tokens <= budget {
            chosen_user_idx = Some(u_idx);
        } else {
            break;
        }
    }

    if let Some(idx) = chosen_user_idx {
        let b = snap_to_round_boundary(history, idx);
        if !history[..b].iter().all(|s| s.is_summary) {
            return b;
        }
    }

    // When the newest user turn alone exceeds the budget or is the only turn,
    // fold tool rounds inside it.
    //
    // Snapped backward from the raw scan, not through `budget_boundary`: that one advances
    // forward past an assistant tool-call to the next user turn, which is right for the turn
    // rule but wrong here. Mid-turn there is no later user turn, so the advance runs to the
    // final reply and folds everything before it — a 50% fold of a 20k transcript leaving one
    // 3k message. Backward keeps the whole round that straddles the budget.
    let boundary = snap_to_round_boundary(history, budget_boundary_raw(history, budget));
    let boundary_folds_content = boundary > 0 && !history[..boundary].iter().all(|s| s.is_summary);
    if !boundary_folds_content && total > budget {
        oldest_foldable_boundary(history, budget)
    } else {
        boundary
    }
}

/// Tokens of the transcript kept verbatim when the turn rule has nothing to fold.
///
/// The turn rule keeps *turns*; this keeps *tokens*. It is a cap, not a target: a transcript of
/// ordinary messages is far below it, and only a transcript whose messages are large ever feels
/// it.
pub const FALLBACK_KEEP_TOKENS: usize = 16_000;

/// Find the boundary in `history` that folds the oldest content so the kept tail lands
/// at approximately `target_keep_tokens`.
pub fn fold_boundary_tokens(history: &[StoredMessage], target_keep_tokens: usize) -> usize {
    if history.is_empty() {
        return 0;
    }
    let per_message = per_message_tokens(history);
    let prefix = token_prefix_sums(&per_message);
    let total: usize = prefix.last().copied().unwrap_or(0);
    if total == 0 {
        return 0;
    }

    let budget = if total > target_keep_tokens {
        target_keep_tokens
    } else {
        total / 2
    };

    let user_indices: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, stored)| stored.message.role == Role::User)
        .map(|(index, _)| index)
        .collect();

    let mut chosen_user_idx = None;
    for &u_idx in user_indices.iter().rev() {
        let kept_tokens: usize = total - prefix[u_idx];
        if kept_tokens <= budget {
            chosen_user_idx = Some(u_idx);
        } else {
            break;
        }
    }

    if let Some(idx) = chosen_user_idx {
        let b = snap_to_round_boundary(history, idx);
        let kept_tokens = total.saturating_sub(prefix[b]);
        // Only lock to the whole-turn cut when it keeps a substantial share of the target budget;
        // otherwise fall through to tool-round snapping so one huge turn cannot leave `/compact`
        // way below target (e.g., landing at 7k instead of 30k).
        if b > 0 && !history[..b].iter().all(|s| s.is_summary) && kept_tokens >= (budget * 3) / 4 {
            return b;
        }
    }

    let boundary = snap_to_round_boundary(history, budget_boundary_raw(history, budget));
    let boundary_folds_content = boundary > 0 && !history[..boundary].iter().all(|s| s.is_summary);
    if !boundary_folds_content && total > budget {
        oldest_foldable_boundary(history, budget)
    } else {
        boundary
    }
}

/// The newest boundary that folds the oldest messages while keeping the tail within `budget`.
///
/// This is the escape hatch for the transcript that is one giant user turn: the turn rule has
/// nothing older to fold and `budget_boundary`'s backward scan resolves to the turn's own start,
/// which folds nothing. The walk here runs FORWARD from the oldest message, so the boundary lands
/// where the tail first fits the budget, and the cut is then snapped to a row the providers accept
/// at the head of a kept tail — an assistant tool-call row whose tool results follow it.
/// Zero means nothing is foldable: the transcript fits the budget on its own.
fn oldest_foldable_boundary(history: &[StoredMessage], budget: usize) -> usize {
    // Whole-transcript heuristic without cloning every message into a Vec just to measure it.
    let all_chars: usize = history.iter().map(|s| message_chars(&s.message)).sum();
    let all_tokens = if history.is_empty() {
        0
    } else {
        all_chars.div_ceil(CHARS_PER_TOKEN).max(1)
    };
    if all_tokens <= budget {
        return 0;
    }

    // Walk from the oldest message forward, keeping everything from `index` onward; the boundary
    // is the newest `index` whose kept tail still exceeds the budget by as little as possible —
    // equivalently, the first `index` where the tail fits.
    let mut total = 0usize;
    let tokens: Vec<usize> = history
        .iter()
        .map(|stored| heuristic_tokens(std::slice::from_ref(&stored.message)) as usize)
        .collect();
    for count in &tokens {
        total += count;
    }

    let mut kept = 0usize;
    let mut boundary = 0usize;
    for (index, count) in tokens.iter().enumerate() {
        if total - kept <= budget {
            break;
        }
        kept += count;
        boundary = index + 1;
    }
    // Snap to a round start: the kept tail must open on a row the providers accept — an
    // assistant tool-call row whose results follow it, not an orphaned tool result. Walking
    // backward from the raw boundary to the nearest such row keeps every cut inside whole
    // tool rounds. A snap back over a huge round could exceed the budget, but a round is one
    // call and its result — not the turn.
    //
    // The answers of the last call may not have arrived yet: the fold is planned on the
    // transcript as it was when the fold started, and the tool results land while the
    // summariser is still thinking. Folding that call would leave its answers in the live
    // tail with nothing to answer, and a provider rejects such a request outright.
    let b = snap_to_round_boundary(history, boundary);
    if b == 0 || history[..b].iter().all(|s| s.is_summary) {
        let mut fwd = boundary;
        while fwd < history.len() && history[fwd].message.role == Role::Tool {
            fwd += 1;
        }
        let b_fwd = snap_to_round_boundary(history, fwd);
        if b_fwd > 0 && !history[..b_fwd].iter().all(|s| s.is_summary) {
            return b_fwd;
        }
    }
    b
}

/// The start of the most recent stretch of messages that fits `budget` tokens.
///
/// Walking back from the end, the newest message is always kept: it is the last thing said, and a
/// transcript that cannot spare it cannot be compacted at all.
fn budget_boundary(history: &[StoredMessage], budget: usize) -> usize {
    safe_boundary(history, budget_boundary_raw(history, budget))
}

/// [`budget_boundary`] before provider snapping: the raw backward scan.
///
/// Callers that prefer a backward snap — keeping the round that straddles the budget — use this
/// directly instead of the forward-advancing [`safe_boundary`].
fn budget_boundary_raw(history: &[StoredMessage], budget: usize) -> usize {
    let mut kept: usize = 0;
    let mut boundary = history.len();

    for (index, stored) in history.iter().enumerate().rev() {
        let tokens = heuristic_tokens(std::slice::from_ref(&stored.message)) as usize;
        let is_newest = index + 1 == history.len();
        if !is_newest && kept + tokens > budget {
            break;
        }
        kept += tokens;
        boundary = index;
    }

    boundary
}

/// The first index at or after `desired` whose message can open the kept tail.
///
/// The kept tail is a suffix of the transcript, and neither a tool result nor an assistant
/// message issuing tool calls may stand alone: Gemini strictly requires that a function call
/// turn immediately follow a user turn or function response turn, and other providers reject
/// orphaned tool calls without the user prompt that elicited them. A boundary landing on a
/// tool result or an assistant tool-call therefore advances forward to the next clean turn.
fn safe_boundary(history: &[StoredMessage], desired: usize) -> usize {
    let mut index = desired;
    while index < history.len()
        && (history[index].message.role == Role::Tool
            || (history[index].message.role == Role::Assistant
                && !history[index].message.tool_calls.is_empty()))
    {
        index += 1;
    }
    if index < history.len() {
        return index;
    }
    // If advancing forward reached the end (e.g. desired was inside the latest tool execution),
    // scan backward to find the User prompt that initiated this turn.
    let mut back = desired;
    while back > 0 {
        back -= 1;
        if history[back].message.role == Role::User {
            return back;
        }
    }
    desired
}

/// What a successful compaction produced.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionOutcome {
    /// The checkpoint text, written back as a synthetic `system` turn.
    ///
    /// It carries the sections in [`CHECKPOINT_SECTIONS`]: objective, requirements, decisions,
    /// work state, next move, files, and context. A later fold merges it instead of replacing it.
    pub summary: String,
    /// The messages that stay verbatim, in order.
    pub kept: Vec<Message>,
    /// Row ids of the folded messages, so the caller can mark them compacted.
    pub folded_ids: Vec<i64>,
    /// User turns folded into the summary — the number in the console line.
    pub folded_turns: usize,
    /// Messages folded into the summary. A fold that took no whole turn — one huge
    /// message, a transcript with fewer turns than we keep — is still a fold, and this
    /// is what says so.
    pub folded_messages: usize,
    /// The database sequence number of the recorded summary row, if recorded.
    pub fold_seq: Option<i64>,
}

impl CompactionOutcome {
    /// The vector to send to the provider: the summary first, then the kept turns verbatim.
    /// `system_text` is the caller's system prompt; it is prepended.
    pub fn bounded_messages(&self, system_text: String) -> Vec<Message> {
        let mut messages = Vec::with_capacity(self.kept.len() + 2);
        messages.push(Message::system(system_text));
        messages.push(Message::system(self.summary.clone()));
        messages.extend(self.kept.iter().cloned());
        messages
    }
}

/// Characters of one message that go into the summariser's transcript.
///
/// A folded message can be megabytes — an inline image is a few million base64 characters — and
/// a summariser call that carried it would be rejected for being too long. The head of a message
/// carries its meaning, so the tail is cut and the cut is marked, so the summary can still say
/// what the message was.
const TRANSCRIPT_MESSAGE_CHARS: usize = 4_000;

/// Characters of the whole transcript that go into the summariser's call.
const TRANSCRIPT_TOTAL_CHARS: usize = 60_000;

/// Inline image data URLs replaced by a marker, for the summariser's transcript.
///
/// A folded message can begin with `data:image/png;base64,…` — a screenshot, an inline image — and
/// what the clip keeps is the head, so the blob's opening characters are exactly what survives. A
/// provider reads that as an image and decodes it: Gemini answers
/// `HTTP 400 {"message":"Failed to base64-decode image data"}` for a payload the clip has already
/// cut. Every fold over such a session failed, and the session ran on unbounded: six of the ten
/// compaction failures in this machine's log were this. A summary needs to know an image was there,
/// not what its pixels were.
fn elide_image_data(text: &str) -> String {
    if !text.contains("data:image/") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("data:image/") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start..];
        let end = after_start
            .find(char::is_whitespace)
            .unwrap_or(after_start.len());
        let url = &after_start[..end];
        match url.split_once(";base64,") {
            Some((kind, payload)) => {
                out.push_str(&format!(
                    "[inline image {}: {} base64 characters elided]",
                    kind.trim_start_matches("data:"),
                    payload.chars().count()
                ));
            }
            // Not an inline payload: a link, a path, documentation about one. Leave it.
            None => out.push_str(url),
        }
        rest = &after_start[end..];
    }
    out.push_str(rest);
    out
}

/// The head of `text`, cut to `limit` characters, with a marker that says how much was cut.
fn clip(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{}\n… [{} more characters cut]", head, count - limit)
}

/// What replaces the middle of a long message, call or result in the summariser transcript.
const TRANSCRIPT_CLIPPED: &str = "\n… [middle clipped in summary transcript] …\n";

/// One stored message rendered as one transcript block, the way the summariser reads it.
fn render_stored(stored: &StoredMessage) -> String {
    let message = &stored.message;
    let label = if stored.is_summary {
        "summary".to_string()
    } else {
        match message.role {
            Role::System => "system".to_string(),
            Role::User => "user".to_string(),
            Role::Assistant => "assistant".to_string(),
            Role::Tool => "tool".to_string(),
        }
    };
    let mut out = String::new();
    // `Message::tool` stores the answer in both `content` and `tool_result.content`; rendering
    // both doubles the budget the summariser spends on the very answers a fold is replacing.
    let content_is_tool_result = message.role == Role::Tool && message.tool_result.is_some();
    if !content_is_tool_result {
        // Elided before the clip, not after: a data URL is one unbroken run of base64, so clipping
        // it first spends the whole budget on the cut blob and drops what the message actually says.
        let body = clip(
            &elide_image_data(message.content.as_deref().unwrap_or_default()),
            TRANSCRIPT_MESSAGE_CHARS,
        );
        out.push_str(&format!("{}: {}\n", label, body));
    } else {
        out.push_str(&format!("{}:\n", label));
    }
    for call in &message.tool_calls {
        out.push_str(&format!(
            "  tool call {} {} {}\n",
            call.name,
            call.id,
            crate::tools::clip_middle(
                &elide_image_data(&call.arguments.to_string()),
                TRANSCRIPT_MESSAGE_CHARS,
                TRANSCRIPT_CLIPPED,
            )
        ));
    }
    if let Some(result) = &message.tool_result {
        out.push_str(&format!(
            "  tool result: {}\n",
            crate::tools::clip_middle(
                &elide_image_data(&result.content),
                TRANSCRIPT_MESSAGE_CHARS,
                TRANSCRIPT_CLIPPED,
            )
        ));
    }
    out
}

/// The folded messages as the summariser reads them, inside [`TRANSCRIPT_TOTAL_CHARS`].
///
/// Two rules decide what a bounded transcript has to contain, and both are about the *end* of
/// the folded region rather than its start:
///
/// * a **previous summary** is always carried. It is the already-compressed head of the
///   conversation, a handful of lines each, and it is the only trace of the layers it covers —
///   cutting it would lose the oldest history outright, which is the one thing a fold must not do.
/// * the budget is then spent **from the newest message backwards**. The turns immediately
///   before the kept tail are the working state the next turn continues from; rendering the
///   oldest messages first and stopping at the cap throws exactly those away, and the summary
///   then describes how the session opened while saying nothing about what was happening when it
///   was folded. The oldest folded turns are what a summary can afford to lose — they are the
///   ones a prior summary already covers.
fn render_transcript(messages: &[StoredMessage]) -> String {
    let mut out = String::new();
    let mut body: Vec<&StoredMessage> = Vec::with_capacity(messages.len());
    for stored in messages {
        if stored.is_summary {
            out.push_str(&render_stored(stored));
        } else {
            body.push(stored);
        }
    }

    let mut rendered: Vec<String> = Vec::with_capacity(body.len());
    let mut used = out.len();
    let mut cut = body.len();
    for (index, stored) in body.iter().enumerate().rev() {
        let text = render_stored(stored);
        let is_newest = index + 1 == body.len();
        // The newest message is always kept: a transcript that cannot spare the last thing said
        // cannot be summarised at all.
        if !is_newest && used + text.len() > TRANSCRIPT_TOTAL_CHARS {
            break;
        }
        used += text.len();
        rendered.push(text);
        cut = index;
    }
    rendered.reverse();

    if cut > 0 {
        out.push_str(&format!("… [{} older messages cut] …\n", cut));
    }
    out.extend(rendered);
    out
}

/// Summarise the oldest turns of `history` into one model call.
///
/// Returns `Ok(None)` when there is nothing to fold. Any failure — the provider rejects the call,
/// or it answers with no content — is returned as an error and the caller leaves the transcript
/// untouched; the loop then proceeds on the full history.
pub async fn compact(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    keep_recent_turns: Option<usize>,
) -> Result<Option<CompactionOutcome>, HarnessError> {
    compact_with_todo(provider, model, history, keep_recent_turns, None).await
}

/// [`compact`] with the session's authoritative unfinished-todo block appended
/// to the summariser's input, under a heading the checkpoint's Todo State
/// section copies verbatim. The transcript alone is not authoritative: the
/// fold boundary may cut the `todo_list` calls that created an item, and the
/// rendered transcript is newest-first capped, so an older unfinished item can
/// be missing from what the summariser sees.
pub async fn compact_with_todo(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    keep_recent_turns: Option<usize>,
    todo_block: Option<&str>,
) -> Result<Option<CompactionOutcome>, HarnessError> {
    let mut boundary = fold_boundary(history, keep_recent_turns);
    if boundary == 0 || history[..boundary].iter().all(|s| s.is_summary) {
        // The whole transcript is one user turn — an agentic turn that has been running tool
        // rounds for hours. The turn rule has nothing older to fold, and `safe_boundary`'s
        // backward scan resolved the budget boundary to the turn's own start, because a kept tail
        // may not open on an orphaned tool row. Refusing to fold here is how one unbounded turn
        // pinned an unbounded transcript: the session grows forever under an armed fold.
        //
        // Fold the oldest complete tool rounds instead: walk forward from the oldest message to
        // the newest boundary that keeps the newest stretch within the fallback budget, then let
        // `safe_boundary` clean the cut. The kept tail still opens on an assistant tool-call row
        // whose result it carries — a call and its answer stay together.
        boundary = oldest_foldable_boundary(history, FALLBACK_KEEP_TOKENS);
        if boundary == 0 || history[..boundary].iter().all(|s| s.is_summary) {
            return Ok(None);
        }
    }
    compact_at_boundary(provider, model, history, boundary, todo_block).await
}

/// Summarise approximately `percent`% of `history`'s tokens into one model call.
pub async fn compact_percent(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    percent: usize,
) -> Result<Option<CompactionOutcome>, HarnessError> {
    compact_percent_with_todo(provider, model, history, percent, None).await
}

/// [`compact_percent`] with the authoritative unfinished-todo block; see
/// [`compact_with_todo`].
pub async fn compact_percent_with_todo(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    percent: usize,
    todo_block: Option<&str>,
) -> Result<Option<CompactionOutcome>, HarnessError> {
    let mut boundary = fold_boundary_percent(history, percent);
    if boundary == 0 || history[..boundary].iter().all(|s| s.is_summary) {
        let total: usize = history
            .iter()
            .map(|stored| heuristic_tokens(std::slice::from_ref(&stored.message)) as usize)
            .sum();
        let target_fold = (total * percent.clamp(1, 90)) / 100;
        let budget = total.saturating_sub(target_fold);
        boundary = oldest_foldable_boundary(history, budget.max(FALLBACK_KEEP_TOKENS));
        if boundary == 0 || history[..boundary].iter().all(|s| s.is_summary) {
            return Ok(None);
        }
    }
    compact_at_boundary(provider, model, history, boundary, todo_block).await
}

/// Summarise the oldest messages of `history` so the retained context lands at or below `target_keep_tokens`.
pub async fn compact_tokens(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    target_keep_tokens: usize,
) -> Result<Option<CompactionOutcome>, HarnessError> {
    compact_tokens_with_todo(provider, model, history, target_keep_tokens, None).await
}

/// [`compact_tokens`] with the authoritative unfinished-todo block; see
/// [`compact_with_todo`].
pub async fn compact_tokens_with_todo(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    target_keep_tokens: usize,
    todo_block: Option<&str>,
) -> Result<Option<CompactionOutcome>, HarnessError> {
    let mut boundary = fold_boundary_tokens(history, target_keep_tokens);
    if boundary == 0 || history[..boundary].iter().all(|s| s.is_summary) {
        let total: usize = history
            .iter()
            .map(|stored| heuristic_tokens(std::slice::from_ref(&stored.message)) as usize)
            .sum();
        let budget = if total > target_keep_tokens {
            target_keep_tokens
        } else {
            total / 2
        };
        boundary = oldest_foldable_boundary(history, budget);
        if boundary == 0 || history[..boundary].iter().all(|s| s.is_summary) {
            return Ok(None);
        }
    }
    compact_at_boundary(provider, model, history, boundary, todo_block).await
}

/// Summarise the entire live `history` into one model call, keeping nothing verbatim.
///
/// This is the explicit `/compact` fold, asked for between turns by a user who wants the
/// context gauge back near zero — system prompt plus checkpoint, nothing else. It is *not*
/// the automatic fold: that one runs while a turn may still be mid-flight (its newest tool
/// rounds are the working state the next request needs), so it keeps a percent/turns tail
/// via [`compact_percent`] / [`compact`]. Folding to the very end here strands no tool
/// result, because the kept tail is empty and the fold only runs between turns.
///
/// Returns `Ok(None)` when there is nothing live to fold (empty, or already only summaries).
pub async fn compact_all(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
) -> Result<Option<CompactionOutcome>, HarnessError> {
    compact_all_with_todo(provider, model, history, None).await
}

/// [`compact_all`] with the authoritative unfinished-todo block; see
/// [`compact_with_todo`].
pub async fn compact_all_with_todo(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    todo_block: Option<&str>,
) -> Result<Option<CompactionOutcome>, HarnessError> {
    compact_at_boundary(provider, model, history, history.len(), todo_block).await
}

async fn compact_at_boundary(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    boundary: usize,
    todo_block: Option<&str>,
) -> Result<Option<CompactionOutcome>, HarnessError> {
    if boundary == 0 || history[..boundary].iter().all(|stored| stored.is_summary) {
        return Ok(None);
    }
    let folded = &history[..boundary];
    let kept = &history[boundary..];
    // The authoritative unfinished-todo snapshot rides at the *end* of the
    // summariser's input, after the transcript: `render_transcript` is
    // newest-first capped and the fold boundary can cut the `todo_list` calls
    // that created an item, so the transcript alone may not contain every
    // unfinished task. The snapshot is small and current, and the checkpoint's
    // Todo State section copies it verbatim.
    let transcript = match todo_block {
        Some(block) if !block.trim().is_empty() => {
            format!(
                "{}\n\nAUTHORITATIVE UNFINISHED TODO STATE (copy verbatim into the Todo State section):\n{}",
                render_transcript(folded),
                block.trim()
            )
        }
        _ => render_transcript(folded),
    };
    debug!(
        "Compacting {} messages ({} turns) with model '{}'",
        folded.len(),
        folded
            .iter()
            .filter(|stored| stored.message.role == Role::User)
            .count(),
        model
    );

    let request = vec![
        Message::system(crate::prompts::section(
            crate::prompts::COMPACTION_INSTRUCTION,
        )?),
        Message::user(transcript),
    ];
    let options = CompletionOptions {
        model: Some(model.to_string()),
        temperature: Some(0.0),
        max_tokens: Some(COMPACTION_MAX_TOKENS),
        ..CompletionOptions::default()
    };

    let response = provider.complete(&request, &[], &options).await?;
    let summary = match usable_summary(&response) {
        Some(text) => text,
        None => {
            // The model spent the whole budget on reasoning and wrote nothing. A summary
            // is worth a second call with more room; the placeholder the provider hands
            // back is not a summary, and writing it into the transcript would throw the
            // session away.
            debug!(
                "Compaction summary was empty; retrying with {} tokens",
                COMPACTION_RETRY_MAX_TOKENS
            );
            let retry = CompletionOptions {
                max_tokens: Some(COMPACTION_RETRY_MAX_TOKENS),
                ..options
            };
            let response = provider.complete(&request, &[], &retry).await?;
            usable_summary(&response).ok_or_else(|| HarnessError::ProviderError {
                provider: provider.provider_id().to_string(),
                message: "compaction returned an empty summary".to_string(),
            })?
        }
    };

    let mut kept_messages: Vec<Message> =
        kept.iter().map(|stored| stored.message.clone()).collect();
    for msg in &mut kept_messages {
        msg.usage = None;
    }

    Ok(Some(CompactionOutcome {
        summary,
        kept: kept_messages,
        folded_ids: folded.iter().map(|stored| stored.id).collect(),
        folded_turns: folded
            .iter()
            .filter(|stored| stored.message.role == Role::User)
            .count(),
        folded_messages: folded.len(),
        fold_seq: None,
    }))
}

/// Summarise the entire `history` of a session into a durable handoff checkpoint.
pub async fn summarize_session(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
) -> Result<String, HarnessError> {
    summarize_session_with_todo(provider, model, history, None).await
}

/// [`summarize_session`] with the authoritative unfinished-todo block appended
/// to the summariser's input; see [`compact_with_todo`].
pub async fn summarize_session_with_todo(
    provider: &dyn ModelProvider,
    model: &str,
    history: &[StoredMessage],
    todo_block: Option<&str>,
) -> Result<String, HarnessError> {
    if history.is_empty() {
        return Err(HarnessError::SessionError(
            "cannot summarize an empty session".to_string(),
        ));
    }

    let transcript = match todo_block {
        Some(block) if !block.trim().is_empty() => format!(
            "{}\n\nAUTHORITATIVE UNFINISHED TODO STATE (copy verbatim into the Todo State section):\n{}",
            render_transcript(history),
            block.trim()
        ),
        _ => render_transcript(history),
    };
    debug!(
        "Summarizing session with {} messages using model '{}'",
        history.len(),
        model
    );

    let request = vec![
        Message::system(crate::prompts::section(
            crate::prompts::COMPACTION_INSTRUCTION,
        )?),
        Message::user(transcript),
    ];
    let options = CompletionOptions {
        model: Some(model.to_string()),
        temperature: Some(0.0),
        max_tokens: Some(COMPACTION_MAX_TOKENS),
        ..CompletionOptions::default()
    };

    let response = provider.complete(&request, &[], &options).await?;
    let summary = usable_summary(&response).ok_or_else(|| HarnessError::ProviderError {
        provider: provider.provider_id().to_string(),
        message: "session summary returned empty content".to_string(),
    })?;

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn stored(seq: i64, message: Message) -> StoredMessage {
        StoredMessage {
            id: seq,
            seq,
            message,
            is_summary: false,
            is_compacted: false,
        }
    }

    /// A summariser prompt must carry no base64 image payload.
    ///
    /// A provider reads one as an image and decodes it, and the clip has already cut it, so the
    /// call comes back `HTTP 400 {"message":"Failed to base64-decode image data"}` — which is how
    /// six folds on this machine failed, each leaving the session running on its full transcript.
    #[test]
    fn an_inline_image_is_elided_from_the_summarisers_transcript() {
        let payload = "A".repeat(3_000);
        let rendered = render_transcript(&[stored(
            1,
            Message::tool(crate::types::ToolResult::success(
                "call_1",
                format!("screenshot: data:image/png;base64,{payload}"),
            )),
        )]);
        assert!(
            !rendered.contains(&payload),
            "the base64 payload must not reach the summariser"
        );
        assert!(
            rendered.contains("[inline image image/png: 3000 base64 characters elided]"),
            "the marker says an image was there: {rendered}"
        );
    }

    /// The elision is for inline payloads only: a link, a path, or prose about one is left alone.
    #[test]
    fn a_data_url_that_carries_no_payload_is_left_alone() {
        let text = "see data:image/png;base64 not the format";
        assert_eq!(elide_image_data(text), text);
    }

    /// A summary call must not re-read the whole tool result it is replacing: the per-message
    /// bound keeps the head and the tail, and a tool row is rendered once rather than twice.
    #[test]
    fn a_huge_tool_result_is_bounded_in_the_summarisers_transcript() {
        let body = format!("begin{}end", "x".repeat(100_000));
        let rendered = render_transcript(&[stored(
            1,
            Message::tool(crate::types::ToolResult::success("call_1", &body)),
        )]);

        assert!(
            rendered.len() < body.len(),
            "the summariser transcript is smaller than the result"
        );
        assert!(rendered.contains("begin"), "the opening survives");
        assert!(rendered.contains("end"), "the closing survives");
        assert!(
            rendered.contains(TRANSCRIPT_CLIPPED),
            "the omission is announced: {}",
            rendered.len()
        );
        assert_eq!(
            rendered.matches("tool result:").count(),
            1,
            "the answer is rendered once, not once per stored copy"
        );
        assert!(
            !rendered.contains("tool: begin"),
            "the duplicated `content` copy is not rendered beside the result"
        );
    }

    /// The estimator measures what the provider is sent, including the two fields that dominate a
    /// long thinking session: replayed reasoning and Gemini thought signatures.
    #[test]
    fn reasoning_and_signatures_count_towards_the_estimate() {
        let mut message = Message::assistant_with_tools(vec![crate::types::ToolCall {
            id: "call_1".to_string(),
            name: "read_file".to_string(),
            arguments: json!({ "path": "a.rs" }),
            signature: Some("s".repeat(4_000)),
        }]);
        message.reasoning = Some("r".repeat(4_000));
        message.content = Some("answer".to_string());

        let without_extra = message_chars(&Message::assistant("answer"));
        assert!(
            message_chars(&message) >= without_extra + 8_000,
            "4k of reasoning and 4k of signature are 2k tokens the provider would be charged for"
        );
    }

    /// `Message::tool` keeps the answer in both `content` and `tool_result.content`; the
    /// estimator must count it once, or every tool round inflates the size the fold bar and
    /// the fold boundary plan against.
    #[test]
    fn a_tool_result_stored_twice_is_counted_once() {
        let body = "x".repeat(4_000);
        let message = Message::tool(crate::types::ToolResult::success("call_1", &body));

        assert_eq!(message_chars(&message), 4_000);
        assert_eq!(heuristic_tokens(std::slice::from_ref(&message)), 1_000);
    }

    /// Eliding first and clipping second is what keeps a message's meaning: a data URL is one
    /// unbroken run, so a clip that ran first would spend the whole budget on the blob.
    #[test]
    fn a_message_keeps_its_text_when_it_opens_with_an_image() {
        let payload = "B".repeat(50_000);
        let rendered = render_transcript(&[stored(
            1,
            Message::user(format!(
                "data:image/jpeg;base64,{payload} and here is what I saw"
            )),
        )]);
        assert!(rendered.contains("and here is what I saw"), "{rendered}");
        assert!(!rendered.contains("characters cut"), "{rendered}");
    }

    /// A fenced answer is unwrapped before it is written back, so the checkpoint in the
    /// transcript is markdown rather than a code block the next model has to read through.
    #[test]
    fn a_checkpoint_in_a_code_fence_is_unwrapped() {
        let fenced = "```markdown\n## Objective\nShip it.\n\n## Next Move\nRun the tests.\n```";
        let summary = normalize_summary(fenced);

        assert!(!summary.contains("```"), "{summary}");
        assert!(summary.starts_with("## Objective"), "{summary}");
        assert!(summary.ends_with("Run the tests."), "{summary}");
    }

    /// A model that opens with a chatty sentence still produces a usable checkpoint: the
    /// preamble is dropped from the first real heading onward.
    #[test]
    fn a_preamble_before_the_checkpoint_is_dropped() {
        let raw = "Here is the checkpoint you asked for:\n\n## Objective\nFinish the upgrade.";
        let summary = normalize_summary(raw);

        assert_eq!(summary, "## Objective\nFinish the upgrade.");
    }

    /// A model that ignores the template is not punished by losing its answer: a plain summary
    /// still replaces the transcript better than no summary at all.
    #[test]
    fn a_summary_that_ignores_the_template_is_kept() {
        let plain = "The user asked for a parser fix; the build passes.";
        assert_eq!(normalize_summary(plain), plain);
    }

    /// The checkpoint is replayed on every later request, so one run of model verbosity cannot
    /// make the summary as large as the turns it replaced. The cut lands on a line boundary and
    /// announces itself.
    #[test]
    fn a_checkpoint_over_budget_is_cut_on_a_line_boundary() {
        let body = format!(
            "## Objective\n{}\n\n## Important Context\nkeep this",
            "- a fact\n".repeat(SUMMARY_MAX_CHARS)
        );
        let summary = normalize_summary(&body);

        assert!(summary.chars().count() <= SUMMARY_MAX_CHARS + SUMMARY_TRUNCATED.len());
        assert!(summary.starts_with("## Objective"), "the head survives");
        assert!(
            summary
                .trim_end_matches(SUMMARY_TRUNCATED)
                .ends_with("- a fact"),
            "the cut keeps whole lines: {summary:?}"
        );
        assert!(summary.ends_with(SUMMARY_TRUNCATED), "{summary}");
    }

    /// A reported usage figure far above what the vector in hand measures describes a
    /// request that has since been trimmed or elided below the measured size. Trusting
    /// it would hold the gauge at the pre-trim high-water mark and never fire the fold
    /// bar, so the estimate falls back to the heuristic over what will actually be sent.
    #[test]
    fn a_stale_reported_usage_is_not_trusted_over_the_vector() {
        let mut assistant = Message::assistant("done");
        assistant.usage = Some(crate::types::TokenUsage {
            prompt_tokens: 407_000,
            completion_tokens: 10,
            total_tokens: 407_010,
            cached_tokens: 0,
        });
        let messages = vec![Message::user("hi".to_string()), assistant];

        let estimate = estimate_tokens(&messages);
        assert_eq!(estimate.source, EstimateSource::Heuristic);
        assert!(
            estimate.tokens < 10,
            "the stale 407k report must not survive: {}",
            estimate.tokens
        );
    }
}
