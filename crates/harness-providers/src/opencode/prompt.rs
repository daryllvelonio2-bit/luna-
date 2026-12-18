use harness_core::types::{Message, Role};
use serde_json::json;
use sha2::{Digest, Sha256};

/// Must match `harness_core::session::transcript::INLINE_IMAGE_ELIDED` so tail hashing stays
/// invariant before and after Luna elides older inline images during replay.
const INLINE_IMAGE_ELIDED_MARKER: &str =
    "[inline image from an earlier message: pixels not re-sent]";

/// A prompt in the shape the OpenCode routes take it: the conversation as text, and the images
/// pasted into the newest user turn as attachments beside it.
pub struct OpencodePrompt {
    pub text: String,
    pub files: Vec<serde_json::Value>,
}

/// Formats the conversation history for the OpenCode routes.
///
/// A `data:image/...` URL inside the text is not an image to OpenCode — it is hundreds of
/// kilobytes of base64 the model reads as prose, and, depending on how the server splits the
/// message, it can push the instruction out of what the model actually sees. OpenCode has a
/// dedicated attachment field for pixels (`files`), so the URLs are lifted out of the text and
/// handed over there instead.
///
/// Only the newest user turn's images are attached. Images from earlier turns stay in the
/// transcript as the `[image: WxH]` marker the CLI wrote beside them: re-uploading every pasted
/// screenshot on every request would grow each prompt by hundreds of kilobytes and buy the model
/// a second look it cannot act on anymore.
pub fn format_opencode_prompt(messages: &[Message]) -> OpencodePrompt {
    // The turn's instruction is the newest user message, wherever the tool loop has left the
    // tail of the vector. Images in anything older are history; only this turn's pixels are sent.
    let attach_to = messages.iter().rposition(|msg| msg.role == Role::User);

    let mut parts = Vec::new();
    let mut files = Vec::new();
    for (index, msg) in messages.iter().enumerate() {
        let role_label = match msg.role {
            Role::System => "System Instruction",
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => {
                if msg
                    .tool_result
                    .as_ref()
                    .is_some_and(|result| result.is_error)
                {
                    "Tool Error"
                } else {
                    "Tool Output"
                }
            }
        };
        let mut text = String::new();
        if let Some(ref content) = msg.content {
            let (without_images, images) = split_data_urls(content);
            let trimmed = without_images.trim();
            if !trimmed.is_empty() {
                text.push_str(trimmed);
            }
            if Some(index) == attach_to {
                for url in images {
                    files.push(image_attachment(&url, files.len() + 1));
                }
            }
        }
        if let Some(ref result) = msg.tool_result {
            if !text.is_empty() {
                text.push('\n');
            }
            // `Message::tool` stores the answer in `content` too, and it was just appended
            // above: repeating it here sent every tool result to OpenCode twice. Only the
            // call id is added when the body is already in the text.
            if msg.content.as_deref() == Some(result.content.as_str()) {
                text.push_str(&format!("[tool_call_id: {}]", result.call_id));
            } else {
                text.push_str(&format!(
                    "[tool_call_id: {}] {}",
                    result.call_id, result.content
                ));
            }
        }
        if !msg.tool_calls.is_empty() {
            for call in &msg.tool_calls {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&format!("[Tool Call: {}({})]", call.name, call.arguments));
            }
        }
        if !text.is_empty() {
            parts.push(format!("[{}]\n{}", role_label, text));
        }
    }
    let text = if parts.is_empty() {
        "Hello".to_string()
    } else {
        parts.join("\n\n")
    };
    OpencodePrompt { text, files }
}

/// Format only the newest turn plus Luna's per-turn `Active Memories` update when resuming an
/// existing OpenCode session (`opencode run --session <id>`), avoiding re-sending history that
/// OpenCode already owns natively.
pub fn format_opencode_continuation_prompt(
    current_turn: &[Message],
    active_memories: Option<&str>,
) -> OpencodePrompt {
    let attach_to = current_turn.iter().rposition(|msg| msg.role == Role::User);
    let mut parts = Vec::new();
    let mut files = Vec::new();

    if let Some(memories) = active_memories.map(str::trim).filter(|m| !m.is_empty()) {
        parts.push(format!(
            "[System Instruction - Updated Luna Memories for This Turn]\n{}",
            memories
        ));
    }

    for (index, msg) in current_turn.iter().enumerate() {
        let role_label = match msg.role {
            Role::System => "System Instruction",
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => {
                if msg
                    .tool_result
                    .as_ref()
                    .is_some_and(|result| result.is_error)
                {
                    "Tool Error"
                } else {
                    "Tool Output"
                }
            }
        };
        let mut text = String::new();
        if let Some(ref content) = msg.content {
            let (without_images, images) = split_data_urls(content);
            let trimmed = without_images.trim();
            if !trimmed.is_empty() {
                text.push_str(trimmed);
            }
            if Some(index) == attach_to {
                for url in images {
                    files.push(image_attachment(&url, files.len() + 1));
                }
            }
        }
        if !text.is_empty() {
            parts.push(format!("[{}]\n{}", role_label, text));
        }
    }

    let text = if parts.is_empty() {
        "Hello".to_string()
    } else {
        parts.join("\n\n")
    };
    OpencodePrompt { text, files }
}

