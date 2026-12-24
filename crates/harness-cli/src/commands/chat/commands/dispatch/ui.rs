//! The view arms of the dispatcher: expand, collapse, todo, clear, plan, heartbeat, usage, help.

use super::*;

impl<'a> SlashContext<'a> {
    pub(super) async fn cmd_expand(&mut self) -> Result<SlashOutcome, HarnessError> {
        *self.process_expanded = true;
        if self.ui.is_attended && !self.ui.is_tui_mode() {
            crate::commands::clear_screen();
            draw_transcript(self.turns, *self.process_expanded);
            self.ui.draw_initial_box();
        }
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_collapse(&mut self) -> Result<SlashOutcome, HarnessError> {
        *self.process_expanded = false;
        if self.ui.is_attended && !self.ui.is_tui_mode() {
            crate::commands::clear_screen();
            draw_transcript(self.turns, *self.process_expanded);
            self.ui.draw_initial_box();
        }
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_todo(&mut self) -> Result<SlashOutcome, HarnessError> {
        // Todos live in the conversation as tool cards now; there is no panel
        // to fold. Say so instead of silently flipping a dead flag.
        todo::refresh_panel(self.ui, self.todo_scope);
        self.ui
            .emit_above("Todos appear as cards in the conversation when the agent updates them.");
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_clear(&mut self) -> Result<SlashOutcome, HarnessError> {
        self.turns.clear();
        // A missing file is the normal first-run case; anything else is worth a line in the log.
        if let Err(error) = std::fs::remove_file(self.todo_scope.path()) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("could not remove the todo list file: {error}");
            }
        }
        self.ui.set_todo_panel(None);
        if !self.ui.is_tui_mode() {
            crate::commands::clear_screen();
            self.ui.draw_initial_box();
        }
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_heartbeat(
        &mut self,
        arg: Option<&str>,
    ) -> Result<SlashOutcome, HarnessError> {
        crate::commands::heartbeat::handle_chat_heartbeat(
            arg,
            self.ui,
            self.config,
            self.agent,
            self.session_id,
            self.current_provider,
            self.current_model,
            self.turns,
        )
        .await;
        if self.ui.is_attended && !self.ui.is_tui_mode() {
            self.ui.draw_initial_box();
        }
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_opencode_free(
        &mut self,
        arg: Option<&str>,
    ) -> Result<SlashOutcome, HarnessError> {
        if crate::commands::chat::commands::handle_opencode_free_usage_command(
            self.ui,
            self.config,
            arg,
        )
        .await
        .is_err()
        {
            self.ui
                .emit_above(&format!("{} Failed to read IP usage.", "✖".red().bold()));
        }
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_opencode_free_bypass(&mut self) -> Result<SlashOutcome, HarnessError> {
        // Web-only mode: turns (and recovery) run in the `luna web` daemon process, so
        // read the live daemon state first and open the quick menu (toggle ON/OFF,
        // post-reset wait timeout picker, or re-run device setup) without forcing the
        // user through the full setup flow every time.
        if let Some(bridge) = self.web_bridge {
            if let Ok(state) = bridge.get_opencode_free_bypass().await {
                let armed = state
                    .get("armed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let timeout_secs = state
                    .get("post_reset_timeout_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(self.config.usage.ip_reset.post_reset_timeout_secs)
                    .max(1);
                return Ok(SlashOutcome::OpenBypassMenu {
                    armed,
                    timeout_secs,
                });
            }
            self.ui.emit_above(&format!(
                "{} Could not reach the luna web daemon; falling back to local menu.",
                "!".yellow().bold()
            ));
        }

        // No bridge (direct/CLI mode): same quick menu locally.
        let armed = harness_core::quota_recovery::global_bypass().is_armed();
        let timeout_secs = harness_core::quota_recovery::post_reset_timeout_secs();
        Ok(SlashOutcome::OpenBypassMenu {
            armed,
            timeout_secs,
        })
    }

    pub(super) async fn cmd_usage(&mut self) -> Result<SlashOutcome, HarnessError> {
        if let Err(e) = handle_usage_command(
            self.ui,
            self.config,
            self.agent,
            self.session_id.as_str(),
            self.current_provider.as_str(),
            self.current_model.as_str(),
        )
        .await
        {
            self.ui
                .emit_above(&format!("{} Failed to read usage: {}", "✖".red().bold(), e));
        }
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_plan(&mut self) -> Result<SlashOutcome, HarnessError> {
        let current = self.plan_mode.load(std::sync::atomic::Ordering::SeqCst);
        let next = !current;
        self.plan_mode
            .store(next, std::sync::atomic::Ordering::SeqCst);
        self.ui.set_plan_mode(next);
        self.ui.emit_above(&format!(
            "{} Plan mode {}",
            "•".cyan(),
            if next {
                "ON (read-only planning, mutating tools gated)"
                    .cyan()
                    .bold()
            } else {
                "OFF".dimmed()
            }
        ));
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_help(&mut self) -> Result<SlashOutcome, HarnessError> {
        let mut help_text = String::from("\nAvailable commands:\n");
        for cmd in command_entries(
            self.config,
            self.skills,
            self.toggles.enabled(Feature::Skills),
        ) {
            help_text.push_str(&format!(
                "  {:<16} {}\n",
                cmd.name.cyan(),
                cmd.details.dimmed()
            ));
        }
        self.ui.emit_above(&help_text);
        Ok(SlashOutcome::Continue)
    }

    pub(super) async fn cmd_settings(
        &mut self,
        arg: Option<&str>,
    ) -> Result<SlashOutcome, HarnessError> {
        handle_settings_command(
            self.key_rx.as_deref_mut(),
            self.ui,
            self.config,
            self.display_settings,
            self.process_expanded,
            arg,
        )
        .await?;
        Ok(SlashOutcome::Continue)
    }
}
