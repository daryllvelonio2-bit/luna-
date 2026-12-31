//! Verbatim conversation context handoff and delta tracking for headless CLIs.
//!
//! Headless CLI sessions (`agy acp`, `claude stream-json`, `codex app-server`)
//! keep their own turn history once started, so:
//! - Switching onto a CLI inside an existing Luna conversation must send the
//!   **full verbatim** prior context (never a summary) on that turn.
//! - Consecutive turns on the same CLI send only the new user prompt.
//! - Switching away to another provider and back sends the exact verbatim turns
//!   that occurred in between.
//! - If Luna's transcript is compacted, truncated, or edited so the previously
//!   synced prefix no longer matches, the full current context is resent.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use harness_core::{Message, Role};

/// Per-`(driver, luna_session_id)` record of which messages the CLI session has seen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncedContextState {
    /// Fingerprints of every message through the last user prompt sent cleanly.
    pub sent_hashes: Vec<u64>,
    /// Normalized hash of the CLI's own assistant reply on the last clean turn.
    pub last_reply_hash: Option<u64>,
}

/// Prepared prompt payload plus the fingerprint vector to commit once the turn succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPrompt {
    pub text: String,
    pub pending_hashes: Vec<u64>,
}

/// Hash normalized text so minor trailing whitespace differences match across turns.
pub fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.trim().hash(&mut hasher);
    hasher.finish()
}

/// Deterministic fingerprint of one Luna [`Message`].
pub fn hash_message(msg: &Message) -> u64 {
    let mut hasher = DefaultHasher::new();
    match msg.role {
        Role::System => 0u8,
        Role::User => 1u8,
        Role::Assistant => 2u8,
        Role::Tool => 3u8,
    }
    .hash(&mut hasher);
    msg.content
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .hash(&mut hasher);
    for call in &msg.tool_calls {
        call.id.hash(&mut hasher);
        call.name.hash(&mut hasher);
        call.arguments.to_string().hash(&mut hasher);
    }
    if let Some(res) = &msg.tool_result {
        res.call_id.hash(&mut hasher);
        res.is_error.hash(&mut hasher);
        res.content.trim().hash(&mut hasher);
    }
    hasher.finish()
}

/// Build the prompt to send to a headless CLI, prepending the full verbatim
/// context (or exact unseen verbatim delta) when the CLI has not seen it yet.
pub fn prepare_prompt(messages: &[Message], synced: Option<&SyncedContextState>) -> PreparedPrompt {
    let Some(last_user_idx) = messages.iter().rposition(|m| m.role == Role::User) else {
        return PreparedPrompt {
            text: "Continue.".to_string(),
            pending_hashes: Vec::new(),
        };
    };

    let latest_prompt = messages[last_user_idx]
        .content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Continue.");

    let all_hashes: Vec<u64> = messages[..=last_user_idx]
        .iter()
        .map(hash_message)
        .collect();
    let history_hashes = &all_hashes[..last_user_idx];
    let history = &messages[..last_user_idx];

    let unseen: &[Message] = match synced {
        Some(state)
            if !state.sent_hashes.is_empty()
                && history_hashes.len() >= state.sent_hashes.len()
                && history_hashes[..state.sent_hashes.len()] == state.sent_hashes[..] =>
        {
            let delta = &history[state.sent_hashes.len()..];
            // Skip the CLI's own assistant reply that immediately followed its last turn;
            // it already has that turn inside its native session.
            if let Some(first) = delta.first() {
                if first.role == Role::Assistant && first.tool_calls.is_empty() {
                    let matches_own = match (
                        first
                            .content
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                        state.last_reply_hash,
                    ) {
                        (Some(text), Some(expected)) => hash_text(text) == expected,
                        (None, _) => true,
                        _ => false,
                    };
                    if matches_own {
                        &delta[1..]
                    } else {
                        delta
                    }
                } else {
                    delta
                }
            } else {
                delta
            }
        }
        _ => history,
    };

    let formatted_context = format_context_messages(unseen);
    let text = if formatted_context.is_empty() {
        latest_prompt.to_string()
    } else {
        format!(
            "<conversation_context>\n{formatted_context}\n</conversation_context>\n\n{latest_prompt}"
        )
    };

    PreparedPrompt {
        text,
        pending_hashes: all_hashes,
    }
}

