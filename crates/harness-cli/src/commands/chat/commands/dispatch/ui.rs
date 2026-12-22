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
        // arming must happen *there* — this process's flag is invisible to it. When
        // already armed, the command disarms directly in the daemon. When arming, run
        // the guided setup: mobile-data question → ADB connect popup → verified result.
        if let Some(bridge) = self.web_bridge {
            // Already armed in the daemon? Then this invocation disarms.
            if let Ok(state) = bridge.toggle_opencode_free_bypass().await {
                let armed = state
                    .get("armed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !armed {
                    self.ui.emit_above(&format!(
                        "{} {} disarmed in luna web daemon — free-limit hits fail the turn as before.",
                        "•".cyan(),
                        "/opencode-free-bypass".bold(),
                    ));
                    return Ok(SlashOutcome::Continue);
                }
                // It just armed via the toggle probe above — but arming lightly
                // verified nothing; fall through to the guided verification below
                // WITHOUT toggling a second time. (The probe toggle armed it; the
                // setup flow verifies the device and leaves it armed on success.)
                self.ui.emit_above(&format!(
                    "{} {} — verifying bypass setup in the luna web daemon…",
                    "•".cyan(),
                    "/opencode-free-bypass".bold(),
                ));
                // Mobile-data gate, verified against the device when readable: a
                // definite "off" stops with the data-required popup; unreadable falls
                // back to asking the user.
                match bridge.bypass_mobile_data().await {
                    Ok(state)
                        if state.get("mobile_data_on").and_then(|v| v.as_bool()) == Some(false) =>
                    {
                        return Ok(SlashOutcome::BypassNeedsData);
                    }
                    _ => {}
                }
                return Ok(SlashOutcome::OpenBypassSetup);
            }
            self.ui.emit_above(&format!(
                "{} Could not reach the luna web daemon; falling back to local setup.",
                "!".yellow().bold()
            ));
        }

        // No bridge (direct/CLI mode): local flag + the same guided questions, verified
        // via the local adb path when a serial is configured.
        let bypass = harness_core::quota_recovery::global_bypass();
        if bypass.is_armed() {
            bypass.toggle();
            self.ui.emit_above(&format!(
                "{} {} disarmed in this process — free-limit hits fail the turn as before.",
                "•".cyan(),
                "/opencode-free-bypass".bold(),
            ));
            return Ok(SlashOutcome::Continue);
        }
        bypass.toggle();
        if self.config.usage.ip_reset.device_serial.trim().is_empty() {
            self.ui.emit_above(&format!(
                "{} {} armed in this process, but no device is configured — set {} in config.yaml (e.g. {}).",
                "•".cyan(),
                "/opencode-free-bypass".bold(),
                "usage.ip_reset.device_serial".bold(),
                "192.168.43.1:5555".bold(),
            ));
            return Ok(SlashOutcome::Continue);
        }
        // Local (non-bridge) arming continues into the same guided popups; the TUI
        // loop opens them from the outcome. The connect step then verifies+arms via
        // the daemon when a bridge exists, or reports locally otherwise.
        let serial = self.config.usage.ip_reset.device_serial.clone();
        self.ui.emit_above(&format!(
            "{} Bypass (local process): on limit hit, toggle mobile data for {}s on {} to mint a fresh IP, then continue automatically.",
            "•".cyan(),
            harness_core::quota_recovery::DATA_OFF_MS as f64 / 1000.0,
            serial.bold(),
        ));
        Ok(SlashOutcome::OpenBypassSetup)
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
