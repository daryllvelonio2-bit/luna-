//! The non-interactive loop: print a prompt, read a line, answer it.
//!
//! Used whenever stdout is not an attended terminal. There is no composer, so the commands that
//! need one (the pickers, the key channel) are answered with plain text here instead.

use std::io::{self, Write};

use colored::Colorize;
use tokio_util::sync::CancellationToken;

use harness_core::{HarnessError, SessionStore};

use super::commands::{
    command_entries, handle_auto_compact_command, handle_compact_command,
    handle_compact_model_switch, handle_default_model_switch, handle_delete_command,
    handle_diff_command, handle_feature_toggle, handle_feature_toggle_remote, handle_fork_command,
    handle_memory_command, handle_memory_command_remote, handle_model_switch, handle_name_command,
    handle_new_command, handle_reasoning_switch, handle_reasoning_switch_remote,
    handle_rewind_command, handle_sessions_switch, handle_settings_command,
    handle_summarize_and_new_command, handle_thinking_switch, handle_thinking_switch_remote,
    handle_usage_command, is_bare_feature_command, looks_like_path, Feature,
};
use super::render::{
    background_subagent_resume_prompt, format_subagent_system_message, reply_for_display,
    TurnRecord, LUNA_LABEL, PROMPT,
};
use super::setup::ChatRuntime;
use super::todo;
use super::viewer;

/// Run the piping loop until stdin closes or the user asks to leave.
pub(super) async fn run(rt: &mut ChatRuntime) -> Result<(), HarnessError> {
    restore_saved_orchestrator(rt).await;
    let cancel_token = CancellationToken::new();
    let mut turns: Vec<TurnRecord> = Vec::new();
    let mut process_expanded = false;
    while let Some(query) = read_query()? {
        if query.is_empty() {
            continue;
        }
        if handle_model_commands(rt, &query).await? {
            continue;
        }
        if handle_session_commands(rt, &query, &mut turns, &mut process_expanded).await? {
            continue;
        }
        let query = normalize_bare_feature(query);
        if handle_help_and_feature_commands(rt, &query).await? {
            continue;
        }
        if handle_plan_and_fork_commands(rt, &query).await? {
            continue;
        }
        if handle_tasks_command(rt, &query).await {
            continue;
        }
        if handle_heartbeat_command(rt, &query).await {
            continue;
        }
        if handle_reasoning_commands(rt, &query).await? {
            continue;
        }
        if handle_name_and_summarize_commands(rt, &query).await? {
            continue;
        }
        if handle_maintenance_commands(rt, &query, &mut process_expanded).await? {
            continue;
        }
        if handle_session_reset_commands(rt, &query).await? {
            continue;
        }
        if handle_goal_command_piped(rt, &query, &cancel_token).await? {
            drain_delegate_completions(rt, &cancel_token, true).await?;
            continue;
        }
        run_piped_turn(rt, query, &cancel_token).await?;
        drain_delegate_completions(rt, &cancel_token, true).await?;
    }
    // EOF: no reader left to report to, but the results still belong in the transcript so
    // the next session replays them instead of losing the children's work.
    drain_delegate_completions(rt, &cancel_token, false).await?;
    Ok(())
}

/// Store finished subagents' results and, while `wake` holds, run the turn that reports them.
///
/// Piped mode has no event loop to wake while it sits in `read_line`, so completions are
/// collected here — after every turn — instead: each result is stored in its parent
/// session, and one resume turn per batch lets the parent report back. Completions for
/// other sessions are stored only; their next turn replays them.
async fn drain_delegate_completions(
    rt: &mut ChatRuntime,
    cancel_token: &CancellationToken,
    wake: bool,
) -> Result<(), HarnessError> {
    loop {
        let mut wake_parent = false;
        while let Ok(record) = rt.delegate_rx.try_recv() {
            let owner = record
                .parent_session
                .clone()
                .unwrap_or_else(|| rt.session_id.clone());
            let message = harness_core::Message::system(format_subagent_system_message(&record));
            if let Err(error) = rt.store.append(&owner, &message, false).await {
                tracing::warn!("failed to store subagent completion: {}", error);
                continue;
            }
            if wake && owner == rt.session_id {
                wake_parent = true;
            }
        }
        if !wake_parent {
            return Ok(());
        }
        run_piped_turn(rt, background_subagent_resume_prompt(), cancel_token).await?;
    }
}

