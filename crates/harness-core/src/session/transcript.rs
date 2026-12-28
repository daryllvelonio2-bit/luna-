//! What the harness sends: the replayed transcript, and the folds it has retired.
//!
//! A session is stored as rows; a request is a vector of messages. This is the seam between
//! the two: the rows a fold retired stop being sent, and the rows that no longer make sense
//! on their own stop being sent too.

use std::collections::HashSet;

use tracing::debug;

use super::StoredMessage;
use crate::types::{Message, Role};

/// The sequence of the newest fold in `history`, if the session has been folded.
///
/// A summary row is written with the highest `seq` in the session at the moment of the fold, so it
/// is the watermark that separates usage reports made against a transcript that still exists from
/// reports made against one a later fold has replaced.
pub fn last_fold_seq(history: &[StoredMessage]) -> Option<i64> {
    history
        .iter()
        .filter(|stored| stored.is_summary)
        .map(|stored| stored.seq)
        .max()
}

/// The replayed rows as the messages to send, with the size reports a later fold retired dropped.
///
/// [`Message::usage`] is not an annotation on a message: it is the size of the *request* the
/// provider answered, which covers everything up to that reply. Once a fold has written a newer
/// summary, that request's transcript is gone, so the number describes nothing that will be sent
/// again — and both the context gauge and [`crate::AgentConfig::compact_at_tokens`] read it as the
/// size of the session, which makes the readout show history the fold removed and makes the next
/// turn fold against a transcript that is not there. Dropping it makes the estimate fall back to
/// the character heuristic over what is actually sent.
///
/// A tool result whose call is not in the transcript is dropped as well. It answers nothing, and a
/// provider rejects the whole request over it — NVIDIA answers `HTTP 400 {"message":"Invalid
/// request"}`. A fold that cut a tool round in half leaves exactly that behind: the call went into
/// the summary and its answers stayed live. The summary stands in for the round they belonged to,
/// so the answers are what the model can do without.
pub fn sendable_messages(history: &[StoredMessage]) -> Vec<Message> {
    let fold_seq = last_fold_seq(history);
    // Answers present anywhere in the transcript. A turn interrupted while its tools were running
    // leaves the assistant row that asked for them and only the answers that had landed; a
    // provider rejects a request carrying an unanswered call, so the incomplete round is dropped
    // rather than sent. This is the mirror of the orphaned-result check below: there the answer
    // lost its question, here the question never got its answers.
    let answered: HashSet<&str> = history
        .iter()
        .filter_map(|stored| stored.message.tool_result.as_ref())
        .map(|result| result.call_id.as_str())
        .collect();
    let mut announced: HashSet<String> = HashSet::new();
    let mut messages = Vec::with_capacity(history.len());
    for stored in history {
        let mut message = stored.message.clone();
        if fold_seq.is_some_and(|fold_seq| stored.seq < fold_seq) {
            message.usage = None;
        }
        if message.role == Role::Assistant
            && message
                .tool_calls
                .iter()
                .any(|call| !answered.contains(call.id.as_str()))
        {
            debug!(
                "Dropping an incomplete tool round: the assistant asked for calls that were never answered"
            );
            continue;
        }
        if message.role == Role::Tool {
            let call_id = message
                .tool_result
                .as_ref()
                .map(|result| result.call_id.clone())
                .unwrap_or_default();
            if !announced.contains(&call_id) {
                debug!(
                    "Dropping an orphaned tool result: no call in the transcript answers '{}'",
                    call_id
                );
                continue;
            }
        }
        if message.role == Role::Assistant {
            for call in &message.tool_calls {
                announced.insert(call.id.clone());
            }
        }
        messages.push(message);
    }
    elide_replayed_images(&mut messages);
    elide_stale_tool_results(&mut messages);
    elide_stale_tool_arguments(&mut messages);
    elide_stale_reasoning(&mut messages);
    elide_stale_signatures(&mut messages);
    messages
}

