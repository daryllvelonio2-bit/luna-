//! Small pieces of the chat surface that the setup and REPL phases share.
//!
//! They live here rather than beside the REPL so `mod.rs` stays a thin facade and the
//! interactive loop keeps to its own concerns.

use std::path::PathBuf;
use std::sync::Arc;

use harness_core::{Config, DefaultToolRegistry, HarnessError, ToolRegistry};
use harness_mcp::{
    connect_mcp_server, McpGetPromptTool, McpListPromptsTool, McpListResourcesTool,
    McpReadResourceTool, McpToolAdapter,
};

use super::keys::AppKey;
use super::render::{render_transcript, TurnRecord};
use super::ui::{get_terminal_width, ChatUi};

/// The idle memory-pass timer.
///
/// The background saver counts completed turns, so a short session can end before the interval
/// ever fires. This notices a finished conversation that has gone quiet and asks for one pass.
/// It is a tiny state machine rather than three locals in the event loop so the reset rules —
/// a pass per transcript, no pass while busy, no pass before anything was said — are testable.
pub(crate) struct IdleMemoryPass {
    idle_since: std::time::Instant,
    last_pass_turns: usize,
    was_active: bool,
}

impl IdleMemoryPass {
    pub(super) fn new(turns: usize) -> Self {
        Self {
            idle_since: std::time::Instant::now(),
            last_pass_turns: turns,
            was_active: false,
        }
    }

    /// Record that an interval pass already covered `turns`, so the idle timer does not run a
    /// duplicate pass for the same transcript slice.
    pub(super) fn mark_passed(&mut self, turns: usize) {
        self.last_pass_turns = turns;
        self.idle_since = std::time::Instant::now();
    }

    /// Advance one tick. `busy` means a turn, a compaction, or a queued message is in progress.
    /// Returns `true` at most once per new transcript, after it has been quiet for `idle_secs`.
    pub(super) fn tick(
        &mut self,
        turns: usize,
        busy: bool,
        idle_secs: u64,
        now: std::time::Instant,
    ) -> bool {
        if busy {
            self.was_active = true;
            self.idle_since = now;
            return false;
        }
        if self.was_active {
            // The turn that was in flight has landed, so the quiet clock starts now rather than
            // at the last keystroke.
            self.was_active = false;
            self.idle_since = now;
            return false;
        }
        if turns < self.last_pass_turns {
            // A cleared or compacted transcript must not strand the timer: without this the
            // `>` test below could never be true again.
            self.last_pass_turns = turns;
            self.idle_since = now;
            return false;
        }
        if turns > self.last_pass_turns
            && idle_secs > 0
            && now.duration_since(self.idle_since) >= std::time::Duration::from_secs(idle_secs)
        {
            self.last_pass_turns = turns;
            self.idle_since = now;
            return true;
        }
        false
    }

    /// When the next idle pass could fire, or `None` when it can never fire for the
    /// current transcript (nothing new to pass over, or the pass is disabled).
    ///
    /// Lets event loops sleep straight until the deadline instead of waking on a
    /// fixed cadence: with nothing pending the loop can park indefinitely and
    /// still be woken instantly by real input.
    pub(super) fn next_deadline(&self, turns: usize, idle_secs: u64) -> Option<std::time::Instant> {
        if self.was_active || turns <= self.last_pass_turns || idle_secs == 0 {
            return None;
        }
        Some(self.idle_since + std::time::Duration::from_secs(idle_secs))
    }
}

/// Draw the transcript.
///
/// The todo panel is not drawn here: it is chrome, drawn above the composer by
/// [`super::ui::ChatUi`], so it stays put while the conversation scrolls under it.
pub(crate) fn redraw_transcript(turns: &[TurnRecord], expanded: bool) {
    render_transcript(turns, expanded, get_terminal_width());
}