/// Print the prompt and read one line. `None` means EOF or an explicit exit.
fn read_query() -> Result<Option<String>, HarnessError> {
    print!("{}", PROMPT.bold().yellow());
    io::stdout()
        .flush()
        .map_err(|e| HarnessError::Io(e.to_string()))?;

    let mut input = String::new();
    let read = io::stdin()
        .read_line(&mut input)
        .map_err(|e| HarnessError::Io(e.to_string()))?;
    if read == 0 {
        return Ok(None);
    }
    let query = input.trim();
    if query.eq_ignore_ascii_case("exit") || query.eq_ignore_ascii_case("quit") {
        return Ok(None);
    }
    Ok(Some(query.to_string()))
}

fn normalize_bare_feature(query: String) -> String {
    if is_bare_feature_command(&query) && !query.starts_with('/') {
        format!("/{}", query.trim())
    } else {
        query
    }
}

/// `/model`, `/models`, `/provider`, `/compact-model`, and `/default_model`.
async fn handle_model_commands(rt: &mut ChatRuntime, query: &str) -> Result<bool, HarnessError> {
    if query.eq_ignore_ascii_case("/model")
        || query.eq_ignore_ascii_case("/models")
        || query.eq_ignore_ascii_case("/provider")
    {
        handle_model_switch(
            None,
            rt.ui.as_ref(),
            &rt.config,
            &rt.cred_manager,
            &rt.discovery,
            &rt.agent,
            rt.store.as_ref(),
            &rt.session_id,
            &mut rt.current_provider,
            &mut rt.current_model,
            &rt.compact_model,
            Some(rt.delegate_tool.as_ref()),
        )
        .await?;
        return Ok(true);
    }
    if query.starts_with("/compact-model") {
        let arg = query.strip_prefix("/compact-model").unwrap().trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        handle_compact_model_switch(
            None,
            rt.ui.as_ref(),
            &rt.config,
            &rt.cred_manager,
            &rt.discovery,
            &rt.agent,
            rt.store.as_ref(),
            &rt.session_id,
            &rt.current_provider,
            &rt.current_model,
            &mut rt.compact_provider,
            &mut rt.compact_model,
            arg_opt,
        )
        .await?;
        return Ok(true);
    }
    if query == "/default_model"
        || query.starts_with("/default_model ")
        || query == "/default-model"
        || query.starts_with("/default-model ")
    {
        let arg = query
            .strip_prefix("/default_model")
            .or_else(|| query.strip_prefix("/default-model"))
            .unwrap_or("")
            .trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        handle_default_model_switch(
            None,
            rt.ui.as_ref(),
            &mut rt.config,
            &rt.cred_manager,
            &rt.discovery,
            &rt.agent,
            rt.store.as_ref(),
            &rt.session_id,
            &mut rt.current_provider,
            &mut rt.current_model,
            &rt.compact_model,
            arg_opt,
            Some(rt.delegate_tool.as_ref()),
        )
        .await?;
        return Ok(true);
    }
    Ok(false)
}

/// `/sessions` and `/session`: switch to another stored session.
async fn handle_session_commands(
    rt: &mut ChatRuntime,
    query: &str,
    turns: &mut Vec<TurnRecord>,
    process_expanded: &mut bool,
) -> Result<bool, HarnessError> {
    if query == "/sessions"
        || query == "/session"
        || query.starts_with("/sessions ")
        || query.starts_with("/session ")
    {
        let arg = query
            .split_once(' ')
            .map(|(_, a)| a.trim())
            .filter(|a| !a.is_empty());
        if let Err(e) = handle_sessions_switch(
            None,
            rt.ui.as_ref(),
            &rt.config,
            &rt.cred_manager,
            &rt.discovery,
            &rt.agent,
            &rt.store,
            &mut rt.session_id,
            &mut rt.current_provider,
            &mut rt.current_model,
            &mut rt.compact_provider,
            &mut rt.compact_model,
            turns,
            process_expanded,
            &rt.todo_scope,
            arg,
            Some(rt.delegate_tool.as_ref()),
        )
        .await
        {
            eprintln!("{} Failed to switch session: {}", "✖".red().bold(), e);
        }
        return Ok(true);
    }
    Ok(false)
}