/// Drop the oldest non-summary messages until the replayed transcript fits `max_tokens`.
///
/// The row bound (`session.resume_max_messages`) is not a context bound: 200 agentic rows measured
/// roughly 365k heuristic tokens, and a provider refuses the request long before that. Messages are
/// removed oldest-first, never a system summary — a summary is the compressed head of the
/// conversation and the only trace of the turns it covers. Leading tool results whose call was cut
/// away are removed too, so the kept vector stays a request a provider accepts.
///
/// The character heuristic is the right measure here: provider usage on the kept rows describes
/// prompts that included the dropped rows and would make a trimmed transcript look untrimmed.
///
/// Dropping rows also retires their `usage` reports. A kept row's report covers the whole request
/// that produced it — including rows this trim just removed — so forwarding it would make the
/// context gauge and the fold bar read the untrimmed size of a transcript that will never be
/// sent again. The kept vector is measured by the heuristic until the next real reply lands.
pub fn trim_messages_to_tokens(messages: Vec<Message>, max_tokens: usize) -> Vec<Message> {
    if max_tokens == 0 || messages.is_empty() {
        return messages;
    }
    let non_summary = messages
        .iter()
        .filter(|message| message.role != Role::System)
        .count();
    if non_summary == 0 || super::compaction::heuristic_tokens(&messages) as usize <= max_tokens {
        return messages;
    }

    // Smallest number of oldest non-summary messages whose removal fits. Removal is monotonic:
    // the candidate for a larger count is a subsequence of the one for a smaller count, so it
    // cannot measure larger after orphaned results are dropped. Probes measure by char
    // arithmetic over prefix positions instead of deep-cloning the whole transcript per
    // binary-search step (the old probe cloned every message, tool arguments included).
    let chars: Vec<usize> = messages
        .iter()
        .map(super::compaction::message_chars)
        .collect();
    let total_chars: usize = chars.iter().sum();
    let non_summary_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role != Role::System)
        .map(|(index, _)| index)
        .collect();
    let candidate_tokens = |drop_count: usize| -> usize {
        let dropped_chars: usize = non_summary_indices[..drop_count.min(non_summary_indices.len())]
            .iter()
            .map(|&index| chars[index])
            .sum();
        // Orphaned leading tool results (after any leading summaries) leave with the cut.
        let cut = if drop_count == 0 {
            0
        } else {
            non_summary_indices[drop_count - 1] + 1
        };
        let mut orphan_chars = 0usize;
        let mut orphan_count = 0usize;
        let mut index = cut;
        while index < messages.len() {
            match messages[index].role {
                Role::System => index += 1,
                Role::Tool => {
                    orphan_chars += chars[index];
                    orphan_count += 1;
                    index += 1;
                }
                _ => break,
            }
        }
        let kept_len = messages.len() - drop_count - orphan_count;
        if kept_len == 0 {
            return 0;
        }
        let kept_chars = total_chars - dropped_chars - orphan_chars;
        kept_chars
            .div_ceil(super::compaction::CHARS_PER_TOKEN)
            .max(1)
    };
    let mut low = 1usize;
    let mut high = non_summary;
    while low < high {
        let mid = (low + high) / 2;
        if candidate_tokens(mid) <= max_tokens {
            high = mid;
        } else {
            low = mid + 1;
        }
    }

    let mut trimmed = drop_oldest_non_summaries(&messages, low);
    // The dropped prefix carried the usage reports of requests that included it. Retire every
    // report on the kept vector so the gauge and the fold policy measure what will be sent.
    for message in &mut trimmed {
        message.usage = None;
    }
    debug!(
        "Replay trimmed {} oldest messages to fit {} tokens ({} -> {} messages)",
        low,
        max_tokens,
        messages.len(),
        trimmed.len()
    );
    trimmed
}

/// The replayed transcript bounded for one request: sendable rows, trimmed to the model's
/// replay budget — or untrimmed when the window is unknown.
///
/// This is the single send-vector builder every host shares (`open_turn`, the context gauge,
/// `/context`): trimming retires the dropped rows' usage reports, so the gauge, the fold bar,
/// and the request all measure the same vector instead of diverging.
pub fn trimmed_replay(history: &[StoredMessage], context_window: Option<usize>) -> Vec<Message> {
    let messages = sendable_messages(history);
    match crate::agent::replay_token_budget(context_window) {
        Some(budget) => trim_messages_to_tokens(messages, budget),
        None => messages,
    }
}

/// `messages` without its oldest `count` non-summary messages; system summaries always survive.
fn drop_oldest_non_summaries(messages: &[Message], count: usize) -> Vec<Message> {
    let mut dropped = 0usize;
    let mut kept: Vec<Message> = messages
        .iter()
        .filter(|message| {
            if message.role == Role::System || dropped >= count {
                true
            } else {
                dropped += 1;
                false
            }
        })
        .cloned()
        .collect();

    // The cut may have kept tool results whose assistant call went with the dropped prefix. A
    // request cannot open on an orphaned result (`sendable_messages` drops them in the full
    // transcript), so drop them here as well, skipping any summary rows in front.
    let mut index = 0usize;
    while index < kept.len() {
        match kept[index].role {
            Role::System => index += 1,
            Role::Tool => {
                kept.remove(index);
            }
            _ => break,
        }
    }
    kept
}

///
/// A pasted screenshot belongs to the conversation that was about it. Two user messages later the
/// conversation has moved on, but the pixels were still posted on every request for the rest of the
/// session: one tool-heavy session replayed 2.3 MB of base64 — three screenshots, one of them
/// duplicated — on every one of its tool rounds. The marker keeps the fact that the image was
/// there, so a later turn can still refer to it without the request carrying it.
const REPLAYED_IMAGE_MESSAGES: usize = 2;

/// What replaces an inline image whose pixels are no longer re-sent.
const INLINE_IMAGE_ELIDED: &str = "[inline image from an earlier message: pixels not re-sent]";