/// Format Luna messages verbatim using the same role/tool labels as `opencode/prompt.rs`.
pub fn format_context_messages(messages: &[Message]) -> String {
    let mut parts = Vec::new();
    for msg in messages {
        let role_label = match msg.role {
            Role::System => "System Instruction",
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => {
                if msg.tool_result.as_ref().is_some_and(|r| r.is_error) {
                    "Tool Error"
                } else {
                    "Tool Output"
                }
            }
        };

        let mut text = String::new();
        if let Some(content) = msg
            .content
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            text.push_str(content);
        } else if let Some(res) = &msg.tool_result {
            let trimmed = res.content.trim();
            if !trimmed.is_empty() {
                text.push_str(trimmed);
            }
        }
        for call in &msg.tool_calls {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("[Tool Call: {}({})]", call.name, call.arguments));
        }
        if !text.is_empty() {
            parts.push(format!("[{role_label}]\n{text}"));
        }
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::{ToolCall, ToolResult};
    use serde_json::json;

    #[test]
    fn first_turn_on_existing_chat_sends_full_verbatim_context() {
        let messages = vec![
            Message::system("You are Luna."),
            Message::user("My project is SmartLab."),
            Message::assistant("Got it!"),
            Message::user("What is my project?"),
        ];
        let prepared = prepare_prompt(&messages, None);
        assert!(prepared
            .text
            .contains("[System Instruction]\nYou are Luna."));
        assert!(prepared.text.contains("[User]\nMy project is SmartLab."));
        assert!(prepared.text.contains("[Assistant]\nGot it!"));
        assert!(prepared.text.ends_with("What is my project?"));
        assert_eq!(prepared.pending_hashes.len(), 4);
    }

    #[test]
    fn consecutive_turn_on_same_cli_skips_own_previous_reply() {
        let turn1 = vec![Message::system("Sys"), Message::user("First question")];
        let p1 = prepare_prompt(&turn1, None);
        let synced = SyncedContextState {
            sent_hashes: p1.pending_hashes,
            last_reply_hash: Some(hash_text("First answer")),
        };

        let turn2 = vec![
            Message::system("Sys"),
            Message::user("First question"),
            Message::assistant("First answer"),
            Message::user("Second question"),
        ];
        let p2 = prepare_prompt(&turn2, Some(&synced));
        assert_eq!(p2.text, "Second question");
        assert_eq!(p2.pending_hashes.len(), 4);
    }

    #[test]
    fn round_trip_switch_sends_exact_unseen_foreign_turns() {
        let turn1 = vec![Message::user("Start on agy")];
        let p1 = prepare_prompt(&turn1, None);
        let synced = SyncedContextState {
            sent_hashes: p1.pending_hashes,
            last_reply_hash: Some(hash_text("Agy reply 1")),
        };

        let turn_back = vec![
            Message::user("Start on agy"),
            Message::assistant("Agy reply 1"),
            Message::user("Switched to opencode"),
            Message {
                role: Role::Assistant,
                content: None,
                reasoning: None,
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: json!({"path": "main.rs"}),
                    signature: None,
                }],
                tool_result: None,
                usage: None,
            },
            Message {
                role: Role::Tool,
                content: None,
                reasoning: None,
                tool_calls: vec![],
                tool_result: Some(ToolResult::success("c1", "fn main() {}")),
                usage: None,
            },
            Message::assistant("Opencode read main.rs"),
            Message::user("Back on agy now"),
        ];
        let p2 = prepare_prompt(&turn_back, Some(&synced));
        assert!(!p2.text.contains("Agy reply 1"));
        assert!(!p2.text.contains("Start on agy"));
        assert!(p2.text.contains("[User]\nSwitched to opencode"));
        assert!(p2.text.contains("[Tool Call: read_file("));
        assert!(p2.text.contains("[Tool Output]\nfn main() {}"));
        assert!(p2.text.contains("[Assistant]\nOpencode read main.rs"));
        assert!(p2.text.ends_with("Back on agy now"));
    }

    #[test]
    fn compacted_or_edited_history_resends_full_context() {
        let old = vec![
            Message::user("Old 1"),
            Message::assistant("Old A1"),
            Message::user("Old 2"),
        ];
        let p_old = prepare_prompt(&old, None);
        let synced = SyncedContextState {
            sent_hashes: p_old.pending_hashes,
            last_reply_hash: Some(hash_text("Old A2")),
        };

        let compacted = vec![
            Message::system("Compacted summary"),
            Message::user("Follow-up after compaction"),
        ];
        let p_new = prepare_prompt(&compacted, Some(&synced));
        assert!(p_new
            .text
            .contains("[System Instruction]\nCompacted summary"));
        assert!(p_new.text.ends_with("Follow-up after compaction"));
    }
}