/// `/help`, `/skills`, `/memory`, `/notes`, and `/mcp`.
async fn handle_help_and_feature_commands(
    rt: &mut ChatRuntime,
    query: &str,
) -> Result<bool, HarnessError> {
    let skills: &[harness_plugins::Skill] =
        rt.skills_arc.as_deref().map(Vec::as_slice).unwrap_or(&[]);
    if query == "/" || query.eq_ignore_ascii_case("/help") {
        for cmd in command_entries(
            &rt.config,
            skills,
            rt.feature_toggles.enabled(Feature::Skills),
        ) {
            println!("  {:<12} {}", cmd.name.cyan(), cmd.details.dimmed());
        }
        return Ok(true);
    }
    if query == "/skills" || query.starts_with("/skills ") {
        let arg = query.strip_prefix("/skills").unwrap_or("").trim();
        if !arg.is_empty() {
            match &rt.web_bridge {
                Some(bridge) => {
                    handle_feature_toggle_remote(
                        bridge,
                        &rt.session_id,
                        rt.ui.as_ref(),
                        &rt.feature_toggles,
                        Feature::Skills,
                        Some(arg),
                    )
                    .await;
                }
                None => {
                    handle_feature_toggle(
                        rt.ui.as_ref(),
                        &rt.feature_toggles,
                        &rt.agent,
                        Feature::Skills,
                        Some(arg),
                    )
                    .await;
                }
            }
        } else if !rt.feature_toggles.enabled(Feature::Skills) {
            println!(
                "\n{}\n",
                "Skills are OFF for this session. Use /skills on to enable them.".dimmed()
            );
        } else if let Some(ref readout) = rt.skills_readout {
            println!("\n{}\n{}\n", "Available skills:".bold(), readout);
        } else {
            println!("\n{}\n", "No specialized skills installed.".dimmed());
        }
        return Ok(true);
    }
    if query == "/memory" || query.starts_with("/memory ") {
        let arg = query.strip_prefix("/memory").unwrap_or("").trim();
        let arg = if arg.is_empty() { None } else { Some(arg) };
        match &rt.web_bridge {
            Some(bridge) => {
                handle_memory_command_remote(
                    bridge,
                    &rt.session_id,
                    rt.ui.as_ref(),
                    &rt.feature_toggles,
                    arg,
                )
                .await
            }
            None => {
                handle_memory_command(rt.ui.as_ref(), &rt.feature_toggles, &rt.agent, arg).await
            }
        }
        return Ok(true);
    }
    if query == "/notes" || query.starts_with("/notes ") {
        let arg = query.strip_prefix("/notes").unwrap_or("").trim();
        let arg = if arg.is_empty() { None } else { Some(arg) };
        handle_feature_toggle(
            rt.ui.as_ref(),
            &rt.feature_toggles,
            &rt.agent,
            Feature::Notes,
            arg,
        )
        .await;
        return Ok(true);
    }
    if query == "/mcp" || query.starts_with("/mcp ") {
        handle_mcp_command(rt, query).await;
        return Ok(true);
    }
    if query == "/voice" || query.starts_with("/voice ") {
        handle_voice_command(rt, query).await;
        return Ok(true);
    }
    Ok(false)
}

async fn handle_voice_command(rt: &mut ChatRuntime, query: &str) {
    let sub = query
        .strip_prefix("/voice")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let Some(bridge) = rt.web_bridge.clone() else {
        println!("\nVoice mode unavailable: luna web daemon is not connected.\n");
        return;
    };
    let sid = rt.session_id.clone();
    let set = |v: bool| {
        let b = bridge.clone();
        let sid = sid.clone();
        async move {
            let _ = b
                .set_session_config(&sid, serde_json::json!({ "voice_mode": v }))
                .await;
        }
    };
    match sub.as_str() {
        "status" => {
            let on = bridge
                .fetch_session_state(&sid)
                .await
                .ok()
                .and_then(|v| v.get("voice_mode").and_then(|x| x.as_bool()))
                .unwrap_or(false);
            println!("\nVoice mode: {}\n", if on { "ON" } else { "OFF" });
        }
        "off" | "disable" => {
            set(false).await;
            println!("\nVoice mode turned OFF.\n");
        }
        "on" | "enable" => {
            set(true).await;
            println!("\nVoice mode turned ON. Spoken voice-compatible summaries enabled.\n");
        }
        _ => {
            let cur = bridge
                .fetch_session_state(&sid)
                .await
                .ok()
                .and_then(|v| v.get("voice_mode").and_then(|x| x.as_bool()))
                .unwrap_or(false);
            let next = !cur;
            set(next).await;
            println!("\nVoice mode turned {}.\n", if next { "ON" } else { "OFF" });
        }
    }
}