/// Replace the inline images of user messages older than the newest [`REPLAYED_IMAGE_MESSAGES`]
/// image-bearing ones with a marker.
fn elide_replayed_images(messages: &mut [Message]) {
    let mut seen = 0usize;
    let mut keep = vec![false; messages.len()];
    for (index, message) in messages.iter().enumerate().rev() {
        if message.role != Role::User {
            continue;
        }
        if message.content.as_deref().is_some_and(has_inline_image) {
            if seen < REPLAYED_IMAGE_MESSAGES {
                keep[index] = true;
            }
            seen += 1;
        }
    }
    for (message, keep) in messages.iter_mut().zip(keep) {
        if keep {
            continue;
        }
        if let Some(content) = message.content.as_mut() {
            *content = without_inline_images(content);
        }
    }
}

/// Whether `text` carries an inline image payload, as opposed to a sentence about one.
fn has_inline_image(text: &str) -> bool {
    let mut rest = text;
    while let Some(start) = rest.find("data:image/") {
        let after_start = &rest[start..];
        let end = after_start
            .find(char::is_whitespace)
            .unwrap_or(after_start.len());
        if is_inline_image_url(&after_start[..end]) {
            return true;
        }
        rest = &after_start[end..];
    }
    false
}

/// Whether a `data:image/...` token is a real payload rather than prose quoting the format.
///
/// Real inline images are kilobytes of base64; a documentation example is a handful of characters.
/// The length floor is what keeps `data:image/png;base64,...` in a sentence from being rewritten.
fn is_inline_image_url(url: &str) -> bool {
    url.strip_prefix("data:image/")
        .and_then(|rest| rest.split_once(";base64,"))
        .is_some_and(|(mime, payload)| !mime.is_empty() && payload.len() >= 64)
}

/// Replace every inline image URL in `text` with [`INLINE_IMAGE_ELIDED`].
///
/// A non-payload occurrence — a link, a path, a sentence about one — is left alone: it costs a few
/// bytes and removing it would change what the user wrote.
fn without_inline_images(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("data:image/") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start..];
        let end = after_start
            .find(char::is_whitespace)
            .unwrap_or(after_start.len());
        let url = &after_start[..end];
        if is_inline_image_url(url) {
            out.push_str(INLINE_IMAGE_ELIDED);
        } else {
            out.push_str(url);
        }
        rest = &after_start[end..];
    }
    out.push_str(rest);
    out
}

/// How many of the newest tool results keep their full text when replayed.
///
/// A result is read once, right after it arrives. The transcript keeps it forever, though, so an
/// older result is re-sent on every request long after the conversation moved past it: measured
/// over recent sessions, the newest ten tool results were 2.7% of the live payload, and the rest
/// was context re-sent on every model call for the rest of the session. Six rounds keeps the work
/// in flight and its immediate context verbatim, and clips only what the model has already used.
const REPLAYED_TOOL_RESULTS: usize = 6;

/// Characters kept from a tool result older than [`REPLAYED_TOOL_RESULTS`]: head, marker, tail.
const STALE_TOOL_RESULT_CHARS: usize = 4_000;

/// Hard ceiling for a tool result that is still among the newest [`REPLAYED_TOOL_RESULTS`].
///
/// The dispatch cap bounds every result produced from now on, but rows written before it existed
/// can be megabytes. A result the model is still acting on keeps more of its text, not all of it:
/// no single answer gets to fill the window alone.
const FRESH_TOOL_RESULT_MAX_CHARS: usize = 100_000;

/// What sits between the head and tail of a clipped tool result.
const TOOL_RESULT_CLIPPED: &str = "\n\n[tool result clipped when replayed: middle omitted]\n\n";

/// How many of the newest assistant reasoning blocks keep their text when replayed.
///
/// Reasoning is re-sent as a thought part by the Antigravity route and as `reasoning_content` by
/// the OpenAI-compatible one. It is valuable for the round it belongs to and dead weight for every
/// later round, which is why only the newest few keep it.
const REPLAYED_REASONING: usize = 4;

/// How many of the newest signed calls keep their thought signature when replayed.
///
/// A Gemini thought signature is opaque, often tens of kilobytes for a single call, and was 59% of
/// all live tool-call JSON. Strict Gemini requires a signature beside a replayed call, but accepts
/// Google's documented dummy value for a call whose original is gone; the provider layer already
/// substitutes it when the field is `None`. Keeping the newest few preserves the chain of thought
/// where it still matters.
const REPLAYED_SIGNATURES: usize = 8;

/// Characters of a retained reasoning block that are replayed whole.
///
/// One live block was 137,791 characters, about 34k tokens, for a round the model had already
/// finished. Keeping a head and tail bounds the worst case without dropping the reasoning that
/// still explains the current round.
const REPLAYED_REASONING_MAX_CHARS: usize = 16_000;

/// What sits between the head and tail of a clipped reasoning block.
const REASONING_CLIPPED: &str = "\n\n[reasoning clipped when replayed: middle omitted]\n\n";

/// How many of the newest tool calls keep their arguments whole when replayed.
///
/// The newest calls are the work in flight, and the model may still refer to exactly what it
/// asked for. Older arguments are mostly `write_file`/`patch` bodies whose result is the useful
/// part once the round is behind the conversation.
const REPLAYED_TOOL_CALL_ARGUMENTS: usize = 4;

