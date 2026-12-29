//! `luna gateway`: Connect Luna to external chat platforms (Telegram, Discord, WhatsApp).
//!
//! Bridges inbound messages from messaging platforms to Luna agent turns and routes replies back.
//! Manages persistent session per channel/user conversation.

pub mod adapter;
pub mod discord;
pub(crate) mod outbound;
pub mod telegram;
#[cfg(test)]
mod tests;
pub mod whatsapp;

use colored::Colorize;
use harness_core::approval::{AllowAll, ApprovalMode, Approver};
use harness_core::{
    approval, Agent, AgentConfig, Config, DefaultToolRegistry, HarnessError, PermissionEngine,
    SessionBinding, ToolRegistry,
};
use harness_memory::{
    build_memory_engine, ForgetMemoryTool, MemorySearchTool, SaveMemoryTool, UpdateMemoryTool,
};
use harness_notes::{
    DeleteNoteTool, FileNotesEngine, ListNotesTool, ReadNoteTool, SaveNoteTool, SearchNotesTool,
    UpdateNoteTool,
};
use harness_providers::{CredentialManager, GenericProviderClient, ModelDiscovery};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use super::approval::approval_settings;

/// The delay after `previous` consecutive poll failures: 1s, then double, capped at a minute.
///
/// A minute is the ceiling because an adapter that has been down for longer than that is one the
/// operator needs to be reading about in the log rather than waiting to come back on its own.
fn poll_backoff(previous: std::time::Duration) -> std::time::Duration {
    const FIRST: std::time::Duration = std::time::Duration::from_secs(1);
    const MAX: std::time::Duration = std::time::Duration::from_secs(60);
    if previous.is_zero() {
        FIRST
    } else {
        (previous * 2).min(MAX)
    }
}
use super::chat::ChatAgent;
use super::sessions::open_store;
use adapter::PlatformAdapter;
use discord::DiscordAdapter;
use telegram::TelegramAdapter;
use whatsapp::WhatsAppAdapter;

/// CLI options for `luna gateway`.
#[derive(Debug, Clone)]
pub struct GatewayOptions {
    /// Platform to run: "telegram", "discord", "whatsapp", or "all".
    pub platform: Option<String>,
    /// Approve mutating tool calls without asking.
    pub yes: bool,
    /// Custom port for webhook servers (e.g. WhatsApp).
    pub port: Option<u16>,
}

fn headless_approver(config: &Config, yes: bool) -> Arc<dyn Approver> {
    if yes || config.tools.approval == ApprovalMode::Allow {
        Arc::new(AllowAll)
    } else {
        Arc::new(approval::DenyAll)
    }
}

