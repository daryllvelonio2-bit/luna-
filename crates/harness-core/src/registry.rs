use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::approval::ToolPreview;
use crate::error::HarnessError;
use crate::traits::{Tool, ToolMiddleware, ToolProgress, ToolRegistry};
use crate::types::{ToolCall, ToolDefinition, ToolResult};

#[derive(Default)]
pub struct DefaultToolRegistry {
    tools: RwLock<HashMap<String, Arc<dyn Tool>>>,
    middlewares: RwLock<Vec<Arc<dyn ToolMiddleware>>>,
    /// Names left out of the advertised tool list. The tools stay registered and executable;
    /// hiding is only about what the model is offered.
    hidden: RwLock<HashSet<String>>,
    /// Names refused at dispatch. Unlike `hidden`, a banned tool does not run: the caller gets
    /// an error result, so a role that must never edit cannot do so by emitting the call anyway.
    banned: RwLock<HashSet<String>>,
    command_bans: Arc<crate::command_bans::CommandBans>,
}

impl DefaultToolRegistry {
    pub fn with_command_bans(command_bans: Arc<crate::command_bans::CommandBans>) -> Self {
        Self {
            command_bans,
            ..Self::new()
        }
    }

    pub fn new() -> Self {
        Self {
            tools: RwLock::new(HashMap::new()),
            middlewares: RwLock::new(Vec::new()),
            hidden: RwLock::new(HashSet::new()),
            banned: RwLock::new(HashSet::new()),
            command_bans: Arc::new(crate::command_bans::CommandBans::new()),
        }
    }

    /// Ban or unban names at dispatch. A banned tool stays registered but `execute` refuses it
    /// with an error result and the tool body never runs — the enforcement behind role toolsets
    /// (an orchestrator planner that must not edit even if it emits the call anyway).
    pub async fn set_tools_banned(&self, names: &[&str], banned: bool) {
        let mut set = self.banned.write().await;
        for name in names {
            if banned {
                set.insert((*name).to_string());
            } else {
                set.remove(*name);
            }
        }
    }

    /// Whether `name` is currently banned at dispatch.
    pub async fn is_tool_banned(&self, name: &str) -> bool {
        self.banned.read().await.contains(name)
    }

    /// The session-scoped shell command ban list shared with the terminal tool.
    pub fn command_bans(&self) -> Arc<crate::command_bans::CommandBans> {
        self.command_bans.clone()
    }

    /// Hide or reveal names in the list advertised to the model. Hidden tools are still
    /// registered, still executable and still subject to `is_mutating`; only `list_tools` changes.
    pub async fn set_tools_hidden(&self, names: &[&str], hidden: bool) {
        let mut set = self.hidden.write().await;
        for name in names {
            if hidden {
                set.insert((*name).to_string());
            } else {
                set.remove(*name);
            }
        }
    }

    /// Register a middleware hook into the tool execution loop
    pub async fn register_middleware(&self, middleware: Arc<dyn ToolMiddleware>) {
        let mut list = self.middlewares.write().await;
        list.push(middleware);
    }

    /// Retrieve a registered tool by name
    pub async fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let map = self.tools.read().await;
        map.get(name).cloned()
    }
}

#[async_trait]
impl ToolRegistry for DefaultToolRegistry {
    fn command_bans(&self) -> Arc<crate::command_bans::CommandBans> {
        self.command_bans.clone()
    }

    async fn register(&self, tool: Arc<dyn Tool>) -> Result<(), HarnessError> {
        let mut map = self.tools.write().await;
        map.insert(tool.name().to_string(), tool);
        Ok(())
    }

    async fn unregister(&self, name: &str) -> Result<bool, HarnessError> {
        let mut map = self.tools.write().await;
        Ok(map.remove(name).is_some())
    }

    async fn list_tools(&self) -> Result<Vec<ToolDefinition>, HarnessError> {
        let map = self.tools.read().await;
        let hidden = self.hidden.read().await;
        let mut definitions: Vec<ToolDefinition> = map
            .iter()
            .filter(|(name, _)| !hidden.contains(*name))
            .map(|(_, tool)| tool.definition())
            .collect();
        // Sorted by name, because a `HashMap` iterates in an arbitrary order and the tool list is
        // the head of every request. Two turns that differ only in this order are two different
        // prompts, and a prompt cache keys on the bytes: an unstable prefix is a cache miss that
        // costs the full input price on every turn of a session.
        definitions.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(definitions)
    }

