//! composer

use colored::Colorize;

use super::*;

/// Whether the agent is free right now.
///
/// A running turn holds this mutex until it finishes, so `lock().await` on the UI thread freezes
/// the whole screen — no redraw, no keys, no approval prompt. `try_lock` is the only way to ask
/// without blocking; the command waits in `deferred_commands` instead.
pub fn agent_is_free<T>(agent: &Arc<tokio::sync::Mutex<T>>) -> bool {
    match agent.try_lock() {
        Ok(guard) => {
            drop(guard);
            true
        }
        Err(_) => false,
    }
}

/// Stamp the delivery status onto the mid-turn user card just pushed for `text`.
///
/// The card goes in before [`harness_core::InterruptHandle::interrupt`] runs so the
/// observer's delivered-message dedupe finds it; the outcome is only known afterwards,
/// so the status lands on `result_formatted` (rendered as the card's tag) rather than
/// in the message text itself, which the dedupe matches on.
fn stamp_mid_turn_user_status(env: &Env<'_>, text: &str, status: &str) {
    let mut tools = env
        .in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(item) = tools
        .iter_mut()
        .rev()
        .find(|it| it.is_user_message() && it.output == text)
    {
        item.result_formatted = status.to_string();
    }
}

/// Drop the mid-turn user card pushed for `text`: the turn it belonged to has ended,
/// so the message rides the follow-up queue instead (announced by the queued chrome
/// line), and a delivered-looking card in the finishing turn would lie about it.
fn drop_mid_turn_user_card(env: &Env<'_>, text: &str) {
    let mut tools = env
        .in_flight_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = tools
        .iter()
        .rposition(|it| it.is_user_message() && it.output == text)
    {
        tools.remove(pos);
    }
}

pub async fn submit_composer(
    env: &mut Env<'_>,
    st: &mut TuiState,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
) -> Result<Flow, HarnessError> {
    st.composer_selection = None;
    let submitted = st.composer.take_for_submit();
    sync_slash_popup(env, st);

    if submitted.display_text.is_empty() {
        return Ok(Flow::Continue);
    }

    if !submitted.image_data_urls.is_empty() {
        st.pending_images
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(submitted.image_data_urls);
    }

    let history_entry =
        crate::commands::prompt_images::remove_image_markers(&submitted.expanded_text);
    let history_trimmed = history_entry.trim();
    if !history_trimmed.is_empty()
        && st.composer.prompt_history.last().map(String::as_str) != Some(history_trimmed)
    {
        st.composer.prompt_history.push(history_trimmed.to_string());
        if let Some(ref path) = st.history_path {
            append_prompt_history(Some(path), history_trimmed);
        }
    }

    let command_text =
        crate::commands::prompt_images::strip_leading_image_markers(&submitted.expanded_text);

    if command_text.eq_ignore_ascii_case("exit") || command_text.eq_ignore_ascii_case("quit") {
        return Ok(Flow::Break);
    }

    if command_text.starts_with('/') && !looks_like_path(command_text) {
        return run_slash_command(env, st, terminal, command_text, &submitted.display_text).await;
    }

    // Chatting while voice TTS is actively speaking immediately stops playback (barge-in).
    if st.voice_active {
        if let Some(c) = st.voice_reply_cancel.take() {
            c.cancel();
        }
        st.voice_reply_cancel = Some(CancellationToken::new());
        st.voice_speech_queue.interrupt();
        st.voice_speech_queue.set_turn_muted(false);
        st.voice_stream_offset = 0;
        st.voice_stream_in_code = false;
        st.voice_spoken_any = false;
        st.voice_ack_sent = false;
    }

    // `auto` setup gate: in auto the decision model judges every mutating call against the
    // active priority instructions. With either half missing there is nothing to enforce, so the
    // message is held and the popup offers /connect or the approval-model picker. It sends the
    // moment both exist (`drain_active_queue` also refuses to leak it early).
    if super::needs_decision_gate(env) {
        let text = submitted.expanded_text;
        let images =
            std::mem::take(&mut *st.pending_images.lock().unwrap_or_else(|e| e.into_inner()));
        st.decision_gate = Some(crate::commands::chat::tui::state::DecisionGate {
            query: text,
            images,
            needs_model: env.config.tools.explicit_approval_model().is_none(),
            needs_instructions: harness_core::active_bodies(&harness_core::load_instructions(
                env.config,
            ))
            .is_empty(),
        });
        super::open_decision_gate_popup(env, st);
        return Ok(Flow::Continue);
    }

    // Normal user prompt: queue/steer if a turn is active, else launch turn immediately.
    if env.compacting.load(Ordering::SeqCst) {
        st.queue.push_back(submitted.expanded_text);
        env.ui.set_queue_depth(st.queue.len());
        return Ok(Flow::Continue);
    }

    if st.remote_turn_active && env.web_bridge.is_some() {
        let text = submitted.expanded_text;
        let images =
            std::mem::take(&mut *st.pending_images.lock().unwrap_or_else(|e| e.into_inner()));
        let label = text.clone();
        super::send_remote_mid_turn_message(
            text,
            images,
            "redirect",
            "↳ Redirecting — sending message to active turn".to_string(),
            &label,
            env,
            st,
        );
        stamp_mid_turn_user_status(env, &label, "↳ redirecting now");
        return Ok(Flow::Continue);
    }

    if st.active_turn.is_some() {
        let text = submitted.expanded_text;
        env.in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(TurnProcessItem::user_message(&text));
        st.jump_to_latest();
        match env.interrupt_handle.interrupt(&text) {
            harness_core::InterruptOutcome::Streaming => {
                stamp_mid_turn_user_status(env, &text, "↳ redirecting now");
            }
            harness_core::InterruptOutcome::Queued => {
                stamp_mid_turn_user_status(env, &text, "⏸ held until the running tool finishes");
            }
            harness_core::InterruptOutcome::Idle => {
                drop_mid_turn_user_card(env, &text);
                st.queue.push_back(text);
                env.ui.set_queue_depth(st.queue.len());
            }
        }
        return Ok(Flow::Continue);
    }

    let display_opt = (submitted.display_text != submitted.expanded_text)
        .then_some(submitted.display_text.as_str());
    env.ui.clear_transient_error();
    st.jump_to_latest();
    // A fresh user message starts a fresh hand-off chain.
    st.handoff_streak = 0;
    if let Some(ref orch_name) = st.active_orchestrator.clone() {
        if !env.config.orchestrators.contains_key(orch_name.as_str()) {
            // The preset vanished from the config: deactivate loudly instead of launching the
            // turn on a stale phase's prompt and tool bans.
            st.active_orchestrator = None;
            if let Ok(mut ag) = env.agent.try_lock() {
                ag.set_orchestrator_prompt(None);
                super::orchestrator::apply_orchestrator_tools(&ag.registry().clone(), false).await;
            }
        } else if let Some(orch) = env.config.orchestrators.get(orch_name.as_str()) {
            // Keep the block and the tools on the phase the session is actually in: an executor
            // stint that has not handed back yet must not be re-labelled as the planner.
            let phase = st.phase;
            let prompt_block = super::orchestrator::build_phase_block(orch_name, orch, phase);
            match env.agent.try_lock() {
                Ok(mut ag) => {
                    // Executor phase: plain prompt + block, never the orchestrator template.
                    match phase {
                        super::orchestrator::Phase::Planner => {
                            ag.set_orchestrator_prompt(Some(prompt_block))
                        }
                        super::orchestrator::Phase::Executor => {
                            ag.set_orchestrator_plain_prompt(Some(prompt_block))
                        }
                    }
                    // Keep the advertised/banned toolset in sync with the phase's prompt.
                    let registry = ag.registry().clone();
                    super::orchestrator::apply_phase_tools(&registry, phase).await;
                }
                Err(_) => {
                    // Never launch on a stale phase sync: hold the line in the queue and say so.
                    env.ui.set_transient_error(Some(
                        "Session agent is busy; your message is queued and will send next.".into(),
                    ));
                    st.queue.push_back(submitted.expanded_text);
                    env.ui.set_queue_depth(st.queue.len());
                    return Ok(Flow::Continue);
                }
            }
        }
    } else {
        match env.agent.try_lock() {
            Ok(mut ag) => {
                ag.set_orchestrator_prompt(None);
                // Clear orchestrator toolset: restore default tools.
                super::orchestrator::apply_orchestrator_tools(&ag.registry().clone(), false).await;
            }
            Err(_) => {
                env.ui.set_transient_error(Some(
                    "Session agent is busy; your message is queued and will send next.".into(),
                ));
                st.queue.push_back(submitted.expanded_text);
                env.ui.set_queue_depth(st.queue.len());
                return Ok(Flow::Continue);
            }
        }
    }
    super::launch_remote_or_local_turn(&submitted.expanded_text, display_opt, env, st);
    if st.voice_active && !st.voice_speech_queue.is_turn_muted() {
        let ack = crate::commands::voice::generate_instant_voice_ack(&submitted.expanded_text);
        env.in_flight_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(crate::commands::chat::render::TurnProcessItem::assistant_text(&ack));
        st.voice_speech_queue.enqueue(
            &ack,
            env.config,
            &env.cred_manager,
            Some(st.voice_tx.clone()),
        );
        st.voice_spoken_any = true;
        st.voice_ack_sent = true;
    }
    Ok(Flow::Continue)
}