pub async fn run_gateway(
    config: Config,
    cred_manager: Arc<CredentialManager>,
    discovery: Arc<ModelDiscovery>,
    options: GatewayOptions,
) -> Result<(), HarnessError> {
    let store = Arc::new(open_store(&config)?);
    let provider_id = config.model.provider.clone();
    let model_id = config.model.default.clone();

    if provider_id.is_empty() {
        return Err(HarnessError::ConfigurationError(
            "No LLM provider configured. Run 'luna auth' or pass a provider in config.".to_string(),
        ));
    }

    let provider = Arc::new(GenericProviderClient::new(
        provider_id.clone(),
        model_id.clone(),
        cred_manager.clone(),
        discovery.clone(),
        config.providers.get(&provider_id),
    )?);

    let memory = build_memory_engine(&config)?;
    let notes = Arc::new(FileNotesEngine::new(
        config.paths.notes_dir.clone(),
        Some(config.paths.notes_db.clone()),
    )?);

    // Build platform adapters
    let requested_platform =
        options
            .platform
            .as_deref()
            .unwrap_or(if config.gateway.platform.is_empty() {
                "all"
            } else {
                &config.gateway.platform
            });

    let mut adapters: Vec<Arc<tokio::sync::Mutex<Box<dyn PlatformAdapter>>>> = Vec::new();
    let mut adapter_names: Vec<&'static str> = Vec::new();

    // 1. Telegram
    let telegram_token = std::env::var("TELEGRAM_BOT_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .or_else(|| {
            if !config.gateway.telegram_bot_token.is_empty() {
                Some(config.gateway.telegram_bot_token.clone())
            } else {
                None
            }
        });

    if requested_platform == "telegram" || requested_platform == "all" {
        if let Some(token) = telegram_token {
            let allowed = if !config.gateway.telegram_allowed_users.is_empty() {
                config.gateway.telegram_allowed_users.clone()
            } else if let Ok(val) = std::env::var("TELEGRAM_ALLOWED_USERS") {
                val.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                Vec::new()
            };
            if allowed.is_empty() {
                return Err(HarnessError::ConfigurationError(
                    "Telegram gateway refused to start: no allowed users configured (set gateway.telegram_allowed_users or TELEGRAM_ALLOWED_USERS); an empty allowlist would let anyone drive the agent".to_string(),
                ));
            }
            adapters.push(Arc::new(tokio::sync::Mutex::new(
                Box::new(TelegramAdapter::new(token, allowed)) as Box<dyn PlatformAdapter>,
            )));
            adapter_names.push("telegram");
            info!("Telegram platform adapter enabled");
        }
    }

    // 2. Discord
    let discord_token = std::env::var("DISCORD_BOT_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .or_else(|| {
            if !config.gateway.discord_bot_token.is_empty() {
                Some(config.gateway.discord_bot_token.clone())
            } else {
                None
            }
        });
    let discord_channel = std::env::var("DISCORD_CHANNEL_ID")
        .ok()
        .filter(|c| !c.is_empty())
        .or_else(|| {
            if !config.gateway.discord_channel_id.is_empty() {
                Some(config.gateway.discord_channel_id.clone())
            } else {
                None
            }
        });

    if requested_platform == "discord" || requested_platform == "all" {
        if let Some(token) = discord_token {
            let channel = discord_channel.unwrap_or_default();
            let allowed = if !config.gateway.discord_allowed_users.is_empty() {
                config.gateway.discord_allowed_users.clone()
            } else if let Ok(val) = std::env::var("DISCORD_ALLOWED_USERS") {
                val.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                Vec::new()
            };
            // The cursor lives beside the session database: it is runtime state, and it has to
            // outlive the process for a restart to resume rather than skip.
            let cursor = config.paths.sessions_db.parent().map(|dir| {
                let channel = if channel.is_empty() {
                    "default"
                } else {
                    channel.as_str()
                };
                dir.join(format!("gateway-discord-{channel}.cursor"))
            });
            if allowed.is_empty() {
                return Err(HarnessError::ConfigurationError(
                    "Discord gateway refused to start: no allowed users configured (set gateway.discord_allowed_users or DISCORD_ALLOWED_USERS); an empty allowlist would let anyone drive the agent".to_string(),
                ));
            }
            adapters.push(Arc::new(tokio::sync::Mutex::new(
                Box::new(DiscordAdapter::new(token, channel, allowed, cursor))
                    as Box<dyn PlatformAdapter>,
            )));
            adapter_names.push("discord");
            info!("Discord platform adapter enabled");
        }
    }

    // 3. WhatsApp Cloud
    let wa_token = std::env::var("WHATSAPP_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .or_else(|| {
            if !config.gateway.whatsapp_token.is_empty() {
                Some(config.gateway.whatsapp_token.clone())
            } else {
                None
            }
        });
    let wa_phone = std::env::var("WHATSAPP_PHONE_NUMBER_ID")
        .ok()
        .filter(|p| !p.is_empty())
        .or_else(|| {
            if !config.gateway.whatsapp_phone_number_id.is_empty() {
                Some(config.gateway.whatsapp_phone_number_id.clone())
            } else {
                None
            }
        });
    let wa_verify = std::env::var("WHATSAPP_VERIFY_TOKEN")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            if !config.gateway.whatsapp_verify_token.is_empty() {
                Some(config.gateway.whatsapp_verify_token.clone())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "luna-verify".to_string());

    let wa_secret = {
        let name = if config.gateway.whatsapp_app_secret_env.is_empty() {
            "WHATSAPP_APP_SECRET".to_string()
        } else {
            config.gateway.whatsapp_app_secret_env.clone()
        };
        std::env::var(&name)
            .ok()
            .filter(|secret| !secret.is_empty())
            .map(|secret| (name, secret))
    };

    let port = options.port.unwrap_or(config.gateway.port);

    if requested_platform == "whatsapp" || requested_platform == "all" {
        if let (Some(token), Some(phone)) = (wa_token, wa_phone) {
            // Fail closed. The webhook is a listening socket whose contents become prompts to an
            // agent holding tools, and Meta signs every delivery with the app secret; without the
            // secret there is no way to tell Meta's delivery from anyone else's, so the adapter is
            // not started at all rather than started accepting them.
            let Some((name, secret)) = wa_secret else {
                return Err(HarnessError::ConfigurationError(format!(
                    "WhatsApp needs the Meta app secret to verify webhook signatures: set the {} \
                     environment variable (the app secret from the Meta dashboard, not the verify \
                     token). An unsigned webhook runs whatever reaches its port as a prompt.",
                    if config.gateway.whatsapp_app_secret_env.is_empty() {
                        "WHATSAPP_APP_SECRET".to_string()
                    } else {
                        config.gateway.whatsapp_app_secret_env.clone()
                    }
                )));
            };
            let wa_allowed: Vec<String> = if !config.gateway.whatsapp_allowed_users.is_empty() {
                config.gateway.whatsapp_allowed_users.clone()
            } else if let Ok(val) = std::env::var("WHATSAPP_ALLOWED_USERS") {
                val.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                Vec::new()
            };
            if wa_allowed.is_empty() {
                return Err(HarnessError::ConfigurationError(
                    "WhatsApp gateway refused to start: no allowed senders configured (set gateway.whatsapp_allowed_users or WHATSAPP_ALLOWED_USERS); the webhook signature only proves Meta sent it, not who".to_string(),
                ));
            }
            let wa =
                WhatsAppAdapter::new(token, phone, wa_verify, secret, port, wa_allowed).await?;
            adapters.push(Arc::new(tokio::sync::Mutex::new(
                Box::new(wa) as Box<dyn PlatformAdapter>
            )));
            adapter_names.push("whatsapp");
            info!("WhatsApp Cloud platform adapter enabled on port {port} (signed with ${name})");
        }
    }

    if adapters.is_empty() {
        eprintln!(
            "{}",
            "No messaging platforms could be started. Configure bot tokens via `luna config` or env vars:".yellow()
        );
        eprintln!("  Telegram: TELEGRAM_BOT_TOKEN or `luna config set gateway.telegram_bot_token <token>`");
        eprintln!("  Discord:  DISCORD_BOT_TOKEN, DISCORD_CHANNEL_ID");
        eprintln!("  WhatsApp: WHATSAPP_TOKEN, WHATSAPP_PHONE_NUMBER_ID");
        return Err(HarnessError::ConfigurationError(
            "no active gateway platforms configured".to_string(),
        ));
    }

    println!("{}", "🌙 Luna Messaging Gateway active".green().bold());
    println!("Platforms: {}", adapter_names.to_vec().join(", ").cyan());
    println!("Model:     {} / {}", provider_id.cyan(), model_id.cyan());
    println!("Listening for messages... Press Ctrl+C to stop.\n");

    /// Base cadence for adapter polling: fast enough for a snappy chat reply, slow enough to
    /// stay far under the platform rate limits (per-platform backoff widens it on failure).
    const POLL_INTERVAL_MS: u64 = 500;
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(POLL_INTERVAL_MS));

    // A poll that keeps failing is retried on a widening delay. Without it an adapter that is being
    // rate limited is asked again every 500 ms — which is how it stays rate limited — and a token
    // that has been revoked is retried forever at the same rate with one warning each time. The
    // delay resets on the first answer, because that is what a recovered connection looks like.
    let mut backoff: Vec<std::time::Duration> = vec![std::time::Duration::ZERO; adapters.len()];
    let mut next_poll: Vec<tokio::time::Instant> =
        vec![tokio::time::Instant::now(); adapters.len()];

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\n{}", "Shutting down gateway...".yellow());
                break;
            }
            _ = interval.tick() => {
                for (index, adapter) in adapters.iter().enumerate() {
                    if tokio::time::Instant::now() < next_poll[index] {
                        continue;
                    }
                    // Poll under the lock, then release it: a long agent turn below runs in its
                    // own task (finding: one turn must not block other platforms or Ctrl+C),
                    // so the poll/select loop stays free to watch for shutdown.
                    let messages = {
                        let mut guard = adapter.lock().await;
                        match guard.poll_messages().await {
                        Ok(msgs) => {
                            backoff[index] = std::time::Duration::ZERO;
                            msgs
                        }
                        Err(e) => {
                            backoff[index] = poll_backoff(backoff[index]);
                            next_poll[index] = tokio::time::Instant::now() + backoff[index];
                            warn!(
                                "Adapter {} poll error ({}); retrying in {}s",
                                guard.name(),
                                e,
                                backoff[index].as_secs()
                            );
                            continue;
                        }
                        }
                    };

                    for msg in messages {
                        let adapter_c = adapter.clone();
                        let adapter_name = adapter_names[index];
                        let config_c = config.clone();
                        let provider_c = provider.clone();
                        let memory_c = memory.clone();
                        let notes_c = notes.clone();
                        let store_c = store.clone();
                        let provider_id_c = provider_id.clone();
                        let model_id_c = model_id.clone();
                        let options_yes = options.yes;
                        tokio::spawn(async move {
                        let session_id = format!("gateway-{}-{}", msg.platform, msg.chat_id.replace(':', "-"));

                        // Build agent for this turn
                        let registry = Arc::new(DefaultToolRegistry::new());
                        // A failed registration silently removes a tool from the gateway turn's
                        // toolset, so every failure gets a log line.
                        macro_rules! register_logged {
                            ($name:expr, $tool:expr) => {
                                if let Err(error) = registry.register($tool).await {
                                    tracing::warn!(
                                        "gateway: tool registration failed for {}: {error}",
                                        $name
                                    );
                                }
                            };
                        }
                        if !config_c.memory.mode.is_background() {
                            register_logged!("save_memory", Arc::new(SaveMemoryTool::new(memory_c.clone())));
                            register_logged!("update_memory", Arc::new(UpdateMemoryTool::new(memory_c.clone())));
                            register_logged!("forget_memory", Arc::new(ForgetMemoryTool::new(memory_c.clone())));
                            register_logged!("save_note", Arc::new(SaveNoteTool::new(notes_c.clone())));
                            register_logged!("update_note", Arc::new(UpdateNoteTool::new(notes_c.clone())));
                            register_logged!("delete_note", Arc::new(DeleteNoteTool::new(notes_c.clone())));
                        }
                        register_logged!("search_notes", Arc::new(SearchNotesTool::new(notes_c.clone())));
                        register_logged!("list_notes", Arc::new(ListNotesTool::new(notes_c.clone())));
                        register_logged!("read_note", Arc::new(ReadNoteTool::new(notes_c.clone())));
                        register_logged!("memory_search", Arc::new(MemorySearchTool::new(memory_c.clone()).with_notes(notes_c.clone())));

                        let reg_dyn: Arc<dyn ToolRegistry> = registry.clone();
                        let bg_queue = Arc::new(
                            harness_core::tasks::BackgroundTaskQueue::new(config_c.paths.jobs_dir.clone())
                                .with_network_policy(config_c.tools.network)
                                .with_command_bans(registry.command_bans()),
                        );
                        let todo_scope = harness_core::tools::TodoScope::new(config_c.paths.todos_dir.clone(), &session_id);
                        let _ = harness_core::tools::register_core_tools_shared_queue(
                            &reg_dyn,
                            &config_c,
                            harness_core::tools::ReadCache::new(),
                            None,
                            None,
                            bg_queue,
                            todo_scope.clone(),
                        ).await;

                        let checkpoints = Arc::new(harness_core::CheckpointController::new(
                            config_c.paths.checkpoints_dir.clone(),
                            config_c.paths.workspace_root.clone(),
                            &config_c.checkpoints,
                        ));

                        let permissions = PermissionEngine::validate(config_c.tools.permissions.clone()).unwrap_or_default();
                        let approver = headless_approver(&config_c, options_yes || config_c.gateway.allow_mutating_tools);

                        let mut agent_cfg = AgentConfig {
                            require_hitl_for_mutation: config_c.agent.require_hitl_for_mutation,
                            ..AgentConfig::default()
                        };
                        agent_cfg.system_prompt_prefix = config_c.agent.system_prompt_prefix.clone();
                        agent_cfg.profile_persona = config_c.agent.profile_persona.clone();
                        agent_cfg.profile_behavior = config_c.agent.profile_behavior.clone();
                        agent_cfg.workspace_root = Some(config_c.paths.workspace_root.clone());
                        agent_cfg.memory_mode = config_c.memory.mode;
                        agent_cfg.memory_cards_per_turn = config_c.memory.cards_per_turn;
                        agent_cfg.memory_enabled = config_c.memory_effective_enabled();
                        agent_cfg.notes_enabled = config_c.notes_effective_enabled();
                        agent_cfg.skills_enabled = config_c.skills_effective_enabled();
                        agent_cfg.mcp_enabled = config_c.mcp_effective_enabled();
                        agent_cfg.context_window = Some(
                            crate::commands::context_window::context_window_for(
                                &config_c,
                                &provider_id_c,
                                &model_id_c,
                            ) as usize,
                        );

                        let hooks = match harness_core::HookRunner::load(
                            &config_c.paths.workspace_root,
                            &config_c.hooks,
                        ) {
                            Ok(h) => Arc::new(h),
                            Err(e) => {
                                error!("Gateway hook load error for session {session_id}: {e}");
                                return;
                            }
                        };

                        let agent: ChatAgent = Agent::new(
                            provider_c.clone(),
                            memory_c.clone(),
                            notes_c.clone(),
                            registry,
                            agent_cfg,
                        )
                        .with_todo_scope(todo_scope)
                        .with_permissions(permissions)
                        .with_hooks(hooks)
                        .with_checkpoints(checkpoints)
                        .with_approval(approver, approval_settings(&config_c))
                        .with_session(SessionBinding {
                            store: store_c.clone(),
                            session_id: session_id.clone(),
                            resume_max_messages: config_c.session.resume_max_messages,
                        });

                        println!(
                            "[{}] Inbound from {} (chat: {}): {}",
                            adapter_name.cyan(),
                            msg.sender_name.as_deref().unwrap_or(&msg.sender_id),
                            msg.chat_id,
                            msg.text
                        );

                        let outcome = agent.run_turn(&msg.text, CancellationToken::new()).await;
                        match outcome {
                            Ok(res) => {
                                println!(
                                    "[{}] Reply to {}: {}",
                                    adapter_name.cyan(),
                                    msg.chat_id,
                                    res.reply.lines().next().unwrap_or("")
                                );
                                if let Err(e) = { let guard = adapter_c.lock().await; guard.send_message(&msg.chat_id, &res.reply).await } {
                                    error!("Failed to send reply to {}: {e}", msg.chat_id);
                                }
                            }
                            Err(e) => {
                                error!("Agent turn error for session {session_id}: {e}");
                                let _ = { let guard = adapter_c.lock().await; guard.send_message(&msg.chat_id, "I encountered an error processing your request.").await };
                            }
                        }
                        });
                    }
                }
            }
        }
    }

    Ok(())
}