/// Keep a slash command's output in the transcript, then show it the way Ctrl+O would.
///
/// `execute_slash_command` prints its answer above the composer, which is enough until the screen
/// is redrawn: those lines were never part of `turns`, so a Ctrl+O toggle or a later turn erased
/// them. The capture turns them into a normal exchange — the typed command on the user's side,
/// the printed text as Luna's reply — and an idle screen is redrawn immediately so the command
/// and its output sit together instead of arriving as loose scrollback.
///
/// A reply that is a single glyph-prefixed confirmation line (`✔ …`, `✓ …`, `• …`) is not a
/// turn: it is the popup shape this surface refuses. The command already took effect and its
/// result is visible in chrome (footer, status line, or the pickers the command opens), so the
/// captured line is dropped instead of becoming a permanent exchange. Multi-line reports and
/// listings keep their turn.
pub(crate) fn finish_slash_command(
    ui: &ChatUi,
    turns: &mut Vec<TurnRecord>,
    command: &str,
    process_expanded: bool,
    redraw: bool,
) {
    let Some(lines) = ui.end_command_capture() else {
        return;
    };
    let reply = lines.join("\n");
    if reply.trim().is_empty() {
        return;
    }
    if is_glyph_confirmation_turn(&reply) {
        return;
    }
    turns.push(TurnRecord {
        user_query: command.trim().to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: std::time::Duration::ZERO,
        reply,
        command_output: true,
        stats: None,
    });
    if redraw && ui.is_attended && !ui.is_tui_mode() {
        crate::commands::clear_screen();
        redraw_transcript(turns, process_expanded);
        ui.draw_initial_box();
    }
}

/// Whether a captured reply is the one-line glyph confirmation shape:
/// a single non-empty line whose first glyph (after ANSI stripping) is one of
/// the command-confirmation markers. Multi-line reports are never suppressed.
fn is_glyph_confirmation_turn(reply: &str) -> bool {
    let plain = dialoguer::console::strip_ansi_codes(reply);
    let mut lines = plain.lines().filter(|l| !l.trim().is_empty());
    let Some(first) = lines.next() else {
        return false;
    };
    if lines.next().is_some() {
        return false;
    }
    let trimmed = first.trim_start();
    trimmed.starts_with(['✔', '✓', '•', '✖'])
}

/// Register MCP servers from configuration and add their tools to the registry.
pub(crate) async fn register_mcp_servers(
    registry: &Arc<DefaultToolRegistry>,
    config: &Config,
) -> Result<(), HarnessError> {
    if !config.mcp.enabled || config.mcp.servers.is_empty() {
        return Ok(());
    }

    for server_config in &config.mcp.servers {
        if !server_config.enabled {
            continue;
        }
        if config.tools.network.denies_sockets()
            && matches!(
                server_config.transport,
                harness_core::config::McpTransportKind::StreamableHttp
                    | harness_core::config::McpTransportKind::Sse
            )
        {
            eprintln!(
                "warning: skipping remote MCP server '{}': tools.network is set to deny",
                server_config.name
            );
            continue;
        }

        let client = match connect_mcp_server(server_config, &config.mcp).await {
            Ok(c) => c,
            Err(e) => {
                eprintln!(
                    "warning: failed to start MCP server '{}': {}",
                    server_config.name, e
                );
                continue;
            }
        };

        // List tools from the server
        let tools = match client.list_tools().await {
            Ok(t) => t,
            Err(e) => {
                eprintln!(
                    "warning: failed to list tools from MCP server '{}': {}",
                    server_config.name, e
                );
                continue;
            }
        };

        // Filter tools if an allowlist is configured
        let allowed: std::collections::HashSet<_> = server_config.tools.iter().cloned().collect();
        let filtered_tools: Vec<_> = tools
            .into_iter()
            .filter(|t| allowed.is_empty() || allowed.contains(&t.name))
            .collect();

        // Register each tool under the namespace, dispatching to the server's own
        // name: the namespace is local to this process and means nothing to the
        // server, which would reject `mcp__<server>__<tool>` as an unknown tool.
        for tool_info in &filtered_tools {
            let namespaced_name = format!("mcp__{}__{}", server_config.name, tool_info.name);
            let adapter = McpToolAdapter::namespaced(
                namespaced_name.clone(),
                tool_info.clone(),
                client.clone(),
            );
            if let Err(e) = registry.register(Arc::new(adapter)).await {
                eprintln!(
                    "warning: failed to register MCP tool '{}': {}",
                    namespaced_name, e
                );
            }
        }

        let caps = client.capabilities().await;
        if server_config.resources && caps.supports_resources() {
            let _ = registry
                .register(Arc::new(McpListResourcesTool::new(
                    server_config.name.clone(),
                    client.clone(),
                )))
                .await;
            let _ = registry
                .register(Arc::new(McpReadResourceTool::new(
                    server_config.name.clone(),
                    client.clone(),
                )))
                .await;
        }
        if server_config.prompts && caps.supports_prompts() {
            let _ = registry
                .register(Arc::new(McpListPromptsTool::new(
                    server_config.name.clone(),
                    client.clone(),
                )))
                .await;
            let _ = registry
                .register(Arc::new(McpGetPromptTool::new(
                    server_config.name.clone(),
                    client.clone(),
                )))
                .await;
        }

        if !server_config.tools.is_empty() {
            eprintln!(
                "info: MCP server '{}' registered {} tool(s)",
                server_config.name,
                filtered_tools.len()
            );
        }
    }

    Ok(())
}