/// Map a `/default_model` or `/compact-model` argument to the scope it asks for.
pub(crate) fn model_scope_arg(arg: Option<&str>) -> Option<bool> {
    match arg
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("global" | "--global" | "g") => Some(true),
        Some("session" | "--session" | "this" | "local" | "s") => Some(false),
        _ => None,
    }
}

/// `/compact-model` treats every non-reset argument as an explicit scope, where only
/// `global`/`--global` means global.
pub(crate) fn compact_scope_arg(arg: Option<&str>) -> Option<bool> {
    arg.map(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "global" | "--global"
        )
    })
}

pub(crate) fn show_profile_usage(st: &mut TuiState) {
    show_text_modal(
        st,
        "Profiles",
        "Usage: /profile list | show [name] [--full] | path [name] | create [name] | delete <name>",
    );
}

/// `/profile` in the TUI: plain reports open a text modal, while create and delete run the same
/// filesystem helpers as the CLI wizard without any of its terminal drawing.
pub(crate) fn route_profile_command(env: &mut Env<'_>, st: &mut TuiState, arg: Option<&str>) {
    let Some(arg) = arg else {
        show_profile_usage(st);
        return;
    };
    let mut parts = arg.split_whitespace();
    let Some(subcommand) = parts.next() else {
        show_profile_usage(st);
        return;
    };

    match subcommand.to_ascii_lowercase().as_str() {
        "list" | "ls" => {
            let text = crate::commands::profile::list_text(&env.config.paths.profiles_dir);
            show_text_modal(st, "Profiles", &text);
        }
        "show" => {
            let name = parts.next().map(str::to_string);
            let full = parts.any(|part| part == "--full");
            match crate::commands::profile::show_text(
                name.as_deref()
                    .unwrap_or(harness_core::profiles::DEFAULT_PROFILE),
                &env.config.paths.profiles_dir,
                full,
            ) {
                Ok(text) => show_text_modal(st, "Profile", &text),
                Err(error) => env
                    .ui
                    .set_transient_error(Some(format!("Profile failed: {error}"))),
            }
        }
        "path" => {
            let name = parts.next().map(str::to_string);
            match crate::commands::profile::path_text(
                name.as_deref()
                    .unwrap_or(harness_core::profiles::DEFAULT_PROFILE),
                env.config,
            ) {
                Ok(text) => show_text_modal(st, "Profile Path", &text),
                Err(error) => env
                    .ui
                    .set_transient_error(Some(format!("Profile failed: {error}"))),
            }
        }
        "create" | "new" => match parts.next().map(str::to_string) {
            Some(name) => match harness_core::profiles::validate_name(&name) {
                Ok(()) => open_profile_create_summary(st, name),
                Err(error) => env
                    .ui
                    .set_transient_error(Some(format!("Invalid name: {error}"))),
            },
            None => open_profile_create_name(st),
        },
        "delete" | "rm" => match parts.next().map(str::to_string) {
            Some(name) => {
                st.modal = ActiveModal::SelectModal {
                    title: "Delete Profile".to_string(),
                    items: vec![
                        format!("Yes, delete '{name}' and all of its data"),
                        "No, keep it".to_string(),
                    ],
                    selected: 1,
                    action: SelectAction::ProfileDeleteConfirm { name },
                };
            }
            None => show_profile_usage(st),
        },
        _ => show_profile_usage(st),
    }
}

