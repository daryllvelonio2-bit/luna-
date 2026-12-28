//! Team collaboration & orchestrator control tools:
//! - `team_message`: send a message to a teammate or `"all"` (available to every member)
//! - `team_inbox`: read (and optionally clear) pending messages sent to you
//! - `team_board`: read, replace, or append to the shared `BOARD.md`
//! - `team_status`: inspect every team member's live status, role/job, latest tool, unread count
//! - `team_pause`: pause a worker member (orchestrator-only)
//! - `team_kill`: stop/mark killed a worker member (orchestrator-only)

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::error::HarnessError;
use crate::team::{
    normalize_team_slug, read_all_member_states, read_board, read_member_state, read_team_inbox,
    send_team_message, write_board, write_member_state, TeamManifest, TeamMessage,
};
use crate::traits::{Tool, ToolRegistry};
use crate::types::ToolResult;

/// Delivered after `team_message` persists a message: the host (daemon)
/// wakes each recipient through its normal send path (idle turn start /
/// busy steer). `None` keeps the old mailbox-only behavior for hosts that
/// cannot wake sessions (tests, headless tools checks).
pub type TeamWakeCallback = std::sync::Arc<dyn Fn(&TeamManifest, &TeamMessage) + Send + Sync>;

/// Shared runtime identity bound to one team member's tool registry.
/// No `Debug`: the wake callback is a trait object without one.
#[derive(Clone)]
pub struct TeamToolContext {
    pub manifest: TeamManifest,
    pub self_name: String,
    pub is_orchestrator: bool,
    pub wake: Option<TeamWakeCallback>,
}

impl TeamToolContext {
    pub fn new(
        manifest: TeamManifest,
        self_name: impl Into<String>,
        is_orchestrator: bool,
    ) -> Self {
        Self {
            manifest,
            self_name: self_name.into(),
            is_orchestrator,
            wake: None,
        }
    }

    pub fn with_wake(mut self, wake: TeamWakeCallback) -> Self {
        self.wake = Some(wake);
        self
    }
}

/// Register collaboration tools for every team member, plus orchestrator-only control tools
/// strictly when `is_orchestrator` is true.
pub async fn register_team_tools(
    registry: &Arc<dyn ToolRegistry>,
    manifest: TeamManifest,
    self_name: impl Into<String>,
    is_orchestrator: bool,
) -> Result<(), HarnessError> {
    register_team_tools_with_wake(registry, manifest, self_name, is_orchestrator, None).await
}

/// Same as [`register_team_tools`] with a wake callback invoked after every
/// `team_message` persists (see [`TeamWakeCallback`]).
pub async fn register_team_tools_with_wake(
    registry: &Arc<dyn ToolRegistry>,
    manifest: TeamManifest,
    self_name: impl Into<String>,
    is_orchestrator: bool,
    wake: Option<TeamWakeCallback>,
) -> Result<(), HarnessError> {
    let mut ctx = TeamToolContext::new(manifest, self_name, is_orchestrator);
    if let Some(wake) = wake {
        ctx = ctx.with_wake(wake);
    }
    registry
        .register(Arc::new(TeamMessageTool { ctx: ctx.clone() }))
        .await?;
    registry
        .register(Arc::new(TeamInboxTool { ctx: ctx.clone() }))
        .await?;
    registry
        .register(Arc::new(TeamBoardTool { ctx: ctx.clone() }))
        .await?;
    registry
        .register(Arc::new(TeamStatusTool { ctx: ctx.clone() }))
        .await?;
    if is_orchestrator {
        registry
            .register(Arc::new(TeamPauseTool { ctx: ctx.clone() }))
            .await?;
        registry.register(Arc::new(TeamKillTool { ctx })).await?;
    }
    Ok(())
}

/// `team_message` — send a direct or broadcast message to teammates via the team inbox bus.
pub struct TeamMessageTool {
    pub ctx: TeamToolContext,
}

#[async_trait]
impl Tool for TeamMessageTool {
    fn name(&self) -> &str {
        "team_message"
    }