async fn handle_mcp_command(rt: &mut ChatRuntime, query: &str) {
    let sub = query.strip_prefix("/mcp").unwrap_or("").trim();
    if matches!(
        sub,
        "on" | "off" | "enable" | "disable" | "enabled" | "disabled" | "true" | "false"
    ) {
        handle_feature_toggle(
            rt.ui.as_ref(),
            &rt.feature_toggles,
            &rt.agent,
            Feature::Mcp,
            Some(sub),
        )
        .await;
    } else if !rt.feature_toggles.enabled(Feature::Mcp) {
        println!(
            "\n{}\n",
            "MCP is OFF for this session. Use /mcp on to enable it.".dimmed()
        );
    } else if sub == "list" {
        println!("{}", crate::commands::mcp::format_mcp_servers(&rt.config));
    } else if sub == "tools" {
        println!(
            "{}",
            crate::commands::mcp::format_mcp_tools(&rt.config).await
        );
    } else {
        println!("{}", crate::commands::mcp::format_mcp_servers(&rt.config));
        if rt.config.mcp.enabled && rt.config.mcp.servers.iter().any(|s| s.enabled) {
            println!(
                "\n{}",
                crate::commands::mcp::format_mcp_tools(&rt.config).await
            );
        }
    }
}

/// `/plan` and `/fork`.
async fn handle_plan_and_fork_commands(
    rt: &mut ChatRuntime,
    query: &str,
) -> Result<bool, HarnessError> {
    if query == "/plan" || query.starts_with("/plan ") {
        let current = rt.plan_mode.load(std::sync::atomic::Ordering::SeqCst);
        let next = !current;
        rt.plan_mode
            .store(next, std::sync::atomic::Ordering::SeqCst);
        rt.ui.set_plan_mode(next);
        rt.ui.emit_above(&format!(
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
        return Ok(true);
    }
    if query == "/fork" || query.starts_with("/fork ") {
        let title_opt = query
            .strip_prefix("/fork")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        handle_fork_command(
            rt.ui.as_ref(),
            &rt.store,
            &mut rt.session_id,
            &rt.todo_scope,
            &rt.config,
            title_opt,
        )
        .await?;
        return Ok(true);
    }
    Ok(false)
}

/// `/jobs`, `/tasks`, `/subagents`.
async fn handle_tasks_command(rt: &mut ChatRuntime, query: &str) -> bool {
    if !(query == "/jobs"
        || query.starts_with("/jobs ")
        || query == "/tasks"
        || query.starts_with("/tasks ")
        || query == "/subagents"
        || query.starts_with("/subagents "))
    {
        return false;
    }
    let tasks =
        viewer::collect_tasks(Some(rt.bg_queue.as_ref()), Some(rt.delegate_tool.as_ref())).await;
    if tasks.is_empty() {
        println!(
            "\n{}\n",
            "No background tasks or subagents active or recorded.".dimmed()
        );
    } else {
        println!("\n{}", "Background tasks and subagents:".bold());
        for t in tasks {
            println!(
                "  {} [{}] ({}s) {}",
                t.id.cyan().bold(),
                t.status,
                t.elapsed_secs,
                t.command
            );
        }
        println!();
    }
    true
}

/// `/heartbeat` and `/hb`.
async fn handle_heartbeat_command(rt: &mut ChatRuntime, query: &str) -> bool {
    if !(query.starts_with("/heartbeat") || query.starts_with("/hb")) {
        return false;
    }
    let stripped = if let Some(s) = query.strip_prefix("/heartbeat") {
        s.trim()
    } else {
        query.strip_prefix("/hb").unwrap().trim()
    };
    let arg_opt = if stripped.is_empty() {
        None
    } else {
        Some(stripped)
    };
    crate::commands::heartbeat::handle_chat_heartbeat(
        arg_opt,
        rt.ui.as_ref(),
        &rt.config,
        &rt.agent,
        &rt.session_id,
        &rt.current_provider,
        &rt.current_model,
        &[],
    )
    .await;
    true
}

/// `/reasoning`, `/thinking`, and `/think`.
async fn handle_reasoning_commands(
    rt: &mut ChatRuntime,
    query: &str,
) -> Result<bool, HarnessError> {
    if query == "/reasoning" || query.starts_with("/reasoning ") {
        let arg = query.strip_prefix("/reasoning").unwrap().trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        if let Some(bridge) = &rt.web_bridge {
            handle_reasoning_switch_remote(bridge, &rt.session_id, rt.ui.as_ref(), None, arg_opt)
                .await?;
        } else {
            handle_reasoning_switch(None, rt.ui.as_ref(), &rt.agent, arg_opt).await?;
        }
        return Ok(true);
    }
    if query == "/thinking"
        || query.starts_with("/thinking ")
        || query == "/think"
        || query.starts_with("/think ")
    {
        let stripped = if let Some(s) = query.strip_prefix("/thinking") {
            s.trim()
        } else {
            query.strip_prefix("/think").unwrap().trim()
        };
        let arg_opt = if stripped.is_empty() {
            None
        } else {
            Some(stripped)
        };
        if let Some(bridge) = &rt.web_bridge {
            handle_thinking_switch_remote(bridge, &rt.session_id, rt.ui.as_ref(), None, arg_opt)
                .await?;
        } else {
            handle_thinking_switch(None, rt.ui.as_ref(), &rt.agent, arg_opt).await?;
        }
        return Ok(true);
    }
    Ok(false)
}

/// `/name` and `/summarize`.
async fn handle_name_and_summarize_commands(
    rt: &mut ChatRuntime,
    query: &str,
) -> Result<bool, HarnessError> {
    if query.starts_with("/name") {
        let arg = query.strip_prefix("/name").unwrap().trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        handle_name_command(rt.ui.as_ref(), rt.store.as_ref(), &rt.session_id, arg_opt).await?;
        return Ok(true);
    }
    if query.starts_with("/summarize") {
        let arg = query.strip_prefix("/summarize").unwrap().trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        // The summarized conversation carries its work into a new session, so
        // the list comes with it.
        handle_summarize_and_new_command(
            rt.ui.as_ref(),
            &rt.store,
            &rt.config,
            &rt.agent,
            &mut rt.session_id,
            &rt.current_provider,
            &rt.current_model,
            &rt.todo_scope,
            arg_opt,
        )
        .await?;
        return Ok(true);
    }
    Ok(false)
}

/// `/diff`, `/rewind`, `/auto-compact`, `/compact`, and `/settings`.
async fn handle_maintenance_commands(
    rt: &mut ChatRuntime,
    query: &str,
    process_expanded: &mut bool,
) -> Result<bool, HarnessError> {
    if query.starts_with("/diff") {
        let arg = query.strip_prefix("/diff").unwrap().trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        handle_diff_command(rt.ui.as_ref(), &rt.agent, &rt.session_id, arg_opt).await?;
        rt.ui.draw_initial_box();
        return Ok(true);
    }
    if query.starts_with("/rewind") {
        let arg = query.strip_prefix("/rewind").unwrap().trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        handle_rewind_command(rt.ui.as_ref(), &rt.agent, &rt.session_id, arg_opt).await?;
        return Ok(true);
    }
    if query.starts_with("/auto-compact") {
        let arg = query.strip_prefix("/auto-compact").unwrap().trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        // Piped stdin has no composer, so there is no key channel to hand the setup box:
        // this path prints the settings and the two arguments it can act on.
        handle_auto_compact_command(rt.ui.as_ref(), &rt.agent, arg_opt, None).await?;
        return Ok(true);
    }
    if query.starts_with("/compact") {
        handle_compact_command(
            rt.ui.as_ref(),
            &rt.config,
            &rt.agent,
            &rt.current_provider,
            &rt.current_model,
        )
        .await?;
        return Ok(true);
    }
    if query.starts_with("/settings") {
        let arg = query.strip_prefix("/settings").unwrap().trim();
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        handle_settings_command(
            None,
            rt.ui.as_ref(),
            &mut rt.config,
            &rt.display_settings,
            process_expanded,
            arg_opt,
        )
        .await?;
        return Ok(true);
    }
    Ok(false)
}

/// `/new`, `/delete`, and `/usage`.
async fn handle_session_reset_commands(
    rt: &mut ChatRuntime,
    query: &str,
) -> Result<bool, HarnessError> {
    if query.starts_with("/new") {
        let arg = query.strip_prefix("/new").unwrap().trim();
        let (is_summarize, remaining_arg) = if arg.starts_with("-s ") || arg == "-s" {
            (true, arg.strip_prefix("-s").unwrap().trim())
        } else if arg.starts_with("--summarize ") || arg == "--summarize" {
            (true, arg.strip_prefix("--summarize").unwrap().trim())
        } else if arg.starts_with("--summary ") || arg == "--summary" {
            (true, arg.strip_prefix("--summary").unwrap().trim())
        } else {
            (false, arg)
        };
        let arg_opt = if remaining_arg.is_empty() {
            None
        } else {
            Some(remaining_arg)
        };
        if is_summarize {
            handle_summarize_and_new_command(
                rt.ui.as_ref(),
                &rt.store,
                &rt.config,
                &rt.agent,
                &mut rt.session_id,
                &rt.current_provider,
                &rt.current_model,
                &rt.todo_scope,
                arg_opt,
            )
            .await?;
        } else {
            handle_new_command(
                rt.ui.as_ref(),
                &rt.store,
                &rt.config,
                &rt.agent,
                &mut rt.session_id,
                &rt.current_provider,
                &rt.current_model,
                &rt.todo_scope,
                arg_opt,
            )
            .await?;
            // The new conversation starts with an empty list.
            rt.todo_scope.set_session(rt.session_id.as_str());
            todo::refresh_panel(rt.ui.as_ref(), &rt.todo_scope);
        }
        return Ok(true);
    }
    if query == "/delete" || query.starts_with("/delete ") {
        handle_delete_command(
            rt.ui.as_ref(),
            &rt.store,
            &rt.config,
            &rt.agent,
            &mut rt.session_id,
            &rt.current_provider,
            &rt.current_model,
        )
        .await?;
        return Ok(true);
    }
    if query == "/usage" || query.starts_with("/usage ") {
        handle_usage_command(
            rt.ui.as_ref(),
            &rt.config,
            &rt.agent,
            &rt.session_id,
            &rt.current_provider,
            &rt.current_model,
        )
        .await?;
        return Ok(true);
    }
    Ok(false)
}

/// `/goal [--max N] <objective>` in non-interactive chat.
async fn handle_goal_command_piped(
    rt: &mut ChatRuntime,
    query: &str,
    cancel_token: &CancellationToken,
) -> Result<bool, HarnessError> {
    let Some(arg) = query
        .strip_prefix("/goal")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    else {
        return Ok(false);
    };
    let raw = arg.trim();
    if raw.is_empty()
        || raw.eq_ignore_ascii_case("status")
        || raw.eq_ignore_ascii_case("stop")
        || raw.eq_ignore_ascii_case("cancel")
        || raw.eq_ignore_ascii_case("off")
    {
        println!("Usage: /goal [--max N] <objective>");
        return Ok(true);
    }
    if rt.plan_mode.load(std::sync::atomic::Ordering::SeqCst) {
        eprintln!(
            "{} Disable plan mode (/plan) before starting an autonomous /goal loop.",
            "✖".red().bold()
        );
        return Ok(true);
    }
    let (max_iterations, objective) =
        match harness_core::parse_goal_args(raw, rt.config.goal.max_iterations) {
            Ok(parsed) => parsed,
            Err(error) => {
                eprintln!("{} {}", "✖".red().bold(), error);
                return Ok(true);
            }
        };
    let mut goal = harness_core::GoalRunState::new(objective, max_iterations)?;
    loop {
        println!(
            "{} Goal iteration {}/{}",
            "↻".cyan().bold(),
            goal.iteration,
            goal.max_iterations
        );
        let prompt = goal.prompt_for_current_iteration()?;
        let _ = cancel_token;
        let outcome = run_remote_piped_turn(rt, prompt, "build").await;
        match outcome {
            Ok(outcome) => {
                rt.usage
                    .record_chat(
                        &rt.current_provider,
                        &rt.current_model,
                        Some(rt.session_id.as_str()),
                        &outcome,
                    )
                    .await;
                println!(
                    "\n{}\n{}\n",
                    LUNA_LABEL.bold().green(),
                    reply_for_display(&outcome.reply)
                );
                match harness_core::GoalRunState::evaluate_reply(&outcome.reply) {
                    harness_core::GoalVerdict::Complete(_) => {
                        println!(
                            "{} Goal achieved in {} iteration(s).",
                            "✔".green().bold(),
                            goal.iteration
                        );
                        break;
                    }
                    harness_core::GoalVerdict::Blocked(reason) => {
                        eprintln!(
                            "{} Goal blocked (iteration {}/{}): {}",
                            "✖".red().bold(),
                            goal.iteration,
                            goal.max_iterations,
                            reason
                        );
                        break;
                    }
                    harness_core::GoalVerdict::Continue => {
                        if !goal.advance() {
                            println!(
                                "{} Goal stopped after reaching max iterations ({}/{}).",
                                "⏸".yellow().bold(),
                                goal.iteration,
                                goal.max_iterations
                            );
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                eprintln!("\n{} Error: {}\n", "✖".red().bold(), error);
                break;
            }
        }
    }
    Ok(true)
}

/// Run one piped turn on the daemon and collect its outcome. Piped mode is
/// strictly sequential, so the receiver can be borrowed in place for the
/// wait and left installed afterwards — no placeholder swap, no event loss.
async fn run_remote_piped_turn(
    rt: &mut ChatRuntime,
    prompt: String,
    mode: &str,
) -> Result<harness_core::TurnOutcome, HarnessError> {
    let Some(bridge) = rt.web_bridge.clone() else {
        return Err(HarnessError::ConfigurationError(
            "luna web daemon is not connected - restart Luna (chat requires the daemon)".into(),
        ));
    };
    let Some(rx) = rt.remote_event_rx.as_mut() else {
        return Err(HarnessError::ConfigurationError(
            "luna web event stream is unavailable".into(),
        ));
    };
    super::turn::run_remote_turn_owned(
        &bridge,
        &rt.session_id.clone(),
        prompt,
        Vec::new(),
        mode,
        rx,
        None,
    )
    .await
}

/// Switch the piped session onto its saved preset's planner model, as the TUI and the inline
/// REPL do on resume.
async fn restore_saved_orchestrator(rt: &mut ChatRuntime) {
    use crate::commands::chat::tui::actions::orchestrator::{
        build_orchestrator_prompt_block, load_session_orchestrator, phase_spec,
        switch_agent_phase_env, Phase,
    };
    let Some(name) = load_session_orchestrator(&rt.config, &rt.session_id) else {
        return;
    };
    let Some(orch) = rt.config.orchestrators.get(&name).cloned() else {
        return;
    };
    let spec = phase_spec(&orch, Phase::Planner, 0);
    let block = build_orchestrator_prompt_block(&name, &orch);
    let effort = None;
    let env = super::interactive::state::Env::new(rt);
    match switch_agent_phase_env(&env, &spec, effort, block, Phase::Planner).await {
        Ok(switched) => {
            rt.current_provider = switched.provider;
            rt.current_model = switched.model;
        }
        Err(error) => {
            eprintln!(
                "{} Saved orchestrator '{name}' could not be restored: {error}",
                "✖".red().bold()
            );
        }
    }
}

/// Switch the piped session to the phase a hand-off targets; returns the model now in charge.
async fn switch_piped_phase(
    rt: &mut ChatRuntime,
    target: &harness_core::TurnHandoff,
) -> Result<String, HarnessError> {
    use crate::commands::chat::tui::actions::orchestrator::{
        build_handoff_block, load_session_orchestrator, phase_spec, switch_agent_phase_env, Phase,
    };
    let Some(name) = load_session_orchestrator(&rt.config, &rt.session_id) else {
        return Err(HarnessError::ConfigurationError(
            "no active orchestrator preset for this session".to_string(),
        ));
    };
    let Some(orch) = rt.config.orchestrators.get(&name).cloned() else {
        return Err(HarnessError::ConfigurationError(format!(
            "preset '{name}' is no longer in the config"
        )));
    };
    let phase: Phase = target.clone().into();
    let spec = phase_spec(&orch, phase, 0);
    let block = build_handoff_block(&name, &orch, target);
    let effort = None;
    let env = super::interactive::state::Env::new(rt);
    let switched = switch_agent_phase_env(&env, &spec, effort, block, phase).await?;
    rt.current_provider = switched.provider;
    rt.current_model = switched.model.clone();
    Ok(switched.model)
}

/// Expand a skill invocation, reject unknown commands, and run one agent turn.
async fn run_piped_turn(
    rt: &mut ChatRuntime,
    query: String,
    cancel_token: &CancellationToken,
) -> Result<(), HarnessError> {
    // A skill invocation is a prompt, not a command: expand it here and let the normal
    // turn path below run it, exactly as if the user had typed the instructions. With
    // `/skills off` skill names are no longer commands.
    let skills: &[harness_plugins::Skill] =
        rt.skills_arc.as_deref().map(Vec::as_slice).unwrap_or(&[]);
    let skill_prompt = if rt.feature_toggles.enabled(Feature::Skills) {
        crate::commands::skills::invocation_prompt(&query, skills)
    } else {
        None
    };
    let query = skill_prompt.as_deref().unwrap_or(&query);
    // `/continue` wakes the agent on the stored transcript — nothing new is
    // sent as a user prompt. Handled before the unknown-command check so the
    // word is a command here too, not chat text.
    if query.eq_ignore_ascii_case("/continue") {
        match run_remote_piped_turn(rt, String::new(), "continue").await {
            Ok(outcome) => {
                rt.usage
                    .record_chat(
                        &rt.current_provider,
                        &rt.current_model,
                        Some(rt.session_id.as_str()),
                        &outcome,
                    )
                    .await;
                println!(
                    "\n{}\n{}\n",
                    LUNA_LABEL.bold().green(),
                    reply_for_display(&outcome.reply)
                );
            }
            Err(e) => {
                eprintln!("\n{} Error: {}\n", "✖".red().bold(), e);
            }
        }
        return Ok(());
    }
    // An absolute path is input, not a command: `/home/me/notes.txt` goes to the agent.
    if query.starts_with('/') && !looks_like_path(query) {
        eprintln!(
            "{} Unrecognized command '{}'. Type /help for available commands.",
            "✖".red().bold(),
            query
        );
        return Ok(());
    }
    let mut prompt = query.to_string();
    let mut handoff_streak: u32 = 0;
    loop {
        let _ = cancel_token;
        let res = run_remote_piped_turn(rt, prompt.clone(), "build").await;
        match res {
            Ok(outcome) => {
                rt.usage
                    .record_chat(
                        &rt.current_provider,
                        &rt.current_model,
                        Some(rt.session_id.as_str()),
                        &outcome,
                    )
                    .await;
                let handoff = outcome.handoff.clone();
                if handoff.is_none() {
                    println!(
                        "\n{}\n{}\n",
                        LUNA_LABEL.bold().green(),
                        reply_for_display(&outcome.reply)
                    );
                    break;
                }
                let target = handoff.expect("checked above");
                if handoff_streak
                    >= crate::commands::chat::tui::actions::orchestrator::MAX_HANDOFFS_PER_TURN
                {
                    eprintln!(
                        "{} Hand-off limit reached ({} in one turn); the chain was stopped.",
                        "✖".red().bold(),
                        crate::commands::chat::tui::actions::orchestrator::MAX_HANDOFFS_PER_TURN
                    );
                    break;
                }
                match switch_piped_phase(rt, &target).await {
                    Ok(model) => {
                        handoff_streak += 1;
                        println!("{} Hand-off: next model ({model})", "↪".cyan().bold());
                        prompt =
                            crate::commands::chat::tui::actions::orchestrator::HANDOFF_CONTINUE_PROMPT
                                .to_string();
                    }
                    Err(error) => {
                        eprintln!("{} Hand-off failed: {error}", "✖".red().bold());
                        break;
                    }
                }
            }
            Err(e) => {
                eprintln!("\n{} Error: {}\n", "✖".red().bold(), e);
                break;
            }
        }
    }
    Ok(())
}
