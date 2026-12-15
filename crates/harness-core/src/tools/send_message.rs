//! Interim progress reporting for persistent Work turns.
//!
//! A persistent turn stays open across what used to be separate turns: the
//! model works, waits with `sleep`, and reports here instead of ending the
//! turn with a final answer. `send_message` delivers that report to the
//! user *without* ending the turn — the persistent equivalent of not
//! walking away after the first useful sentence.
//!
//! Delivery is UI-only: the text is emitted as
//! [`crate::agent::AgentEvent::PersistentMessage`] through the turn's
//! session scope (see [`crate::session_context`]), never appended to the
//! transcript. Replaying it would make a resumed session read its own
//! progress notes as user messages, which is exactly the duplication
//! persistent mode exists to avoid. The tool is only *advertised* while a
//! persistent run is armed (`Agent::turn_tools`); called outside one, it
//! reports an error so a model that tries anyway learns its plain answer
//! is the channel that ends the turn.

use async_trait::async_trait;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent::AgentEvent;
use crate::error::HarnessError;
use crate::session_context;
use crate::traits::Tool;
use crate::types::ToolResult;

/// Tool name the model calls to send an interim persistent-mode message.
pub const SEND_MESSAGE_TOOL: &str = "send_message";

/// Sends an interim user-visible message during a persistent Work turn.
///
/// Stateless: the armed controls and the observer both ride in the turn's
/// session scope, so one registration serves every session and arming is
/// purely a host-side decision on the agent.
pub struct SendMessageTool;

#[async_trait]
impl Tool for SendMessageTool {
    fn name(&self) -> &str {
        SEND_MESSAGE_TOOL
    }

    fn description(&self) -> &str {
        "Send an interim message to the user while work continues in this same turn (persistent mode). Use for progress, findings, or a question you need answered; the turn does NOT end. Do not repeat a message you already sent, and do not duplicate text you will also send as your final answer."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "description": "The interim message to show the user now, while work continues."
                }
            },
            "required": ["message"]
        })
    }

    fn is_mutating(&self) -> bool {
        false
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let Some(message) = arguments
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(ToolResult::error(
                call_id,
                "send_message requires a non-empty 'message' string",
            ));
        };
        let controls = match session_context::current_persistent() {
            Some(controls) if controls.is_armed() => controls,
            _ => {
                return Ok(ToolResult::error(
                    call_id,
                    "Persistent mode is not armed for this turn; \
                     send your message as your normal reply instead.",
                ));
            }
        };
        let _ = controls;
        match session_context::current_observer() {
            Some(observer) => {
                observer(AgentEvent::PersistentMessage {
                    text: message.to_string(),
                });
                Ok(ToolResult::success(
                    call_id,
                    "Message sent to the user. Continue working in this turn; \
                     end only with <goal_complete> or <goal_blocked: reason> \
                     when the objective is settled.",
                ))
            }
            None => Ok(ToolResult::success(
                call_id,
                "No live channel to the user on this surface; your next \
                 plain answer will reach them. Continue working in this turn.",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::PersistentControls;

    #[tokio::test]
    async fn send_message_refuses_when_not_persistent() {
        let tool = SendMessageTool;
        let res = tool
            .execute("c1", &json!({"message": "hi"}), &CancellationToken::new())
            .await
            .unwrap();
        assert!(res.is_error, "{}", res.content);
        assert!(res.content.contains("not armed"), "{}", res.content);
    }

    #[tokio::test]
    async fn send_message_requires_text() {
        let tool = SendMessageTool;
        let res = tool
            .execute("c2", &json!({"message": "  "}), &CancellationToken::new())
            .await
            .unwrap();
        assert!(res.is_error, "{}", res.content);
    }

    #[tokio::test]
    async fn send_message_without_observer_still_continues_the_turn() {
        let tool = SendMessageTool;
        let controls = PersistentControls::new("objective", None, 0, 3, 3);
        let res = session_context::scope_with_channels("s1", None, None, Some(controls), async {
            tool.execute(
                "c3",
                &json!({"message": "halfway"}),
                &CancellationToken::new(),
            )
            .await
            .unwrap()
        })
        .await;
        assert!(!res.is_error, "{}", res.content);
        assert!(res.content.contains("next"), "{}", res.content);
    }

    #[tokio::test]
    async fn send_message_reaches_the_observer() {
        use std::sync::{Arc, Mutex};
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let observer: crate::agent::AgentObserver = Arc::new(move |event| {
            if let AgentEvent::PersistentMessage { text } = event {
                sink.lock().unwrap_or_else(|e| e.into_inner()).push(text);
            }
        });
        let tool = SendMessageTool;
        let controls = PersistentControls::new("objective", None, 0, 3, 3);
        let res = session_context::scope_with_channels(
            "s1",
            None,
            Some(observer),
            Some(controls),
            async {
                tool.execute(
                    "c4",
                    &json!({"message": "halfway"}),
                    &CancellationToken::new(),
                )
                .await
                .unwrap()
            },
        )
        .await;
        assert!(!res.is_error, "{}", res.content);
        let seen = seen.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(seen.as_slice(), ["halfway"]);
    }
}