    fn description(&self) -> &str {
        "Send a message to a teammate by name or to \"all\" teammates. Writes to the shared team message log and recipient inbox(es)."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "to": {
                    "type": "string",
                    "description": "Teammate name (or \"all\" to broadcast to every other teammate)."
                },
                "body": {
                    "type": "string",
                    "description": "Clear, concise message body."
                },
                "kind": {
                    "type": "string",
                    "description": "Optional message kind such as \"message\", \"handoff\", \"question\", \"status\", or \"task\".",
                    "default": "message"
                }
            },
            "required": ["to", "body"]
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let Some(to) = arguments.get("to").and_then(|v| v.as_str()).map(str::trim) else {
            return Ok(ToolResult::error(call_id, "missing required field: to"));
        };
        let Some(body) = arguments
            .get("body")
            .and_then(|v| v.as_str())
            .map(str::trim)
        else {
            return Ok(ToolResult::error(call_id, "missing required field: body"));
        };
        if to.is_empty() || body.is_empty() {
            return Ok(ToolResult::error(
                call_id,
                "`to` and `body` must be non-empty",
            ));
        }
        let kind = arguments
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("message");

        let to_slug = normalize_team_slug(to);
        if to_slug != "all"
            && !self
                .ctx
                .manifest
                .members
                .iter()
                .any(|m| normalize_team_slug(&m.name) == to_slug)
        {
            let known: Vec<&str> = self
                .ctx
                .manifest
                .members
                .iter()
                .map(|m| m.name.as_str())
                .collect();
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "unknown teammate '{to}'. Valid recipients: {} or \"all\"",
                    known.join(", ")
                ),
            ));
        }

        let msg = send_team_message(&self.ctx.manifest, &self.ctx.self_name, to, kind, body)?;
        if let Some(wake) = &self.ctx.wake {
            wake(&self.ctx.manifest, &msg);
        }
        Ok(ToolResult::success(
            call_id,
            json!({
                "ok": true,
                "id": msg.id,
                "from": msg.from,
                "to": msg.to,
                "kind": msg.kind,
                "ts": msg.ts,
            })
            .to_string(),
        ))
    }
}

/// `team_inbox` — read pending messages delivered to this member's inbox.
pub struct TeamInboxTool {
    pub ctx: TeamToolContext,
}

#[async_trait]
impl Tool for TeamInboxTool {
    fn name(&self) -> &str {
        "team_inbox"
    }

    fn description(&self) -> &str {
        "Read messages waiting in your team inbox. Pass clear=false to peek without marking read."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "clear": {
                    "type": "boolean",
                    "description": "Whether to clear the inbox after reading (default true).",
                    "default": true
                }
            }
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let clear = arguments
            .get("clear")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let msgs = read_team_inbox(&self.ctx.manifest.team_dir, &self.ctx.self_name, clear)?;
        if let Some(me) = self
            .ctx
            .manifest
            .members
            .iter()
            .find(|m| normalize_team_slug(&m.name) == normalize_team_slug(&self.ctx.self_name))
        {
            let mut state = read_member_state(&self.ctx.manifest, me);
            state.updated_at = Utc::now().to_rfc3339();
            let _ = write_member_state(&self.ctx.manifest.team_dir, &state);
        }
        Ok(ToolResult::success(
            call_id,
            json!({
                "member": self.ctx.self_name,
                "count": msgs.len(),
                "cleared": clear,
                "messages": msgs,
            })
            .to_string(),
        ))
    }
}

/// `team_board` — read, append, or replace the shared `BOARD.md` task board.
pub struct TeamBoardTool {
    pub ctx: TeamToolContext,
}

#[async_trait]
impl Tool for TeamBoardTool {
    fn name(&self) -> &str {
        "team_board"
    }

    fn description(&self) -> &str {
        "Read or update the shared team task board (BOARD.md)."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["read", "write", "append"],
                    "description": "Operation to perform on BOARD.md.",
                    "default": "read"
                },
                "content": {
                    "type": "string",
                    "description": "Markdown content for write or append actions."
                }
            }
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let action = arguments
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("read");
        match action {
            "read" => {
                let board = read_board(&self.ctx.manifest.team_dir);
                Ok(ToolResult::success(call_id, board))
            }
            "write" | "append" => {
                let Some(content) = arguments.get("content").and_then(|v| v.as_str()) else {
                    return Ok(ToolResult::error(
                        call_id,
                        "missing required field: content",
                    ));
                };
                write_board(&self.ctx.manifest.team_dir, content, action == "append")?;
                Ok(ToolResult::success(
                    call_id,
                    json!({ "ok": true, "action": action }).to_string(),
                ))
            }
            other => Ok(ToolResult::error(
                call_id,
                format!("unknown team_board action '{other}' (expected read, write, or append)"),
            )),
        }
    }
}

/// `team_status` — inspect every teammate's role/job, status, unread count, and latest tool call.
pub struct TeamStatusTool {
    pub ctx: TeamToolContext,
}

#[async_trait]
impl Tool for TeamStatusTool {
    fn name(&self) -> &str {
        "team_status"
    }