    /// An unknown tool is an error rather than `false`: the gate fails closed on it, and
    /// `execute` will report `ToolNotFound` a moment later anyway.
    async fn is_mutating(&self, name: &str) -> Result<bool, HarnessError> {
        let map = self.tools.read().await;
        let resolved_name = match name {
            "bash" if !map.contains_key("bash") => "terminal",
            "read" if !map.contains_key("read") => "read_file",
            other => other,
        };
        match map.get(resolved_name) {
            Some(tool) => Ok(tool.is_mutating()),
            None => Err(HarnessError::ToolNotFound(name.to_string())),
        }
    }

    async fn is_mutating_call(&self, call: &ToolCall) -> Result<bool, HarnessError> {
        let map = self.tools.read().await;
        let resolved_name = match call.name.as_str() {
            "bash" if !map.contains_key("bash") => "terminal",
            "read" if !map.contains_key("read") => "read_file",
            other => other,
        };
        match map.get(resolved_name) {
            Some(tool) => Ok(tool.is_mutating_call(&call.arguments)),
            None => Err(HarnessError::ToolNotFound(call.name.clone())),
        }
    }

    async fn preview(&self, call: &ToolCall) -> Option<ToolPreview> {
        let tool = {
            let map = self.tools.read().await;
            map.get(&call.name).cloned().or_else(|| {
                if call.name == "bash" {
                    map.get("terminal").cloned()
                } else if call.name == "read" {
                    map.get("read_file").cloned()
                } else {
                    None
                }
            })
        };
        match tool {
            Some(tool) => tool.preview(&call.arguments).await,
            None => None,
        }
    }

    async fn execute(
        &self,
        call: &ToolCall,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        self.execute_with_progress(call, cancel_token, None).await
    }