/// Split `messages` into `(prior_history, current_turn)` around the last `Assistant`/`Tool` reply
/// (skipping leading `System` prompts). On Turn 1 `prior_history` is empty.
pub fn split_opencode_turn_messages(messages: &[Message]) -> (&[Message], &[Message]) {
    let body_start = messages
        .iter()
        .position(|m| m.role != Role::System)
        .unwrap_or(messages.len());
    let body = &messages[body_start..];
    match body
        .iter()
        .rposition(|m| matches!(m.role, Role::Assistant | Role::Tool))
    {
        Some(last_reply_idx) => (&body[..=last_reply_idx], &body[last_reply_idx + 1..]),
        None => (&[], body),
    }
}

/// Normalize a user message before hashing so base64 image URLs and Luna's replay image-elision
/// markers produce the exact same digest across turns.
fn normalize_user_text_for_hash(text: &str) -> String {
    let (without_urls, _) = split_data_urls(text);
    without_urls
        .replace(INLINE_IMAGE_ELIDED_MARKER, "")
        .trim()
        .to_string()
}

/// Deterministic SHA-256 digest of the last `(User(s), Assistant)` turn in `history`.
/// Returns `None` if `history` does not end with a non-empty `Assistant` reply.
pub fn compute_last_turn_tail_hash(history: &[Message]) -> Option<String> {
    let last = history.last()?;
    if last.role != Role::Assistant {
        return None;
    }
    let reply = last.content.as_deref().map(str::trim).unwrap_or("");
    if reply.is_empty() {
        return None;
    }

    // Walk backward across any intermediate `Tool` / `Assistant` tool-call steps that
    // belong to this turn until we reach the `User` message(s) that initiated it.
    let mut user_end = history.len() - 1;
    while user_end > 0 && history[user_end - 1].role != Role::User {
        if history[user_end - 1].role == Role::System {
            return None;
        }
        user_end -= 1;
    }
    let mut user_start = user_end;
    while user_start > 0 && history[user_start - 1].role == Role::User {
        user_start -= 1;
    }
    let user_turns = &history[user_start..user_end];
    if user_turns.is_empty() {
        return None;
    }

    let mut hasher = Sha256::new();
    for msg in user_turns {
        let normalized = msg
            .content
            .as_deref()
            .map(normalize_user_text_for_hash)
            .unwrap_or_default();
        hasher.update(b"U:");
        hasher.update((normalized.len() as u64).to_le_bytes());
        hasher.update(normalized.as_bytes());
    }
    hasher.update(b"A:");
    hasher.update((reply.len() as u64).to_le_bytes());
    hasher.update(reply.as_bytes());

    let digest = hasher.finalize();
    Some(digest.iter().map(|b| format!("{:02x}", b)).collect())
}

/// Compute the expected next `synced_tail_hash` after `current_turn` produces `assistant_reply`.
pub fn compute_completed_turn_tail_hash(
    current_turn: &[Message],
    assistant_reply: &str,
) -> Option<String> {
    let reply = assistant_reply.trim();
    if reply.is_empty() {
        return None;
    }
    let mut turn_pair: Vec<Message> = current_turn
        .iter()
        .filter(|m| m.role == Role::User)
        .cloned()
        .collect();
    if turn_pair.is_empty() {
        return None;
    }
    turn_pair.push(Message::assistant(reply));
    compute_last_turn_tail_hash(&turn_pair)
}

/// The text half of [`format_opencode_prompt`], for callers that cannot forward attachments.
pub fn format_messages_for_opencode(messages: &[Message]) -> String {
    format_opencode_prompt(messages).text
}

/// One `data:image/...;base64,...` URL in the prompt, in the shape OpenCode's `files` field
/// takes: the URL itself is the URI, and the name only exists so a saved attachment has an
/// extension that matches its MIME type.
fn image_attachment(url: &str, ordinal: usize) -> serde_json::Value {
    let subtype = url
        .trim_start_matches("data:image/")
        .split([';', ','])
        .next()
        .unwrap_or("png");
    json!({
        "uri": url,
        "name": format!("pasted-image-{}.{}", ordinal, subtype),
        "description": "image pasted into the chat prompt",
    })
}

/// Split every real inline image URL out of `text`, returning the remaining prose and the URLs.
///
/// A URL runs to the next whitespace and only counts when it carries `;base64,` — the same rule
/// the OpenAI-compatible serializer uses, so prose that mentions `data:image/png` in passing is
/// left alone.
fn split_data_urls(text: &str) -> (String, Vec<String>) {
    if !text.contains("data:image/") {
        return (text.to_string(), Vec::new());
    }

    let mut cleaned = String::with_capacity(text.len());
    let mut urls = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("data:image/") {
        let after = &rest[start..];
        let end = after.find(char::is_whitespace).unwrap_or(after.len());
        if !after[..end].contains(";base64,") {
            cleaned.push_str(&rest[..start + "data:image/".len()]);
            rest = &after["data:image/".len()..];
            continue;
        }
        cleaned.push_str(&rest[..start]);
        urls.push(after[..end].to_string());
        rest = &after[end..];
    }
    cleaned.push_str(rest);
    (cleaned, urls)
}