    fn description(&self) -> &str {
        "List every teammate in this team with their role, job, status, model, unread messages, and latest tool call/result."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        _arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let states = read_all_member_states(&self.ctx.manifest);
        Ok(ToolResult::success(
            call_id,
            json!({
                "team": self.ctx.manifest.name,
                "team_dir": self.ctx.manifest.team_dir,
                "members": states,
            })
            .to_string(),
        ))
    }
}

/// `team_pause` — orchestrator-only tool to mark a member paused and notify them.
pub struct TeamPauseTool {
    pub ctx: TeamToolContext,
}

#[async_trait]
impl Tool for TeamPauseTool {
    fn name(&self) -> &str {
        "team_pause"
    }

    fn description(&self) -> &str {
        "Orchestrator-only: pause a teammate by name and record an optional reason."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "member": { "type": "string", "description": "Teammate name to pause." },
                "reason": { "type": "string", "description": "Optional reason for pausing." }
            },
            "required": ["member"]
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        if !self.ctx.is_orchestrator {
            return Ok(ToolResult::error(
                call_id,
                "only the team orchestrator may call team_pause",
            ));
        }
        let Some(target_name) = arguments.get("member").and_then(|v| v.as_str()) else {
            return Ok(ToolResult::error(call_id, "missing required field: member"));
        };
        let reason = arguments
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("paused by orchestrator");
        let slug = normalize_team_slug(target_name);
        let Some(member) = self
            .ctx
            .manifest
            .members
            .iter()
            .find(|m| normalize_team_slug(&m.name) == slug)
        else {
            return Ok(ToolResult::error(
                call_id,
                format!("unknown teammate '{target_name}'"),
            ));
        };
        if member.is_orchestrator {
            return Ok(ToolResult::error(
                call_id,
                "cannot pause the orchestrator itself",
            ));
        }
        let mut state = read_member_state(&self.ctx.manifest, member);
        state.status = "paused".to_string();
        state.updated_at = Utc::now().to_rfc3339();
        write_member_state(&self.ctx.manifest.team_dir, &state)?;
        let msg = send_team_message(
            &self.ctx.manifest,
            &self.ctx.self_name,
            &member.name,
            "control",
            &format!("PAUSED: {reason}"),
        )?;
        if let Some(wake) = &self.ctx.wake {
            wake(&self.ctx.manifest, &msg);
        }
        Ok(ToolResult::success(
            call_id,
            json!({ "ok": true, "member": member.name, "status": "paused" }).to_string(),
        ))
    }
}

/// `team_kill` — orchestrator-only tool to mark a member stopped/killed.
pub struct TeamKillTool {
    pub ctx: TeamToolContext,
}

#[async_trait]
impl Tool for TeamKillTool {
    fn name(&self) -> &str {
        "team_kill"
    }

    fn description(&self) -> &str {
        "Orchestrator-only: stop/terminate a teammate by name."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "member": { "type": "string", "description": "Teammate name to stop." },
                "reason": { "type": "string", "description": "Optional reason." }
            },
            "required": ["member"]
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        if !self.ctx.is_orchestrator {
            return Ok(ToolResult::error(
                call_id,
                "only the team orchestrator may call team_kill",
            ));
        }
        let Some(target_name) = arguments.get("member").and_then(|v| v.as_str()) else {
            return Ok(ToolResult::error(call_id, "missing required field: member"));
        };
        let reason = arguments
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("stopped by orchestrator");
        let slug = normalize_team_slug(target_name);
        let Some(member) = self
            .ctx
            .manifest
            .members
            .iter()
            .find(|m| normalize_team_slug(&m.name) == slug)
        else {
            return Ok(ToolResult::error(
                call_id,
                format!("unknown teammate '{target_name}'"),
            ));
        };
        if member.is_orchestrator {
            return Ok(ToolResult::error(
                call_id,
                "cannot kill the orchestrator itself",
            ));
        }
        let mut state = read_member_state(&self.ctx.manifest, member);
        state.status = "stopped".to_string();
        state.updated_at = Utc::now().to_rfc3339();
        write_member_state(&self.ctx.manifest.team_dir, &state)?;
        let msg = send_team_message(
            &self.ctx.manifest,
            &self.ctx.self_name,
            &member.name,
            "control",
            &format!("STOPPED: {reason}"),
        )?;
        if let Some(wake) = &self.ctx.wake {
            wake(&self.ctx.manifest, &msg);
        }
        Ok(ToolResult::success(
            call_id,
            json!({ "ok": true, "member": member.name, "status": "stopped" }).to_string(),
        ))
    }
}
