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
        // The same fold Ctrl+Shift+O does, for the terminals that cannot tell the
        // two apart. The panel is chrome, so it is redrawn in place.
        self.ui.toggle_todo_collapsed();
        todo::refresh_panel(self.ui, self.todo_scope);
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
        // the arm flag must flip *there* — this process's flag is invisible to it.
        // Forward to the daemon when a bridge is connected; fall back to the local
        // flag for direct/CLI modes.
        let (armed, device_serial, source) = match self.web_bridge {
            Some(bridge) => match bridge.toggle_opencode_free_bypass().await {
                Ok(state) => (
                    state
                        .get("armed")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    state
                        .get("device_serial")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    "luna web daemon",
                ),
                Err(error) => {
                    self.ui.emit_above(&format!(
                        "{} Could not reach the luna web daemon ({error}); toggling locally instead.",
                        "✖".red().bold()
                    ));
                    (
                        harness_core::quota_recovery::global_bypass().toggle(),
                        Some(self.config.usage.ip_reset.device_serial.clone()),
                        "this process",
                    )
                }
            },
            None => (
                harness_core::quota_recovery::global_bypass().toggle(),
                Some(self.config.usage.ip_reset.device_serial.clone()),
                "this process",
            ),
        };
        let device_serial = device_serial.unwrap_or_default();
        if armed {
            if device_serial.trim().is_empty() {
                let msg = format!(
                    "{} {} armed in {}, but no device is configured — set {} in config.yaml (e.g. {}) and it will toggle data on the next limit hit. Until then the cycle cannot run.",
                    "•".cyan(),
                    "/opencode-free-bypass".bold(),
                    source,
                    "usage.ip_reset.device_serial".bold(),
                    "192.168.43.1:5555".bold(),
                );
                self.ui.emit_above(&msg);
            } else {
                let msg = format!(
                    "{} {} armed in {} — on the next Zen free-limit hit Luna will toggle mobile data for {}s on {} to mint a fresh IP, then continue automatically.",
                    "•".cyan(),
                    "/opencode-free-bypass".bold(),
                    source,
                    harness_core::quota_recovery::DATA_OFF_MS as f64 / 1000.0,
                    device_serial.bold(),
                );
                self.ui.emit_above(&msg);
            }
        } else {
            self.ui.emit_above(&format!(
                "{} {} disarmed in {} — free-limit hits fail the turn as before.",
                "•".cyan(),
                "/opencode-free-bypass".bold(),
                source,
            ));
        }
        Ok(SlashOutcome::Continue)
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
