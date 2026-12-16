//! The `hand_back` tool: how finished coding is handed off for verification.
//!
//! An orchestrator preset runs two models over one conversation — a planner that reads and plans,
//! and a second model that does the coding under the ordinary prompt, told nothing about being
//! an executor beyond this tool. The turn loop reads this call's *arguments* and ends that
//! model's turn with the hand-off they describe; the tool itself has nothing to do beyond
//! leaving a row in the transcript for the planner to read.

use async_trait::async_trait;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::error::HarnessError;
use crate::traits::Tool;
use crate::types::ToolResult;

/// Hands finished coding off for verification, in the same session and the same transcript.
pub struct HandBackTool;

#[async_trait]
impl Tool for HandBackTool {
    fn name(&self) -> &str {
        "hand_back"
    }

    fn description(&self) -> &str {
        "Hand the finished coding off for verification. Call it with `done: true` once the work \
         is fully applied and checked, or with `done: false` when you hit friction: a check that \
         has now failed twice, behaviour that diverges from the plan, or a design choice the \
         plan did not settle. Do not call it while you are still making progress — reaching the \
         end of your turn without it reports your message as unfinished work instead."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "report": {
                    "type": "string",
                    "description": "What you did, what you ran and what it printed, and what is \
                                    left or what blocked you. This report is read instead of \
                                    re-reading every file."
                },
                "done": {
                    "type": "boolean",
                    "description": "true when the work is fully applied and verified; false when \
                                    blocked and the plan must be repaired before more work happens."
                }
            },
            "required": ["report", "done"]
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        _arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        // Deliberately does nothing: the loop reads `report` and `done` from the arguments and
        // ends the turn on them. A result that also acted on them would run the hand-off twice.
        Ok(ToolResult::success(call_id, "handed off for verification"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hand_back_is_a_read_tool_that_leaves_a_row() {
        let tool = HandBackTool;
        assert!(!tool.is_mutating());
        let result = tool
            .execute(
                "call_hand_back",
                &json!({ "report": "patched stats.py, sh check.sh is green", "done": true }),
                &CancellationToken::new(),
            )
            .await
            .expect("hand_back executes");
        assert!(!result.is_error);
        assert!(
            result.content.contains("verification") && !result.content.contains("planner"),
            "the receipt names no role: {}",
            result.content
        );
    }

    #[test]
    fn hand_back_requires_a_report_and_a_done_flag() {
        let required = HandBackTool.parameters()["required"].clone();
        assert_eq!(required, json!(["report", "done"]));
    }
}