/// Whether a slash command may run while a turn is active instead of waiting in
/// `deferred_commands` until the turn finishes.
///
/// The deferral in [`run_slash_command`] exists because a running local turn holds the
/// agent lock for its whole run (awaiting it would freeze the UI) and because mutating
/// session state under a remote `luna web` turn would race its history. Two classes of
/// command need neither:
///
/// - **Always safe**: the dispatcher arm never awaits the agent lock and never mutates
///   turn/session state — daemon-state queries/toggles over the bridge
///   (`/opencode-free-bypass`), ledger reads (`/usage` takes `try_lock` by design,
///   `/opencode-free`), a `try_lock` status read (`/heartbeat`), pure UI/config writes
///   (`/todo`, `/expand`, `/collapse`, `/help`, `/settings`, `/team` list/show/delete), or a
///   session-name column write (`/name`, `/pair` only talks to the mobile connector).
/// - **Safe only while the turn runs remotely** (`remote_turn_with_bridge`): the arm does
///   take the agent lock, but in web-only mode a remote turn runs in the daemon, so the
///   local agent lock is the stub's and is never held for the turn's duration — awaiting
///   it cannot freeze the UI, and the effect is the same one idle execution would have.
///   Under a *local* turn the same await would block until the turn ends, so these stay
///   deferred then. `/memory`/`/notes` additionally go through the bridge's remote
///   handlers in web mode and never touch the local agent at all.
///
/// Everything else stays deferred: session switches/deletes/forks/summaries, `/compact`
/// (its native route already refuses mid-turn), `/remember`, turn launchers
/// (`/continue`, `/goal <objective>`, `/automation <req>`, `/plugin <req>`, skill and
/// worker invocations via the fallback), and `/rewind <n>` restores, which rewrite
/// workspace files a running turn may be writing. `/steer`, `/queue` and `/interrupt`
/// never reach this check — `handle_composer_command` answers them earlier.
fn slash_command_safe_mid_turn(
    name: &str,
    arg: Option<&str>,
    remote_turn_with_bridge: bool,
) -> bool {
    // No agent lock, no turn/session mutation: safe whether the turn is local or remote.
    if matches!(
        name,
        "/opencode-free-bypass"
            | "/opencode-free"
            | "/usage"
            | "/todo"
            | "/expand"
            | "/collapse"
            | "/help"
            | "/commands"
            | "/?"
            | "/name"
            | "/pair"
            | "/heartbeat"
            | "/hb"
            | "/settings"
            | "/ban"
            | "/unban"
    ) {
        return true;
    }
    if name == "/team" || name == "/teams" {
        return arg.is_some_and(|raw| {
            let sub = raw.split_whitespace().next().unwrap_or("");
            matches!(
                sub.to_ascii_lowercase().as_str(),
                "list" | "ls" | "show" | "open" | "status" | "info" | "delete" | "remove" | "rm"
            )
        });
    }
    if !remote_turn_with_bridge {
        return false;
    }
    // The turn is in the daemon: the local agent lock is a free stub, so arms that
    // lock it briefly (feature toggles, reasoning effort, checkpoint reads, the
    // compaction/bgsaver reset) cannot freeze the UI or race the running turn.
    match name {
        "/memory" | "/notes" | "/skills" | "/mcp" | "/thinking" | "/think" | "/reasoning"
        | "/diff" | "/auto-compact" => true,
        // Listing checkpoints is a read; restoring (`/rewind <n>`) rewrites files.
        "/rewind" => arg.is_none(),
        // Only the reset forms reach the dispatcher (the native route opens the
        // picker for every other argument); mirror its reset vocabulary.
        "/bg-model" | "/compact-model" | "/bgsaver-model" => arg.is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "reset" | "default" | "off"
            )
        }),
        _ => false,
    }
}