/// Spawn and register MCP servers on demand if none are currently registered yet.
pub(crate) async fn ensure_mcp_servers_registered(
    registry: &Arc<DefaultToolRegistry>,
    config: &Config,
) -> Result<(), HarnessError> {
    if config.mcp.servers.is_empty() {
        return Ok(());
    }
    let has_mcp_tools = registry
        .list_tools()
        .await?
        .iter()
        .any(|tool| tool.name.starts_with("mcp__"));
    if has_mcp_tools {
        return Ok(());
    }
    let mut forced = config.clone();
    forced.mcp.enabled = true;
    register_mcp_servers(registry, &forced).await
}

/// Whether a keypress can be handled without moving the mark.
///
/// Typing, deleting and moving the caret only rewrite the prompt row, which the landing repaint
/// already accounts for. Everything else can open a picker, clear the screen or start a turn, and
/// those move the rows the shower rewrites, so the mark settles before the key is handled.
pub(crate) fn key_keeps_landing(key: &AppKey, prompt_empty: bool) -> bool {
    match key {
        // `/` on an empty prompt opens the command menu, which owns the screen.
        AppKey::Char('/') => !prompt_empty,
        AppKey::Char(_)
        | AppKey::Paste(_)
        | AppKey::Backspace
        | AppKey::Delete
        | AppKey::Left
        | AppKey::Right
        | AppKey::Home
        | AppKey::End
        | AppKey::Up
        | AppKey::Down => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_glyph_confirmation_turn;

    #[test]
    fn single_glyph_confirmations_are_suppressed() {
        assert!(is_glyph_confirmation_turn(
            "✔ Theme set to: Dark mode (default) (saved to config)"
        ));
        assert!(is_glyph_confirmation_turn("✓ Auto-compact disabled"));
        assert!(is_glyph_confirmation_turn("• No active goal loop."));
        assert!(is_glyph_confirmation_turn("✖ Failed to rewind: nope"));
    }

    #[test]
    fn reports_and_plain_answers_keep_their_turn() {
        assert!(!is_glyph_confirmation_turn(
            " ✔ Session one\n ✔ Session two"
        ));
        assert!(!is_glyph_confirmation_turn("Current model: openai/gpt-4o"));
        assert!(!is_glyph_confirmation_turn(""));
    }
}