/// Characters kept from one string argument of a tool call older than
/// [`REPLAYED_TOOL_CALL_ARGUMENTS`].
const STALE_ARGUMENT_STRING_CHARS: usize = 512;

/// Prefix of the whole-argument placeholder emitted for stale tool call arguments.
///
/// Starts with real newlines so the escaped `\n\n[omitted on replay:` spelling inside Rust source
/// files never matches [`find_replay_marker`].
pub(crate) const REPLAY_OMISSION_OPEN: &str = "\n\n[omitted on replay:";

/// Legacy middle-clipping marker from earlier releases.
///
/// No longer produced by replay, because showing a head + marker + tail taught the model to copy
/// the clipped shape into new `patch` / `write_file` payloads. Kept so [`find_replay_marker`]
/// still catches imitations carried in stored sessions.
const LEGACY_TOOL_ARGUMENT_CLIPPED: &str =
    "\n\n[tool argument clipped when replayed: middle omitted]\n\n";

/// Replay placeholders that must never be written back into workspace files.
///
/// Excludes `INLINE_IMAGE_ELIDED`, which has no newline framing and would match source code
/// mentioning it.
const REPLAY_MARKERS: &[&str] = &[
    REPLAY_OMISSION_OPEN,
    LEGACY_TOOL_ARGUMENT_CLIPPED,
    TOOL_RESULT_CLIPPED,
    REASONING_CLIPPED,
];

/// Return the first replay placeholder embedded in `text`, if any.
pub(crate) fn find_replay_marker(text: &str) -> Option<&'static str> {
    REPLAY_MARKERS
        .iter()
        .copied()
        .find(|marker| text.contains(marker))
}

fn omitted_argument_placeholder(text: &str) -> String {
    let chars = text.chars().count();
    let lines = text.lines().count();
    format!(
        "{REPLAY_OMISSION_OPEN} {chars} chars, {lines} lines not re-sent; the call already ran with the full text. Re-read the file for its current contents]\n\n"
    )
}

/// Keep the head and tail of tool results older than the newest few, dropping the middle.
///
/// Both `content` and `tool_result.content` are written, because `Message::tool` stores the same
/// text in both and different routes serialize one or the other.
fn elide_stale_tool_results(messages: &mut [Message]) {
    let mut seen = 0usize;
    for message in messages.iter_mut().rev() {
        let Some(result) = message.tool_result.as_mut() else {
            continue;
        };
        // The newest few keep more of their text; everything older is reduced to a head and tail.
        let cap = if seen < REPLAYED_TOOL_RESULTS {
            seen += 1;
            FRESH_TOOL_RESULT_MAX_CHARS
        } else {
            STALE_TOOL_RESULT_CHARS
        };
        let clipped = crate::tools::clip_middle(&result.content, cap, TOOL_RESULT_CLIPPED);
        if clipped.len() == result.content.len() {
            continue;
        }
        result.content = clipped.clone();
        if message.content.is_some() {
            message.content = Some(clipped);
        }
    }
}

/// Drop the reasoning of assistant messages older than the newest [`REPLAYED_REASONING`], and
/// bound every retained block to [`REPLAYED_REASONING_MAX_CHARS`].
///
/// A message left with neither content nor a call keeps its reasoning: stripping it would make the
/// message empty, and an empty assistant turn is worse than a little dead context.
fn elide_stale_reasoning(messages: &mut [Message]) {
    let mut seen = 0usize;
    for message in messages.iter_mut().rev() {
        let has_reasoning = matches!(
            message.reasoning.as_deref(),
            Some(reasoning) if !reasoning.is_empty()
        );
        if !has_reasoning {
            continue;
        }
        if seen < REPLAYED_REASONING {
            seen += 1;
            if let Some(reasoning) = message.reasoning.as_mut() {
                let clipped = crate::tools::clip_middle(
                    reasoning,
                    REPLAYED_REASONING_MAX_CHARS,
                    REASONING_CLIPPED,
                );
                if clipped.len() != reasoning.len() {
                    *reasoning = clipped;
                }
            }
            continue;
        }
        if message.content.is_some() || !message.tool_calls.is_empty() {
            message.reasoning = None;
        }
    }
}

/// Replace long string values inside the arguments of calls older than
/// [`REPLAYED_TOOL_CALL_ARGUMENTS`] with a whole-value placeholder, keeping the JSON shape intact.
///
/// A `write_file` body or a `patch` hunk can be tens of kilobytes. Once the round is behind the
/// conversation the model needs to remember that it wrote a file, not the file itself; the result
/// message already carries what happened. Replacing the whole value (rather than keeping head +
/// marker + tail) leaves no fragment for the model to imitate in later edits. Recursing instead
/// of replacing the entire arguments object means a short `path` beside a long `content` stays
/// readable.
///
/// `terminal` is exempt: its `command` is executable code, not a body payload. Splicing a
/// placeholder into an old heredoc produced a syntax error when the clipped call was replayed.
fn elide_stale_tool_arguments(messages: &mut [Message]) {
    let mut seen = 0usize;
    for message in messages.iter_mut().rev() {
        for call in message.tool_calls.iter_mut().rev() {
            if seen < REPLAYED_TOOL_CALL_ARGUMENTS {
                seen += 1;
                continue;
            }
            if call.name == "terminal" {
                continue;
            }
            clip_argument_strings(&mut call.arguments, STALE_ARGUMENT_STRING_CHARS);
        }
    }
}