pub async fn run_slash_command(
    env: &mut Env<'_>,
    st: &mut TuiState,
    _terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    cmd: &str,
    display: &str,
) -> Result<Flow, HarnessError> {
    let parts: Vec<&str> = cmd.trim().splitn(2, ' ').collect();
    let name = parts[0];
    let arg = parts
        .get(1)
        .copied()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Handle native TUI routes first so there's zero screen flash.
    super::trace_event(&format!("slash start {name}"));
    match name {
        "/help" | "/?" if arg.is_none() => {
            st.modal = ActiveModal::Help { scroll: 0 };
            return Ok(Flow::Continue);
        }
        // `/mcp` and `/mcp list` open the interactive list in a popup. `/mcp on|off|tools` and
        // anything else still go through the dispatcher.
        "/mcp" if arg.is_none() || arg == Some("list") => {
            super::open_mcp_list(env, st);
            return Ok(Flow::Continue);
        }
        // Same for `/skills`: the popup pins skills. `/skills pin|unpin|on|off` still dispatch.
        "/skills" if arg.is_none() || arg == Some("list") => {
            super::open_skills_list(env, st).await;
            return Ok(Flow::Continue);
        }
        "/team" | "/teams"
            if arg.is_some_and(|a| {
                a.split_whitespace().next().is_some_and(|s| {
                    s.eq_ignore_ascii_case("open") || s.eq_ignore_ascii_case("grid")
                })
            }) =>
        {
            let rest = arg
                .unwrap()
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim())
                .filter(|s| !s.is_empty());
            match rest {
                Some(name) => match harness_core::team::load_team(name) {
                    Ok(manifest) => super::open_team_grid(env, st, manifest).await,
                    Err(err) => env.ui.emit_above(&format!("✖ {err}")),
                },
                None => {
                    // No name: open grid for the team owning the current session, else first registered.
                    let teams = harness_core::team::list_registered_teams();
                    let current = teams
                        .iter()
                        .find(|m| {
                            m.members.iter().any(|mb| {
                                harness_core::team::member_session_id(&m.name, &mb.name)
                                    == *env.session_id
                            })
                        })
                        .or_else(|| teams.first());
                    match current {
                        Some(manifest) => super::open_team_grid(env, st, manifest.clone()).await,
                        None => env
                            .ui
                            .emit_above("• No teams registered yet. Create one with /team"),
                    }
                }
            }
            return Ok(Flow::Continue);
        }
        "/sessions" | "/session" if arg.is_none() => {
            open_session_picker(env, st).await;
            return Ok(Flow::Continue);
        }
        "/model" | "/models" | "/provider" => {
            if let Some(target) = arg {
                let find_prov = |id: &str| {
                    harness_providers::catalog::find_provider(id).or_else(|| {
                        env.config.providers.get(id).map(|o| {
                            harness_providers::catalog::custom_provider_descriptor(
                                id,
                                o.base_url.as_deref().unwrap_or(""),
                            )
                        })
                    })
                };
                if let Some((prov_prefix, model_rest)) = target.split_once('/') {
                    if let Some(prov) = find_prov(prov_prefix) {
                        if !model_rest.trim().is_empty() {
                            if let Err(e) =
                                apply_model_selection(env, st, &prov.id, model_rest.trim(), true)
                                    .await
                            {
                                env.ui
                                    .set_transient_error(Some(format!("Model switch failed: {e}")));
                            }
                            return Ok(Flow::Continue);
                        }
                    }
                }
                if let Some(prov) = find_prov(target) {
                    open_models_for_provider(env, st, &prov.id, String::new()).await;
                } else {
                    open_provider_picker_with_query(env, st, target.to_string()).await;
                }
            } else {
                open_provider_picker(env, st).await;
            }
            return Ok(Flow::Continue);
        }
        "/expand" if arg.is_none() => {
            set_all_process_expanded(st, true);
            return Ok(Flow::Continue);
        }
        "/collapse" if arg.is_none() => {
            set_all_process_expanded(st, false);
            return Ok(Flow::Continue);
        }
        "/new" if arg.is_none() => {
            create_new_session(env, st).await?;
            return Ok(Flow::Continue);
        }
        "/delete" if arg.is_none() => {
            delete_current_session(env, st).await?;
            return Ok(Flow::Continue);
        }
        "/automation" if arg.is_none() => {
            st.composer
                .set_text(harness_scheduler::AUTOMATION_PREFILL.to_string());
            return Ok(Flow::Continue);
        }
        "/plugin" | "/plugins" if arg.is_none() => {
            st.composer
                .set_text(harness_plugins::PLUGIN_PREFILL.to_string());
            return Ok(Flow::Continue);
        }
        "/thinking" | "/think" | "/reasoning" if arg.is_none() => {
            open_thinking_picker(env, st).await;
            return Ok(Flow::Continue);
        }
        "/ban" => {
            super::bans::handle_ban_slash(env, st, arg).await?;
            return Ok(Flow::Continue);
        }
        "/unban" => {
            match arg.map(str::trim).filter(|value| !value.is_empty()) {
                Some(pattern) => super::bans::unban_command(env, st, pattern).await,
                None => {
                    st.selection_notice = Some((
                        "Usage: /unban <command or fragment>".to_string(),
                        std::time::Instant::now(),
                    ));
                }
            }
            return Ok(Flow::Continue);
        }
        "/skills" if arg.is_some_and(|a| a.starts_with("pin")) => {
            let rest = arg.unwrap().strip_prefix("pin").unwrap_or("").trim();
            if rest.is_empty() {
                let skills_arc = env.skills_arc.clone();
                let skills: &[harness_plugins::Skill] =
                    skills_arc.as_deref().map(Vec::as_slice).unwrap_or(&[]);
                let items: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
                if items.is_empty() {
                    env.ui.emit_above("No skills installed to pin.");
                } else {
                    st.modal = ActiveModal::SelectModal {
                        title: "Select Skill to Pin".to_string(),
                        items: items.clone(),
                        selected: 0,
                        action: SelectAction::SkillPinSelect { skills: items },
                    };
                }
                return Ok(Flow::Continue);
            }
        }
        "/voice" => {
            handle_voice_slash_command(env, st, arg).await?;
            return Ok(Flow::Continue);
        }
        "/update" if arg == Some("dismiss") => {
            let dismissed = match &st.update_status {
                Some(status) => crate::commands::update::dismiss_update_tag(&status.latest_tag),
                None => crate::commands::update::dismiss_update(),
            };
            match dismissed {
                Some(tag) => {
                    st.update_status = None;
                    if matches!(st.modal, ActiveModal::UpdateAvailable { .. }) {
                        st.modal = ActiveModal::None;
                    }
                    env.ui.emit_above(&format!(
                        "{} Won't remind you about {} again.",
                        "✔".green().bold(),
                        tag
                    ));
                }
                None => env
                    .ui
                    .emit_above(&format!("{} No update notice to dismiss.", "•".cyan())),
            }
            return Ok(Flow::Continue);
        }
        "/update" => {
            let config_clone = env.config.clone();
            env.ui
                .emit_above(&format!("{} Checking for updates...", "•".cyan()));
            match crate::commands::update::run_update_headless(&config_clone, false).await {
                Ok(Some((from, to))) => {
                    env.ui.emit_above(&format!(
                        "{} Successfully updated from {} to {}! Restart luna to apply.",
                        "✔".green().bold(),
                        from,
                        to
                    ));
                    st.update_status = None;
                }
                Ok(None) => {
                    env.ui.emit_above(&format!(
                        "{} Luna is already up to date ({}).",
                        "✔".green().bold(),
                        crate::commands::update::CURRENT_DISPLAY
                    ));
                }
                Err(e) => {
                    env.ui
                        .emit_above(&format!("{} Update failed: {}", "✖".red().bold(), e));
                }
            }
            return Ok(Flow::Continue);
        }
        "/settings" if arg.is_none() => {
            let snap =
                crate::commands::chat::tui::settings_view::build_settings_snapshot_async(env, st)
                    .await;
            st.modal = ActiveModal::Settings(
                crate::commands::chat::tui::settings_view::SettingsState::new(
                    crate::commands::chat::tui::settings_view::SettingsSection::Preferences,
                    0,
                    snap,
                ),
            );
            return Ok(Flow::Continue);
        }
        "/auto-compact" | "/autocompact" if arg.is_none() => {
            open_auto_compact_threshold(env, st).await;
            return Ok(Flow::Continue);
        }
        "/compact" if arg.is_none() => {
            if st.is_turn_active()
                || env.compacting.load(Ordering::SeqCst)
                || env.ui.is_compacting()
            {
                env.ui.set_transient_error(Some(
                    "Cannot compact while a turn is running or compaction is in progress"
                        .to_string(),
                ));
                return Ok(Flow::Continue);
            }
            env.ui.start_compaction(true);
            env.compacting.store(true, Ordering::SeqCst);
            env.ui.notify_tui();
            let ui = env.ui.clone();
            let compacting = env.compacting.clone();
            if let Some(bridge) = st
                .web_bridge
                .clone()
                .filter(|_| st.active_orchestrator.is_none())
            {
                let sid = env.session_id.clone();
                tokio::spawn(async move {
                    if let Err(e) = bridge.compact_session(&sid).await {
                        compacting.store(false, Ordering::SeqCst);
                        ui.finish_compaction();
                        ui.emit_above(&format!("✖ Failed to compact session: {e}"));
                    }
                });
                return Ok(Flow::Continue);
            }
            let agent = env.agent.clone();
            let context_max = crate::commands::context_window::context_window(
                env.config,
                env.discovery.as_ref(),
                env.current_provider,
                env.current_model,
            );
            tokio::spawn(async move {
                let Ok(ag) = agent.try_lock() else {
                    compacting.store(false, Ordering::SeqCst);
                    ui.finish_compaction();
                    ui.emit_above(
                        "✖ Cannot compact while a turn is running: interrupt it, then run /compact",
                    );
                    return;
                };
                match ag.compact_current_session().await {
                    Ok(_notice) => {
                        let context_used = ag.estimate_session_tokens().await.unwrap_or(0);
                        ui.update_status(context_used, context_max);
                    }
                    Err(e) => {
                        compacting.store(false, Ordering::SeqCst);
                        ui.finish_compaction();
                        ui.emit_above(&format!("✖ Failed to compact session: {e}"));
                    }
                }
            });
            return Ok(Flow::Continue);
        }
        "/connect" => {
            open_providers_settings(env, st).await;
            return Ok(Flow::Continue);
        }
        "/jobs" | "/tasks" | "/subagents" => {
            open_task_list(env, st).await;
            return Ok(Flow::Continue);
        }
        "/profile" | "/profiles" => {
            route_profile_command(env, st, arg);
            return Ok(Flow::Continue);
        }
        "/dir" | "/workspace" => {
            let raw = arg.map(str::trim).filter(|value| !value.is_empty());
            let is_reset = raw.is_some_and(|value| {
                matches!(
                    value.to_ascii_lowercase().as_str(),
                    "reset" | "--reset" | "-r"
                )
            });
            if is_reset {
                if let Err(error) = reset_workspace(&env.ui, env.config, &env.agent).await {
                    env.ui
                        .set_transient_error(Some(format!("Workspace reset failed: {error}")));
                }
                return Ok(Flow::Continue);
            }
            let (path, scope) = parse_dir_args(raw);
            match path {
                Some(path) => match scope {
                    Some(is_global) => {
                        let expanded = harness_core::config::expand_tilde(&path);
                        if !std::path::PathBuf::from(&expanded).is_dir() {
                            env.ui
                                .set_transient_error(Some(format!("Directory not found: {path}")));
                        } else if let Err(error) =
                            apply_dir_choice(&env.ui, env.config, &env.agent, &path, is_global)
                                .await
                        {
                            env.ui.set_transient_error(Some(format!(
                                "Workspace change failed: {error}"
                            )));
                        }
                    }
                    None => open_dir_scope(st, path),
                },
                None => open_dir_input(st, scope),
            }
            return Ok(Flow::Continue);
        }
        "/default_model" | "/default-model" => {
            let global = model_scope_arg(arg);
            open_provider_picker_for(env, st, ModelTarget::Default { global }).await;
            return Ok(Flow::Continue);
        }
        "/instructions" => {
            super::instructions::open_instructions_list(env.config, st);
            return Ok(Flow::Continue);
        }
        "/bg-model" | "/compact-model" | "/bgsaver-model" => {
            let is_reset = arg.is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "reset" | "default" | "off"
                )
            });
            if !is_reset {
                let global = compact_scope_arg(arg);
                open_provider_picker_for(env, st, ModelTarget::BgModel { global }).await;
                return Ok(Flow::Continue);
            }
        }
        "/memory" => {
            let trimmed = arg.map(str::trim).filter(|s| !s.is_empty());
            match trimmed {
                None => {
                    open_memory_project_picker(st).await;
                    return Ok(Flow::Continue);
                }
                Some(val) => {
                    let lower = val.to_ascii_lowercase();
                    if matches!(lower.as_str(), "list" | "projects") {
                        open_memory_project_picker(st).await;
                        return Ok(Flow::Continue);
                    }
                    if matches!(lower.as_str(), "reset" | "all" | "default" | "clear") {
                        st.memory_project_filter = None;
                    } else if !matches!(
                        lower.as_str(),
                        "on" | "off"
                            | "enable"
                            | "disable"
                            | "enabled"
                            | "disabled"
                            | "true"
                            | "false"
                    ) {
                        st.memory_project_filter = Some(val.to_string());
                    }
                }
            }
        }
        "/subagent" => {
            let trimmed = arg.unwrap_or("").trim();
            let mut words = trimmed.split_whitespace();
            match words.next().map(str::to_ascii_lowercase).as_deref() {
                None | Some("list" | "show" | "status") => {
                    super::subagent_fallbacks::open_subagent_list(env, st);
                }
                Some("add") => {
                    if env.config.subagents.len() >= harness_core::SUBAGENT_MAX_SELECTIONS {
                        env.ui.set_transient_error(Some(format!(
                            "Subagent list is full ({} slots); remove or replace a slot first.",
                            harness_core::SUBAGENT_MAX_SELECTIONS
                        )));
                    } else {
                        open_provider_picker_for(env, st, ModelTarget::SubagentSlot(None)).await;
                    }
                }
                Some("replace") => {
                    let slot = words.next().and_then(|v| v.parse::<usize>().ok());
                    match slot {
                        Some(n) if n >= 1 && n <= env.config.subagents.len() => {
                            open_provider_picker_for(
                                env,
                                st,
                                ModelTarget::SubagentSlot(Some(n - 1)),
                            )
                            .await;
                        }
                        _ => env.ui.set_transient_error(Some(format!(
                            "Usage: /subagent replace <n> (list has {} slots)",
                            env.config.subagents.len()
                        ))),
                    }
                }
                Some("remove" | "delete" | "rm") => {
                    let slot = words.next().and_then(|v| v.parse::<usize>().ok());
                    match slot {
                        Some(n) if n >= 1 && n <= env.config.subagents.len() => {
                            let mut selections = env.config.subagents.clone();
                            let removed = selections.remove(n - 1);
                            match crate::commands::chat::commands::save_subagent_list(
                                env.config,
                                Some(&env.delegate_tool),
                                &env.cred_manager,
                                &env.discovery,
                                env.session_id,
                                selections,
                            ) {
                                Ok(()) => notify_setting_change(
                                    st,
                                    format!(
                                        "✔ Removed subagent slot {n}: {} ({})",
                                        removed.model, removed.provider
                                    ),
                                ),
                                Err(e) => env.ui.set_transient_error(Some(format!(
                                    "Subagent list failed: {e}"
                                ))),
                            }
                        }
                        _ => env.ui.set_transient_error(Some(format!(
                            "Usage: /subagent remove <n> (list has {} slots)",
                            env.config.subagents.len()
                        ))),
                    }
                }
                Some("move") => {
                    let parsed = match (words.next(), words.next()) {
                        (Some(a), Some(b)) => a.parse::<usize>().ok().zip(b.parse::<usize>().ok()),
                        _ => None,
                    };
                    let len = env.config.subagents.len();
                    match parsed {
                        Some((from, to)) if from >= 1 && to >= 1 && from <= len && to <= len => {
                            let mut selections = env.config.subagents.clone();
                            let moved = selections.remove(from - 1);
                            selections.insert(to - 1, moved);
                            match crate::commands::chat::commands::save_subagent_list(
                                env.config,
                                Some(&env.delegate_tool),
                                &env.cred_manager,
                                &env.discovery,
                                env.session_id,
                                selections,
                            ) {
                                Ok(()) => notify_setting_change(
                                    st,
                                    format!("✔ Subagent slot {from} moved to position {to}"),
                                ),
                                Err(e) => env.ui.set_transient_error(Some(format!(
                                    "Subagent list failed: {e}"
                                ))),
                            }
                        }
                        _ => env.ui.set_transient_error(Some(format!(
                            "Usage: /subagent move <n> <m> (list has {len} slots)"
                        ))),
                    }
                }
                Some("clear" | "reset" | "off") => {
                    match crate::commands::chat::commands::save_subagent_list(
                        env.config,
                        Some(&env.delegate_tool),
                        &env.cred_manager,
                        &env.discovery,
                        env.session_id,
                        Vec::new(),
                    ) {
                        Ok(()) => notify_setting_change(
                            st,
                            "✔ Subagent fallbacks cleared — children run on the session model",
                        ),
                        Err(e) => env
                            .ui
                            .set_transient_error(Some(format!("Subagent list failed: {e}"))),
                    }
                }
                Some(_) => {
                    env.ui.set_transient_error(Some(
                        "Usage: /subagent [add | replace <n> | move <n> <m> | remove <n> | clear]"
                            .into(),
                    ));
                }
            }
            return Ok(Flow::Continue);
        }
        "/orchestrator" => {
            let trimmed = arg.unwrap_or("").trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("edit") {
                super::orchestrator::open_orchestrator_edit_list(env, st);
            } else if let Some(rest) = trimmed.strip_prefix("create") {
                let name = rest.trim();
                let name_opt = if name.is_empty() {
                    None
                } else {
                    Some(name.to_string())
                };
                super::orchestrator::open_orchestrator_create(env, st, name_opt).await;
            } else if let Some(rest) = trimmed.strip_prefix("use") {
                let name = rest.trim();
                if name.is_empty() {
                    super::orchestrator::open_orchestrator_use_list(env, st);
                } else if let Err(e) = super::orchestrator::apply_orchestrator(env, st, name).await
                {
                    env.ui.set_transient_error(Some(e.to_string()));
                }
            } else {
                env.ui.set_transient_error(Some(
                    "Usage: /orchestrator create [name] | /orchestrator edit | /orchestrator use <name>".into(),
                ));
            }
            return Ok(Flow::Continue);
        }
        "/plan" => {
            let next = if st.mode == AgentMode::Plan {
                AgentMode::Default
            } else {
                AgentMode::Plan
            };
            apply_agent_mode(env, st, next);
            return Ok(Flow::Continue);
        }
        "/yolo" => {
            // Idempotent alias: set the yolo approval level — /yolo never
            // changes the working mode (use Shift+Tab or /work for that).
            match set_approval_level(env, harness_core::ApprovalLevel::Yolo) {
                Ok(()) => super::sync_approval_level_remote(env, st),
                Err(e) => env.ui.set_transient_error(Some(e)),
            }
            return Ok(Flow::Continue);
        }
        "/approvals" | "/approval" => {
            let trimmed = arg.map(str::trim).unwrap_or("");
            let lower = trimmed.to_ascii_lowercase();
            // `status` and switches are silent — the level token beside the
            // thinking level already shows the current level.
            if lower == "status" {
                return Ok(Flow::Continue);
            }
            let result = match lower.as_str() {
                "" => cycle_approvals(env),
                _ => match harness_core::ApprovalLevel::parse_lossy(&lower) {
                    // `deny` as a typed level is a session deny-all policy.
                    Ok(level) => set_approval_level(env, level),
                    Err(_) => Err(format!(
                        "Usage: /approvals [ask|auto|yolo|on|off|status] (got '{lower}')"
                    )),
                },
            };
            match result {
                Ok(()) => super::sync_approval_level_remote(env, st),
                Err(e) => env.ui.set_transient_error(Some(e)),
            }
            return Ok(Flow::Continue);
        }
        "/work" => {
            let trimmed = arg.map(str::trim).unwrap_or("");
            let lower = trimmed.to_ascii_lowercase();
            if matches!(lower.as_str(), "off" | "stop" | "exit") {
                apply_agent_mode(env, st, AgentMode::Default);
                return Ok(Flow::Continue);
            }
            if lower == "status" {
                return Ok(Flow::Continue);
            }
            if matches!(lower.as_str(), "resume" | "restart") {
                let Some(run) = st.active_work.as_mut() else {
                    env.ui.set_transient_error(Some(
                        "No paused/blocked Work run to resume — /work <objective> to start one"
                            .into(),
                    ));
                    return Ok(Flow::Continue);
                };
                if !matches!(
                    run.phase,
                    harness_core::WorkPhase::Paused | harness_core::WorkPhase::Blocked
                ) {
                    env.ui.set_transient_error(Some(format!(
                        "Work run is {}, nothing to resume (/work status)",
                        run.phase.as_str()
                    )));
                    return Ok(Flow::Continue);
                }
                run.resume();
                env.approval_stats
                    .consecutive_denials
                    .store(0, std::sync::atomic::Ordering::SeqCst);
                st.work_wake_at = Some(std::time::Instant::now());
                // Re-arm the persistent controls and relaunch a fresh turn
                // now: resume is an explicit user action, not a timer wake,
                // so it does not wait for the idle tick.
                let objective = run.objective.clone();
                {
                    let controls =
                        super::sessions::persistent_controls_for(&env.config.work, &objective);
                    let _ = &controls;
                    if let Some(bridge) = &env.web_bridge {
                        let _ = bridge
                            .set_session_config(
                                env.session_id.as_str(),
                                serde_json::json!({
                                    "persistent_objective": objective,
                                    "persistent_deadline_secs": env.config.work.deadline_secs,
                                    "persistent_max_stalled_rounds": env.config.work.max_stalled_rounds.max(1),
                                    "persistent_max_denials": env.config.work.max_consecutive_approval_denials.max(1) as u64,
                                }),
                            )
                            .await;
                    }
                }
                if st.active_turn.is_none() && !st.remote_turn_active && agent_is_free(&env.agent) {
                    if let Some(r) = st.active_work.as_mut() {
                        r.phase = harness_core::WorkPhase::Running;
                    }
                    let prompt = st
                        .active_work
                        .as_ref()
                        .map(|r| r.continuation_prompt())
                        .unwrap_or_else(|| objective.clone());
                    st.work_wake_at = None;
                    if env.web_bridge.is_some() {
                        st.remote_turn_active = true;
                        super::launch_remote_or_local_turn(&prompt, None, env, st);
                    }
                }
                return Ok(Flow::Continue);
            }
            // Bare "/work" or "/work <objective>".
            let objective = if trimmed.is_empty() {
                match st.active_goal.take() {
                    Some(goal) => {
                        env.ui.set_goal_status(None);
                        goal.objective
                    }
                    None => {
                        env.ui.set_transient_error(Some(
                            "Usage: /work <objective> | /work off | /work resume | /work status \
                             (a bare /work adopts the active /goal objective, if any)"
                                .into(),
                        ));
                        return Ok(Flow::Continue);
                    }
                }
            } else {
                trimmed.to_string()
            };
            let run = match harness_core::WorkRunState::new(objective) {
                Ok(run) => run,
                Err(e) => {
                    env.ui.set_transient_error(Some(e.to_string()));
                    return Ok(Flow::Continue);
                }
            };
            let objective = run.objective.clone();
            st.active_work = Some(run);
            st.work_wake_at = None;
            apply_agent_mode(env, st, AgentMode::Work);
            // apply_agent_mode only stops a run when *leaving* Work; the run
            // armed above must survive entering Work mode. Arm the agent's
            // persistent controls before launching so the first model call
            // already sees them (apply_agent_mode's spawned arm is the
            // backstop for the busy path below).
            {
                let controls =
                    super::sessions::persistent_controls_for(&env.config.work, &objective);
                let _ = &controls;
                if let Some(bridge) = &env.web_bridge {
                    let _ = bridge
                        .set_session_config(
                            env.session_id.as_str(),
                            serde_json::json!({
                                "persistent_objective": objective,
                                "persistent_deadline_secs": env.config.work.deadline_secs,
                                "persistent_max_stalled_rounds": env.config.work.max_stalled_rounds.max(1),
                                "persistent_max_denials": env.config.work.max_consecutive_approval_denials.max(1) as u64,
                            }),
                        )
                        .await;
                }
            }
            if st.active_turn.is_none() && !st.remote_turn_active && agent_is_free(&env.agent) {
                let display = format!("/work {objective}");
                super::launch_remote_or_local_turn(&objective, Some(&display), env, st);
            }
            return Ok(Flow::Continue);
        }
        "/clear" => {
            st.turns.clear();
            st.turn_meta.clear();
            st.settled_cache.clear();
            st.jump_to_latest();
            return Ok(Flow::Continue);
        }
        "/exit" | "/quit" => {
            return Ok(Flow::Break);
        }
        _ => {}
    }

    // Composer-level control commands (`/interrupt`, `/steer`, `/queue ...`, `/goal ...`)
    if st.remote_turn_active {
        match crate::commands::chat::turn::composer_command(cmd) {
            Some(crate::commands::chat::turn::ComposerCommand::Interrupt(text)) => {
                if text.is_empty() {
                    // Bare /interrupt: hard stop (Esc equivalent).
                    super::interrupt_turn(env, st).await;
                } else if env.web_bridge.is_some() {
                    // Soft interrupt WITH message over the web route: daemon
                    // redirect mode deposits into the agent interrupt queue
                    // and cancels the call in flight; the agent drains the
                    // text as the next round. (The old path hard-stopped via
                    // /interrupt endpoint and dropped the message.)
                    let label = format!("Interrupt: {text}");
                    super::send_remote_mid_turn_message(
                        text.clone(),
                        Vec::new(),
                        "redirect",
                        "↳ Interrupting with message".to_string(),
                        &label,
                        env,
                        st,
                    );
                    stamp_mid_turn_user_status(env, &text, "↳ interrupting with message");
                } else {
                    env.in_flight_tools
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(TurnProcessItem::user_message(&text));
                    st.jump_to_latest();
                    match env.interrupt_handle.interrupt(&text) {
                        harness_core::InterruptOutcome::Streaming => {
                            stamp_mid_turn_user_status(env, &text, "↳ interrupting with message");
                        }
                        harness_core::InterruptOutcome::Queued => {
                            stamp_mid_turn_user_status(
                                env,
                                &text,
                                "⏸ held until the running tool finishes",
                            );
                        }
                        harness_core::InterruptOutcome::Idle => {}
                    }
                }
                return Ok(Flow::Continue);
            }
            Some(crate::commands::chat::turn::ComposerCommand::GoalStop) => {
                if st.active_goal.take().is_some() {
                    env.ui.set_goal_status(None);
                    super::interrupt_turn(env, st).await;
                }
                return Ok(Flow::Continue);
            }
            Some(crate::commands::chat::turn::ComposerCommand::Steer(text))
                if env.web_bridge.is_some() =>
            {
                let notice = format!("⏩ Steered into active turn: {text}");
                let label = format!("Steer: {text}");
                super::send_remote_mid_turn_message(
                    text,
                    Vec::new(),
                    "steer",
                    notice,
                    &label,
                    env,
                    st,
                );
                return Ok(Flow::Continue);
            }
            _ => {}
        }
    }
    let mut _local_active = st.active_turn.is_some();
    if handle_composer_command(
        cmd,
        &mut st.queue,
        &env.steer_handle,
        &env.ui,
        &mut _local_active,
        &mut st.active_goal,
        &st.current_cancel,
        &env.interrupt_handle,
        &mut st.turns,
        &env.in_flight_tools,
        &env.interruptions,
        st.turn_start,
        &st.current_query,
        st.process_expanded,
        env.web_bridge.as_ref(),
        env.session_id.as_str(),
        context_window(
            env.config,
            env.discovery.as_ref(),
            env.current_provider,
            env.current_model,
        ),
    )
    .await
    {
        sync_turn_meta_len(env, st);
        super::drain_active_queue(env, st);
        return Ok(Flow::Continue);
    }

    // A running turn holds the agent lock (or is running remotely in `luna web`).
    // Awaiting the lock here would freeze the whole UI (no redraw, no keys, no approval prompt),
    // and mutating session state while `luna web` runs a turn would race on history, so the
    // command waits in the queue and the event loop runs it as soon as the turn is free —
    // unless it is one of the commands that need neither the agent lock nor turn state
    // (`slash_command_safe_mid_turn`), which run right away instead of being invisible
    // until the turn ends.
    let remote_turn_with_bridge = st.remote_turn_active && env.web_bridge.is_some();
    if (!agent_is_free(&env.agent) || st.is_turn_active())
        && !slash_command_safe_mid_turn(name, arg, remote_turn_with_bridge)
    {
        st.deferred_commands.push_back(cmd.to_string());
        return Ok(Flow::Continue);
    }

    let skills_arc = env.skills_arc.clone();
    let skills: &[harness_plugins::Skill] = skills_arc.as_deref().map(Vec::as_slice).unwrap_or(&[]);

    let prev_len = st.turns.len();
    let prev_session_id = env.session_id.clone();
    env.ui.begin_command_capture();
    let outcome = execute_slash_command(
        cmd,
        None,
        &env.ui,
        env.config,
        &env.cred_manager,
        &env.discovery,
        &env.agent,
        &env.store,
        env.session_id,
        env.current_provider,
        env.current_model,
        env.compact_provider,
        env.compact_model,
        &mut st.turns,
        &mut st.process_expanded,
        &env.todo_scope,
        env.skills_readout.as_deref(),
        skills,
        env.feature_toggles,
        &env.plan_mode,
        st.active_goal.as_ref(),
        Some(env.bg_queue.as_ref()),
        Some(env.delegate_tool.as_ref()),
        Some(&st.pending_images),
        &env.display_settings,
        env.web_bridge.as_ref(),
    )
    .await?;

    // Defense in depth: any slash command that changed `env.session_id`
    // (`/new <name>`, `/fork`, `/sessions <id>`, `/summarize`, etc.) must
    // immediately rebind `WebBridge::active_session` and drop stale turn gates,
    // otherwise incoming WS events for the new session are silently filtered out
    // and the TUI appears permanently stuck at "thinking".
    if *env.session_id != prev_session_id {
        let new_sid = env.session_id.clone();
        if let Some(ref bridge) = env.web_bridge {
            bridge.set_session(&new_sid);
        }
        st.remote_turn_active = false;
        st.active_turn = None;
        st.settle_replay = None;
        st.current_cancel = CancellationToken::new();
        st.current_query.clear();
        env.todo_scope.set_session(&new_sid);
        env.ui.clear_live_state();
        env.ui.set_turn_active(false);
        if let Ok(new_lock) = crate::commands::chat::tui::session_lock::TuiSessionLock::acquire(
            &crate::commands::web::runtime_dir(env.config),
            &new_sid,
        ) {
            st.session_lock = Some(new_lock);
        }
        super::sync_approval_level_remote(env, st);
        super::sync_working_mode_remote(env, st);
    }

    match outcome {
        SlashOutcome::Continue => {
            finish_slash_command(&env.ui, &mut st.turns, display, st.process_expanded, false);
            st.settled_cache.clear();
            if st.turns.len() < prev_len {
                st.turn_meta.truncate(st.turns.len());
                if st.turns.is_empty() {
                    st.reset_diff_counter();
                }
            }
            sync_turn_meta_len(env, st);
            // `/bg-model reset` (and `/compact-model reset`) rebound compaction here to the
            // session's active model; the runtime that folds `/compact` needs the same pair,
            // since nothing else tells it. A plain `/bg-model` goes through the picker instead.
            if matches!(name, "/bg-model" | "/compact-model") {
                let (provider, model) = super::approval::effective_compaction_pair(
                    env.compact_provider.as_deref(),
                    env.compact_model.as_deref(),
                    env.current_provider,
                    env.current_model,
                );
                super::approval::sync_remote_compaction(env, st, provider, model, false).await;
            }
            refresh_tabs(env, st).await;
            st.jump_to_latest();
            Ok(Flow::Continue)
        }
        SlashOutcome::Resume { display } => {
            let _ = env.ui.end_command_capture();
            if env.compacting.load(Ordering::SeqCst) {
                env.ui.set_transient_error(Some(
                    "Wait for compaction to finish before continuing.".into(),
                ));
            } else if st.is_turn_active() {
                env.ui.set_transient_error(Some(
                    "A turn is already running; /continue will wake the agent when it finishes."
                        .into(),
                ));
            } else {
                st.jump_to_latest();
                super::launch_continue_turn(Some(&display), env, st);
            }
            Ok(Flow::Continue)
        }
        SlashOutcome::Turn { prompt, display } => {
            let _ = env.ui.end_command_capture();
            if env.compacting.load(Ordering::SeqCst) {
                st.queue.push_back(prompt);
                env.ui.set_queue_depth(st.queue.len());
            } else {
                st.jump_to_latest();
                super::launch_remote_or_local_turn(&prompt, Some(&display), env, st);
            }
            Ok(Flow::Continue)
        }
        SlashOutcome::StartGoal {
            state,
            prompt,
            display,
        } => {
            let _ = env.ui.end_command_capture();
            if st.is_turn_active() {
                env.ui.set_transient_error(Some(
                    "Wait for the active turn to finish before starting a goal loop.".into(),
                ));
                return Ok(Flow::Continue);
            }
            let iter = state.iteration;
            let max_iter = state.max_iterations;
            st.active_goal = Some(state);
            env.ui.set_goal_status(Some((iter, max_iter)));
            st.jump_to_latest();
            super::launch_remote_or_local_turn(&prompt, Some(&display), env, st);
            Ok(Flow::Continue)
        }
        SlashOutcome::OpenBypassMenu {
            armed,
            timeout_secs,
        } => {
            let _ = env.ui.end_command_capture();
            let toggle_label = if armed {
                "Turn bypass OFF".to_string()
            } else {
                "Turn bypass ON (setup device)".to_string()
            };
            st.modal = ActiveModal::SelectModal {
                title: "OpenCode Free Bypass".to_string(),
                items: vec![
                    toggle_label,
                    format!("Post-reset wait timeout ({timeout_secs}s)"),
                    "Re-run device setup".to_string(),
                ],
                selected: 0,
                action: SelectAction::BypassMenu { armed },
            };
            Ok(Flow::Continue)
        }
        SlashOutcome::Exit => Ok(Flow::Break),
    }
}

