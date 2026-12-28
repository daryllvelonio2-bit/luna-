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


    /// Even the newest result has a ceiling: a row written before the dispatch cap can be
    /// megabytes, and no single answer may fill the window alone.


    /// Old reasoning is no longer replayed; the newest blocks keep theirs.


    /// Old thought signatures are cleared, so the provider sends its documented dummy instead of
    /// replaying opaque state for a round the conversation has left behind.


    /// A retained reasoning block is bounded too. The newest four keep their reasoning, but a
    /// 137k-character block cannot fill the window by itself.


    /// Old call arguments keep their JSON shape but replace long strings with a whole-value
    /// placeholder so no head/tail fragment remains for the model to imitate; the newest rounds
    /// stay whole because the model may still be acting on exactly what it asked for.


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
        }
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
    /// Replay shows stored content whole: no tool result, argument, reasoning,
    /// signature, or image is clipped or replaced, however old it is. The token
    /// trim (window bound) is the only thing that drops rows, and it drops
    /// whole oldest messages rather than editing the kept ones.
    #[test]
    fn replay_shows_stored_content_whole() {
        let body = format!("BEGIN{}END", "x".repeat(50_000));
        let image = format!("look\ndata:image/png;base64,{}\n", "A".repeat(200));
        let mut signed = call("call-1");
        signed.signature = Some("sig".repeat(1_000));
        let mut reasoning_msg = Message::assistant_with_tools(vec![signed]);
        reasoning_msg.reasoning = Some("r".repeat(30_000));
        let history = vec![
            stored(1, Message::user("read it")),
            stored(2, reasoning_msg),
            stored(3, Message::tool(crate::types::ToolResult::success("call-1", body.clone()))),
            stored(4, Message::user(image.clone())),
            stored(5, Message::assistant("done")),
        ];

        let messages = sendable_messages(&history);
        assert_eq!(messages.len(), 5, "{messages:?}");
        let replayed_body = messages[2].tool_result.as_ref().unwrap().content.as_str();
        assert_eq!(replayed_body, body.as_str(), "tool result replays whole");
        let sig = messages[1].tool_calls[0].signature.as_deref().unwrap_or("");
        assert_eq!(sig.len(), 3_000, "thought signature replays whole");
        let reasoning = messages[1].reasoning.as_deref().unwrap_or("");
        assert_eq!(reasoning.len(), 30_000, "reasoning replays whole");
        assert_eq!(
            messages[3].content.as_deref(),
            Some(image.as_str()),
            "inline image replays whole"
        );
    }
}