    async fn execute_with_progress(
        &self,
        call: &ToolCall,
        cancel_token: &CancellationToken,
        progress: Option<&ToolProgress>,
    ) -> Result<ToolResult, HarnessError> {
        // A banned tool never reaches its body or the middlewares: dispatch says no, in-band,
        // so the model reads the refusal and continues with the tools its role was offered.
        // Aliases resolve the way the lookup below resolves them, or `bash` would slip past a
        // ban on `terminal`.
        let resolved_name = match call.name.as_str() {
            "bash" => "terminal",
            "read" => "read_file",
            other => other,
        };
        // Shell command bans are enforced before the tool body: a banned command never spawns,
        // and the model gets the refusal text in-band so it can choose another approach.
        if matches!(resolved_name, "terminal") {
            if let Some(command) = call.arguments.get("command").and_then(|v| v.as_str()) {
                if let Some(pattern) = self.command_bans.matching(command) {
                    return Ok(crate::command_bans::banned_result(
                        &call.id,
                        command,
                        &pattern,
                    ));
                }
            }
        }
        if self.is_tool_banned(resolved_name).await || self.is_tool_banned(&call.name).await {
            return Ok(ToolResult::error(
                &call.id,
                format!(
                    "tool '{}' is not available in the current role and was not run. \
                     Use only the tools offered for this role.",
                    call.name
                ),
            ));
        }
        let (tool, mws) = {
            let map = self.tools.read().await;
            let mws = self.middlewares.read().await.clone();
            let t = map.get(&call.name).cloned().or_else(|| {
                if call.name == "bash" {
                    map.get("terminal").cloned()
                } else if call.name == "read" {
                    map.get("read_file").cloned()
                } else {
                    None
                }
            });
            (t, mws)
        };

        let mut active_call = call.clone();
        if active_call.name == "read" {
            if let Some(fp) = active_call.arguments.get("filePath").cloned() {
                active_call.arguments["path"] = fp;
            }
        }
        for mw in &mws {
            mw.on_pre_execute(&mut active_call).await?;
        }

        let mut result = match tool {
            Some(t) => {
                t.execute_with_progress(
                    &active_call.id,
                    &active_call.arguments,
                    cancel_token,
                    progress,
                )
                .await?
            }
            None => return Err(HarnessError::ToolNotFound(call.name.clone())),
        };

        for mw in &mws {
            mw.on_post_execute(&active_call, &mut result).await?;
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NamedTool(&'static str, bool);

    #[async_trait]
    impl Tool for NamedTool {
        fn name(&self) -> &str {
            self.0
        }

        fn is_mutating(&self) -> bool {
            self.1
        }
        fn description(&self) -> &str {
            "a tool with a name"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(
            &self,
            call_id: &str,
            _arguments: &serde_json::Value,
            _cancel_token: &CancellationToken,
        ) -> Result<ToolResult, HarnessError> {
            Ok(ToolResult::success(call_id, "ok"))
        }
    }

    /// Registration order is not request order: the tool list must come out the same way every
    /// turn, whatever order the tools were registered in, or no prompt cache can ever hit it.
    #[tokio::test]
    async fn tool_definitions_are_listed_in_a_stable_order() {
        let registry = DefaultToolRegistry::new();
        for name in ["write_file", "read_file", "search_files"] {
            registry
                .register(Arc::new(NamedTool(name, false)))
                .await
                .expect("register");
        }

        let names = |definitions: Vec<crate::types::ToolDefinition>| -> Vec<String> {
            definitions
                .into_iter()
                .map(|definition| definition.name)
                .collect()
        };

        let listed = names(registry.list_tools().await.expect("list"));
        assert_eq!(listed, vec!["read_file", "search_files", "write_file"]);

        // Listed the same way twice: nothing about the iteration order leaks into the request.
        assert_eq!(listed, names(registry.list_tools().await.expect("list")));
    }

    /// Hiding is an offer to the model, not a removal: a hidden tool stays callable and its
    /// mutation gate stays intact, while unhiding restores it to the advertised list.
    #[tokio::test]
    async fn a_hidden_tool_is_not_advertised_but_still_executes() {
        let registry = DefaultToolRegistry::new();
        registry
            .register(Arc::new(NamedTool("write_file", true)))
            .await
            .expect("register");
        registry
            .register(Arc::new(NamedTool("read_file", false)))
            .await
            .expect("register");

        let names = || async {
            registry
                .list_tools()
                .await
                .expect("list")
                .into_iter()
                .map(|definition| definition.name)
                .collect::<Vec<_>>()
        };

        registry.set_tools_hidden(&["write_file"], true).await;
        assert_eq!(names().await, vec!["read_file"]);

        // Still in the registry: execution and the mutation answer ignore the hidden set.
        let call = crate::types::ToolCall {
            id: "call_hidden".to_string(),
            name: "write_file".to_string(),
            arguments: serde_json::json!({}),
            signature: None,
        };
        let result = registry
            .execute(&call, &CancellationToken::new())
            .await
            .expect("a hidden tool still executes");
        assert_eq!(result.content, "ok");
        assert!(registry.is_mutating("write_file").await.expect("gate"));

        registry.set_tools_hidden(&["write_file"], false).await;
        assert_eq!(names().await, vec!["read_file", "write_file"]);
    }

    /// A banned tool is refused at dispatch: an error result, the body never runs, and unbanning
    /// restores execution. This is the enforcement hiding alone never provided.
    #[tokio::test]
    async fn a_banned_tool_is_refused_at_dispatch_until_unbanned() {
        let registry = DefaultToolRegistry::new();
        registry
            .register(Arc::new(NamedTool("write_file", true)))
            .await
            .expect("register");
        let call = crate::types::ToolCall {
            id: "call_banned".to_string(),
            name: "write_file".to_string(),
            arguments: serde_json::json!({}),
            signature: None,
        };

        registry.set_tools_banned(&["write_file"], true).await;
        assert!(registry.is_tool_banned("write_file").await);
        let refused = registry
            .execute(&call, &CancellationToken::new())
            .await
            .expect("a ban is an in-band refusal, not an error");
        assert!(refused.is_error, "banned tool must not report success");
        assert!(
            refused.content.contains("write_file"),
            "refusal names the tool: {}",
            refused.content
        );

        registry.set_tools_banned(&["write_file"], false).await;
        assert!(!registry.is_tool_banned("write_file").await);
        let allowed = registry
            .execute(&call, &CancellationToken::new())
            .await
            .expect("unbanned tool executes");
        assert_eq!(allowed.content, "ok");
    }
}