fn clip_argument_strings(value: &mut serde_json::Value, cap: usize) {
    match value {
        serde_json::Value::String(text) => {
            if text.len() > cap {
                *text = omitted_argument_placeholder(text);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                clip_argument_strings(item, cap);
            }
        }
        serde_json::Value::Object(fields) => {
            for item in fields.values_mut() {
                clip_argument_strings(item, cap);
            }
        }
        _ => {}
    }
}

/// Clear the thought signature of every signed call older than the newest
/// [`REPLAYED_SIGNATURES`], so the provider sends its documented dummy instead of kilobytes of
/// opaque state for a round that is already behind the conversation.
fn elide_stale_signatures(messages: &mut [Message]) {
    let mut seen = 0usize;
    for message in messages.iter_mut().rev() {
        for call in message.tool_calls.iter_mut().rev() {
            let has_signature = matches!(call.signature.as_deref(), Some(sig) if !sig.is_empty());
            if !has_signature {
                continue;
            }
            if seen < REPLAYED_SIGNATURES {
                seen += 1;
            } else {
                call.signature = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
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

    fn screenshot(tag: char) -> String {
        let payload: String = std::iter::repeat_n(tag, 80).collect();
        format!("look at this\n\ndata:image/png;base64,{payload}\n")
    }

    /// The newest two image-bearing user messages keep their pixels; an older one is replaced by a
    /// marker rather than re-sent on every request for the rest of the session.
    #[test]
    fn only_the_newest_screenshots_are_replayed() {
        let history = vec![
            stored(1, Message::user(screenshot('A'))),
            stored(2, Message::assistant("done")),
            stored(3, Message::user(screenshot('B'))),
            stored(4, Message::assistant("done")),
            stored(5, Message::user(screenshot('C'))),
            stored(6, Message::assistant("done")),
        ];

        let messages = sendable_messages(&history);
        let content = |index: usize| messages[index].content.as_deref().unwrap_or("");

        assert!(
            !content(0).contains("data:image/"),
            "the oldest screenshot is no longer sent: {}",
            content(0)
        );
        assert!(
            content(0).contains(INLINE_IMAGE_ELIDED),
            "the fact that an image was there survives: {}",
            content(0)
        );
        assert!(content(2).contains("data:image/"), "the second is kept");
        assert!(content(4).contains("data:image/"), "the newest is kept");
        assert!(
            content(0).contains("look at this"),
            "the prose around the image is untouched"
        );
    }

    /// The turn just started: its images have not been answered yet and must survive wholesale.
    #[test]
    fn the_current_turns_images_are_never_elided() {
        let history = vec![
            stored(1, Message::user(screenshot('A'))),
            stored(2, Message::assistant("done")),
            stored(3, Message::user(screenshot('B'))),
            stored(4, Message::assistant("done")),
            stored(5, Message::user(screenshot('C'))),
        ];

        let messages = sendable_messages(&history);
        assert!(messages[2]
            .content
            .as_deref()
            .unwrap()
            .contains("data:image/"));
        assert!(messages[4]
            .content
            .as_deref()
            .unwrap()
            .contains("data:image/"));
        assert!(!messages[0]
            .content
            .as_deref()
            .unwrap()
            .contains("data:image/"));
    }

    /// A sentence that merely mentions a data URL is prose, not pixels, and is left as written.
    #[test]
    fn prose_about_an_image_is_not_elided() {
        let history = vec![
            stored(
                1,
                Message::user("the format is data:image/png;base64,... and so on"),
            ),
            stored(2, Message::assistant("done")),
            stored(3, Message::user(screenshot('A'))),
            stored(4, Message::assistant("done")),
            stored(5, Message::user(screenshot('B'))),
        ];

        let messages = sendable_messages(&history);
        assert_eq!(
            messages[0].content.as_deref(),
            Some("the format is data:image/png;base64,... and so on")
        );
    }

    fn call(id: &str) -> crate::types::ToolCall {
        crate::types::ToolCall {
            id: id.to_string(),
            name: "read_file".to_string(),
            arguments: serde_json::json!({ "path": "a.rs" }),
            signature: None,
        }
    }

    /// A round the model completed is replayed whole: the call and its answer both stay.
    #[test]
    fn an_answered_tool_round_is_replayed() {
        let history = vec![
            stored(1, Message::user("read the file")),
            stored(
                2,
                Message::assistant_with_tools(vec![call("call-1"), call("call-2")]),
            ),
            stored(
                3,
                Message::tool(crate::types::ToolResult::success("call-1", "one")),
            ),
            stored(
                4,
                Message::tool(crate::types::ToolResult::success("call-2", "two")),
            ),
            stored(5, Message::assistant("both read")),
        ];

        let messages = sendable_messages(&history);
        assert_eq!(messages.len(), 5, "{messages:?}");
        assert_eq!(messages[1].tool_calls.len(), 2);
    }

    /// An interrupted turn leaves the assistant row that asked for tools and not every answer.
    /// The unanswered call would make the next request invalid, so the whole incomplete round is
    /// dropped — including the answers that did land, which have nothing left to answer.
    #[test]
    fn an_unanswered_tool_round_is_not_replayed() {
        let history = vec![
            stored(1, Message::user("read both files")),
            stored(
                2,
                Message::assistant_with_tools(vec![call("call-1"), call("call-2")]),
            ),
            stored(
                3,
                Message::tool(crate::types::ToolResult::success("call-1", "one")),
            ),
            stored(4, Message::user("never mind, do something else")),
        ];

        let messages = sendable_messages(&history);
        assert!(
            messages.iter().all(|message| message.tool_calls.is_empty()),
            "no unanswered call survives: {messages:?}"
        );
        assert!(
            messages.iter().all(|message| message.role != Role::Tool),
            "its partial answers go with it: {messages:?}"
        );
        assert_eq!(messages.len(), 2, "{messages:?}");
        assert_eq!(
            messages[1].content.as_deref(),
            Some("never mind, do something else")
        );
    }

    fn tool_round(seq: i64, id: &str, body: &str) -> Vec<StoredMessage> {
        vec![
            stored(seq, Message::assistant_with_tools(vec![call(id)])),
            stored(
                seq + 1,
                Message::tool(crate::types::ToolResult::success(id, body)),
            ),
        ]
    }

    /// Old tool results are clipped to a head and tail; the newest few stay whole, because they are
    /// the work the model is still acting on.
    #[test]
    fn only_the_newest_tool_results_keep_their_text() {
        let body = format!("begin{}end", "x".repeat(20_000));
        let mut history = vec![stored(1, Message::user("go"))];
        for index in 0..8 {
            let id = format!("call-{index}");
            history.extend(tool_round(2 + index as i64 * 2, &id, &body));
        }

        let messages = sendable_messages(&history);
        let results: Vec<&Message> = messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .collect();
        assert_eq!(results.len(), 8);

        for result in &results[..2] {
            let text = &result.tool_result.as_ref().unwrap().content;
            assert!(text.len() < body.len(), "older result is clipped");
            assert!(text.contains(TOOL_RESULT_CLIPPED), "{text}");
            assert!(text.starts_with("begin"), "the head survives");
            assert!(text.ends_with("end"), "the tail survives");
            assert_eq!(
                result.content.as_deref(),
                Some(text.as_str()),
                "both copies of the text are clipped"
            );
        }
        for result in &results[2..] {
            assert_eq!(&result.tool_result.as_ref().unwrap().content, &body);
        }
    }

    /// Even the newest result has a ceiling: a row written before the dispatch cap can be
    /// megabytes, and no single answer may fill the window alone.
    #[test]
    fn a_fresh_tool_result_is_still_capped() {
        let body = format!("begin{}end", "x".repeat(250_000));
        let history = vec![
            stored(1, Message::user("go")),
            stored(2, Message::assistant_with_tools(vec![call("call-big")])),
            stored(
                3,
                Message::tool(crate::types::ToolResult::success("call-big", &body)),
            ),
        ];

        let messages = sendable_messages(&history);
        let text = &messages[2].tool_result.as_ref().unwrap().content;
        assert!(text.len() <= FRESH_TOOL_RESULT_MAX_CHARS);
        assert!(text.starts_with("begin"));
        assert!(text.ends_with("end"));
        assert!(text.contains(TOOL_RESULT_CLIPPED));
    }

    /// Old reasoning is no longer replayed; the newest blocks keep theirs.
    #[test]
    fn only_the_newest_reasoning_is_replayed() {
        let mut history = vec![stored(1, Message::user("go"))];
        for index in 0..6 {
            let mut message = Message::assistant(format!("answer {index}"));
            message.reasoning = Some(format!("thought {index} {}", "r".repeat(2_000)));
            history.push(stored(2 + index, message));
        }

        let messages = sendable_messages(&history);
        let assistant: Vec<&Message> = messages
            .iter()
            .filter(|message| message.role == Role::Assistant)
            .collect();
        assert_eq!(assistant.len(), 6);

        for message in &assistant[..2] {
            assert!(message.reasoning.is_none(), "older reasoning is dropped");
            assert!(message.content.as_deref().unwrap().starts_with("answer"));
        }
        for message in &assistant[2..] {
            assert!(message.reasoning.is_some(), "newest reasoning is kept");
        }
    }

    /// Old thought signatures are cleared, so the provider sends its documented dummy instead of
    /// replaying opaque state for a round the conversation has left behind.
    #[test]
    fn only_the_newest_thought_signatures_are_replayed() {
        let mut history = vec![stored(1, Message::user("go"))];
        for index in 0..12 {
            let id = format!("call-{index}");
            let mut tool_call = call(&id);
            tool_call.signature = Some(format!("sig-{index}-{}", "s".repeat(2_000)));
            history.push(stored(
                2 + index * 2,
                Message::assistant_with_tools(vec![tool_call]),
            ));
            history.push(stored(
                3 + index * 2,
                Message::tool(crate::types::ToolResult::success(&id, "ok")),
            ));
        }

        let messages = sendable_messages(&history);
        let calls: Vec<&crate::types::ToolCall> = messages
            .iter()
            .flat_map(|message| message.tool_calls.iter())
            .collect();
        assert_eq!(calls.len(), 12);
        for tool_call in &calls[..4] {
            assert!(tool_call.signature.is_none(), "old signature is cleared");
        }
        for tool_call in &calls[4..] {
            assert!(tool_call.signature.is_some(), "newest keep theirs");
        }
    }

    /// A retained reasoning block is bounded too. The newest four keep their reasoning, but a
    /// 137k-character block cannot fill the window by itself.
    #[test]
    fn a_retained_reasoning_block_is_capped() {
        let mut message = Message::assistant("answer");
        message.reasoning = Some(format!("begin{}end", "r".repeat(50_000)));
        let history = vec![stored(1, Message::user("go")), stored(2, message)];

        let messages = sendable_messages(&history);
        let reasoning = messages[1].reasoning.as_deref().unwrap();
        assert!(reasoning.len() <= REPLAYED_REASONING_MAX_CHARS);
        assert!(reasoning.starts_with("begin"));
        assert!(reasoning.ends_with("end"));
        assert!(reasoning.contains(REASONING_CLIPPED));
    }

    /// Old call arguments keep their JSON shape but replace long strings with a whole-value
    /// placeholder so no head/tail fragment remains for the model to imitate; the newest rounds
    /// stay whole because the model may still be acting on exactly what it asked for.
    #[test]
    fn old_tool_call_arguments_are_replaced_whole_but_keep_their_shape() {
        let body = format!("BEGIN-MARK{}END-MARK", "x".repeat(20_000));
        let mut history = vec![stored(1, Message::user("go"))];
        for index in 0..8 {
            let id = format!("call-{index}");
            let mut tool_call = call(&id);
            tool_call.arguments = serde_json::json!({
                "path": "src/a.rs",
                "content": body,
                "options": { "dry_run": false, "note": "keep me" }
            });
            history.push(stored(
                2 + index * 2,
                Message::assistant_with_tools(vec![tool_call]),
            ));
            history.push(stored(
                3 + index * 2,
                Message::tool(crate::types::ToolResult::success(&id, "ok")),
            ));
        }

        let messages = sendable_messages(&history);
        let calls: Vec<&crate::types::ToolCall> = messages
            .iter()
            .flat_map(|message| message.tool_calls.iter())
            .collect();
        assert_eq!(calls.len(), 8);

        let expected_chars = format!("{} chars", body.chars().count());
        for tool_call in &calls[..4] {
            let content = tool_call.arguments["content"].as_str().unwrap();
            assert!(content.starts_with(REPLAY_OMISSION_OPEN));
            assert!(!content.contains("BEGIN-MARK"));
            assert!(!content.contains("END-MARK"));
            assert!(content.len() < 400, "old argument placeholder is concise");
            assert!(content.contains(&expected_chars));
            assert_eq!(
                tool_call.arguments["path"].as_str(),
                Some("src/a.rs"),
                "a short sibling stays readable"
            );
            assert_eq!(
                tool_call.arguments["options"]["note"].as_str(),
                Some("keep me"),
                "nested short values are untouched"
            );
        }
        for tool_call in &calls[4..] {
            assert_eq!(
                tool_call.arguments["content"].as_str(),
                Some(body.as_str()),
                "the newest rounds keep their arguments whole"
            );
        }
    }

    /// Old terminal commands are executable code, not body payloads: clipping one inserts a
    /// placeholder into the script and turns a replayed command into a syntax error.
    #[test]
    fn old_terminal_commands_are_never_clipped() {
        let command = format!(
            "python3 - <<'PY'\n{}print('done')\nPY",
            "print('a long line of code')\n".repeat(100)
        );
        assert!(command.len() > STALE_ARGUMENT_STRING_CHARS);
        let mut history = vec![stored(1, Message::user("go"))];
        for index in 0..8 {
            let id = format!("call-{index}");
            let mut tool_call = call(&id);
            tool_call.name = "terminal".to_string();
            tool_call.arguments = serde_json::json!({ "command": command });
            history.push(stored(
                2 + index * 2,
                Message::assistant_with_tools(vec![tool_call]),
            ));
            history.push(stored(
                3 + index * 2,
                Message::tool(crate::types::ToolResult::success(&id, "done")),
            ));
        }

        let messages = sendable_messages(&history);
        let calls: Vec<&crate::types::ToolCall> = messages
            .iter()
            .flat_map(|message| message.tool_calls.iter())
            .collect();
        assert_eq!(calls.len(), 8);
        for tool_call in &calls {
            let cmd = tool_call.arguments["command"].as_str().unwrap();
            assert_eq!(
                cmd,
                command.as_str(),
                "the entire terminal command survives replay"
            );
            assert!(!cmd.contains(LEGACY_TOOL_ARGUMENT_CLIPPED));
            assert!(!cmd.contains(REPLAY_OMISSION_OPEN));
        }
    }

    #[test]
    fn find_replay_marker_flags_every_placeholder_but_not_source_spelling() {
        let body = "x".repeat(2_000);
        let mut history = vec![stored(1, Message::user("go"))];
        for index in 0..5 {
            let id = format!("call-{index}");
            let mut tool_call = call(&id);
            tool_call.arguments = serde_json::json!({ "content": body });
            history.push(stored(
                2 + index * 2,
                Message::assistant_with_tools(vec![tool_call]),
            ));
            history.push(stored(
                3 + index * 2,
                Message::tool(crate::types::ToolResult::success(&id, "ok")),
            ));
        }
        let messages = sendable_messages(&history);
        let replayed_placeholder = messages[1].tool_calls[0].arguments["content"]
            .as_str()
            .unwrap();
        assert_eq!(
            find_replay_marker(replayed_placeholder),
            Some(REPLAY_OMISSION_OPEN)
        );
        assert_eq!(
            find_replay_marker(&format!("before{LEGACY_TOOL_ARGUMENT_CLIPPED}after")),
            Some(LEGACY_TOOL_ARGUMENT_CLIPPED)
        );
        assert_eq!(
            find_replay_marker(&format!("before{TOOL_RESULT_CLIPPED}after")),
            Some(TOOL_RESULT_CLIPPED)
        );
        assert_eq!(
            find_replay_marker(
                r#"const X: &str = "\n\n[tool argument clipped when replayed: middle omitted]\n\n";"#
            ),
            None
        );
        assert_eq!(find_replay_marker("omitted on replay"), None);
    }

    /// The row bound is not a context bound: when the replayed messages exceed the token budget,
    /// the oldest non-summary messages go first and a summary always survives.
    #[test]
    fn replayed_history_is_trimmed_to_a_token_budget() {
        let body = "x".repeat(20_000);
        let mut history = vec![StoredMessage {
            id: 1,
            seq: 1,
            message: Message::system("summary of the oldest turns"),
            is_summary: true,
            is_compacted: false,
        }];
        for index in 0..10 {
            let id = format!("call-{index}");
            history.push(stored(2 + index * 2, Message::user(format!("ask {index}"))));
            history.push(stored(
                3 + index * 2,
                Message::assistant_with_tools(vec![call(&id)]),
            ));
            history.push(stored(
                4 + index * 2,
                Message::tool(crate::types::ToolResult::success(&id, &body)),
            ));
        }

        let untrimmed = sendable_messages(&history);
        let untrimmed_len = untrimmed.len();
        let trimmed = trim_messages_to_tokens(untrimmed, 20_000);

        assert!(
            trimmed.iter().any(|message| message.role == Role::System),
            "the summary survives"
        );
        assert!(
            trimmed.len() < untrimmed_len,
            "the oldest messages were dropped"
        );
        let tokens = super::super::compaction::heuristic_tokens(&trimmed) as usize;
        assert!(
            tokens <= 20_000,
            "the kept transcript fits: {tokens} tokens"
        );
        let first_non_summary = trimmed.iter().find(|message| message.role != Role::System);
        assert!(
            first_non_summary.is_none_or(|message| message.role != Role::Tool),
            "the trim does not leave an orphaned tool result at the start"
        );
    }

    /// A trim retires the usage reports on the kept vector: a kept row's report covers the
    /// whole pre-trim request, so forwarding it would make the gauge and the fold bar read
    /// the untrimmed size of a transcript that will never be sent again.
    #[test]
    fn a_trim_retires_the_usage_reports_of_dropped_rows() {
        let body = "y".repeat(8_000);
        let usage = crate::types::TokenUsage {
            prompt_tokens: 400_000,
            completion_tokens: 7,
            total_tokens: 400_007,
            cached_tokens: 0,
        };
        let mut history = Vec::new();
        for index in 0..6 {
            let mut assistant = Message::assistant("done");
            assistant.usage = Some(usage.clone());
            history.push(stored(index * 2 + 1, Message::user(body.clone())));
            history.push(stored(index * 2 + 2, assistant));
        }

        let untrimmed = sendable_messages(&history);
        let trimmed = trim_messages_to_tokens(untrimmed, 1_000);

        assert!(
            trimmed.len() < history.len(),
            "the oldest rows were dropped to fit the budget"
        );
        assert!(
            trimmed.iter().all(|message| message.usage.is_none()),
            "no pre-trim usage report survives on the kept vector"
        );
        let estimated = super::super::compaction::estimate_tokens(&trimmed).tokens;
        assert!(
            estimated <= 1_500,
            "the gauge measures the trimmed vector, not the pre-trim request: {estimated}"
        );
    }
}