#[cfg(test)]
mod mid_turn_safety_tests {
    use super::slash_command_safe_mid_turn;

    #[test]
    fn always_safe_commands_run_under_any_turn() {
        for name in [
            "/opencode-free-bypass",
            "/opencode-free",
            "/usage",
            "/todo",
            "/expand",
            "/collapse",
            "/help",
            "/commands",
            "/name",
            "/pair",
            "/heartbeat",
            "/hb",
            "/settings",
        ] {
            assert!(
                slash_command_safe_mid_turn(name, None, false),
                "{name} should be safe mid-turn without a remote turn"
            );
            assert!(
                slash_command_safe_mid_turn(name, Some("arg"), true),
                "{name} should be safe mid-turn with a remote turn"
            );
        }
    }

    #[test]
    fn remote_only_commands_need_the_remote_turn() {
        for name in [
            "/memory",
            "/notes",
            "/skills",
            "/mcp",
            "/thinking",
            "/think",
            "/reasoning",
            "/diff",
            "/auto-compact",
        ] {
            assert!(
                !slash_command_safe_mid_turn(name, Some("on"), false),
                "{name} locks the local agent: unsafe under a local turn"
            );
            assert!(
                slash_command_safe_mid_turn(name, Some("on"), true),
                "{name} should be safe while the turn runs in the daemon"
            );
        }
        // `/rewind` bare lists checkpoints (read); a turn number restores files.
        assert!(slash_command_safe_mid_turn("/rewind", None, true));
        assert!(!slash_command_safe_mid_turn("/rewind", Some("3"), true));
        assert!(!slash_command_safe_mid_turn("/rewind", None, false));
        // Only the reset forms of the compaction/bgsaver model commands reach the gate.
        for name in ["/bg-model", "/compact-model", "/bgsaver-model"] {
            assert!(
                slash_command_safe_mid_turn(name, Some("reset"), true),
                "{name}"
            );
            assert!(
                !slash_command_safe_mid_turn(name, Some("reset"), false),
                "{name}"
            );
            assert!(!slash_command_safe_mid_turn(name, None, true), "{name}");
        }
    }

    #[test]
    fn turn_mutating_commands_stay_deferred() {
        for (name, arg) in [
            ("/new", None),
            ("/delete", None),
            ("/fork", None),
            ("/summarize", None),
            ("/sessions", Some("other")),
            ("/continue", None),
            ("/goal", Some("ship it")),
            ("/automation", Some("nightly")),
            ("/plugin", Some("a plugin")),
            ("/remember", None),
            ("/compact", None),
            ("/some-skill", None),
            ("/definitely-unknown", None),
        ] {
            assert!(
                !slash_command_safe_mid_turn(name, arg, true),
                "{name} must stay deferred while a turn is active"
            );
        }
    }
}
