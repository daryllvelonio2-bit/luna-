//! `luna mcp list` / `tools` / `resources` / `prompts`: report the MCP surface the current config produces.
//!
//! `list` reads the config only — it never spawns a process or opens a socket, so it is safe to run anywhere.
//! `tools`, `resources`, and `prompts` connect to each enabled server (stdio, Streamable HTTP, or SSE)
//! and print what the server advertises.

use clap::Subcommand;
use colored::Colorize;
use futures_util::StreamExt as _;
use serde_json::json;

use harness_core::config::McpTransportKind;
use harness_core::{Config, HarnessError};
use harness_mcp::connect_mcp_server;

/// How many MCP servers `luna mcp` probes concurrently.
const MAX_CONCURRENT_MCP_STARTS: usize = 4;

#[derive(Subcommand, Debug)]
pub enum McpCommand {
    /// List configured MCP servers from the `mcp.servers` block
    List {
        /// One JSON object on stdout instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Connect to each enabled server and list the tools it advertises
    Tools {
        /// One JSON object on stdout instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Connect to each enabled server and list the resources it advertises
    Resources {
        /// One JSON object on stdout instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Connect to each enabled server and list the prompt templates it advertises
    Prompts {
        /// One JSON object on stdout instead of a table
        #[arg(long)]
        json: bool,
    },
}

/// `luna mcp`: report what MCP surface the current config produces.
pub async fn handle_mcp_command(cmd: McpCommand, config: &Config) -> Result<(), HarnessError> {
    match cmd {
        McpCommand::List { json } => {
            list_servers(config, json);
            Ok(())
        }
        McpCommand::Tools { json } => list_tools(config, json).await,
        McpCommand::Resources { json } => list_resources(config, json).await,
        McpCommand::Prompts { json } => list_prompts(config, json).await,
    }
}

fn server_target_label(server: &harness_core::config::McpServerConfig) -> String {
    match server.transport {
        McpTransportKind::Stdio => {
            let mut command = server.command.clone();
            if !server.args.is_empty() {
                command.push(' ');
                command.push_str(&server.args.join(" "));
            }
            command
        }
        McpTransportKind::StreamableHttp | McpTransportKind::Sse => {
            server.url.clone().unwrap_or_default()
        }
    }
}

/// The configured servers formatted as human-readable text. No process is spawned.
pub fn format_mcp_servers(config: &Config) -> String {
    let mcp = &config.mcp;

    if mcp.servers.is_empty() {
        return "no MCP servers configured — add an `mcp.servers` block to the config to enable them".to_string();
    }

    let mut out = String::new();
    if !mcp.enabled {
        out.push_str(&format!(
            "{}\n",
            "mcp.enabled = false — no server is started until it is set to true".yellow()
        ));
    }

    out.push_str(&format!(
        "{:<16} {:<16} {:<8} {:<8} TARGET\n",
        "NAME", "TRANSPORT", "ENABLED", "TOOLS"
    ));
    for server in &mcp.servers {
        let tools = if server.tools.is_empty() {
            "all".to_string()
        } else {
            server.tools.len().to_string()
        };
        out.push_str(&format!(
            "{:<16} {:<16} {:<8} {:<8} {}\n",
            server.name,
            server.transport.as_str(),
            if server.enabled { "yes" } else { "no" },
            tools,
            server_target_label(server)
        ));
    }
    out.push_str(&format!(
        "\nUse {} to query live tools from enabled servers.",
        "/mcp tools".cyan()
    ));
    out
}

fn list_servers(config: &Config, json_out: bool) {
    let mcp = &config.mcp;

    if json_out {
        let servers: Vec<_> = mcp
            .servers
            .iter()
            .map(|server| {
                json!({
                    "name": server.name,
                    "transport": server.transport.as_str(),
                    "command": server.command,
                    "args": server.args,
                    "url": server.url,
                    "oauth": server.oauth.is_some(),
                    "enabled": server.enabled,
                    "tools": server.tools,
                    "resources": server.resources,
                    "prompts": server.prompts,
                })
            })
            .collect();
        let value = json!({
            "enabled": mcp.enabled,
            "startup_timeout_secs": mcp.startup_timeout_secs,
            "call_timeout_secs": mcp.call_timeout_secs,
            "servers": servers,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
        );
        return;
    }

    println!("{}", format_mcp_servers(config));
}

/// The live tool list formatted as human-readable text.
pub async fn format_mcp_tools(config: &Config) -> String {
    if config.mcp.servers.is_empty() {
        return "no MCP servers configured — add an `mcp.servers` block to the config to enable them".to_string();
    }

    let report = query_tools(config).await;
    if report.is_empty() {
        return "no enabled MCP servers to query (all entries have `enabled: false`)".to_string();
    }

    let mut out = String::new();
    if !config.mcp.enabled {
        out.push_str(&format!(
            "{}\n",
            "mcp.enabled = false — no server is started until it is set to true".yellow()
        ));
    }

    for (name, outcome) in &report {
        match outcome {
            Ok(tools) if tools.is_empty() => {
                out.push_str(&format!(
                    "{} {}: no tools advertised\n",
                    "•".dimmed(),
                    name.cyan()
                ));
            }
            Ok(tools) => {
                out.push_str(&format!(
                    "{} {} — {} tool(s):\n",
                    "•".dimmed(),
                    name.cyan().bold(),
                    tools.len()
                ));
                for tool in tools {
                    out.push_str(&format!("    {}\n", tool));
                }
            }
            Err(error) => {
                out.push_str(&format!(
                    "{} {}: {}\n",
                    "✖".red().bold(),
                    name.cyan(),
                    error
                ));
            }
        }
    }
    out
}

async fn query_tools(config: &Config) -> Vec<(String, Result<Vec<String>, String>)> {
    let mcp = config.mcp.clone();
    futures_util::stream::iter(mcp.servers.into_iter().filter(|server| server.enabled))
        .map(|server| {
            let settings = config.mcp.clone();
            async move {
                let outcome = match connect_mcp_server(&server, &settings).await {
                    Ok(client) => {
                        let res = client.list_tools().await.map(|tools| {
                            let allowed: std::collections::HashSet<&str> =
                                server.tools.iter().map(|s| s.as_str()).collect();
                            tools
                                .into_iter()
                                .filter(|t| allowed.is_empty() || allowed.contains(t.name.as_str()))
                                .map(|t| format!("mcp__{}__{}", server.name, t.name))
                                .collect::<Vec<_>>()
                        });
                        client.close().await;
                        res
                    }
                    Err(e) => Err(e),
                };
                (server.name, outcome.map_err(|e| e.to_string()))
            }
        })
        .buffered(MAX_CONCURRENT_MCP_STARTS)
        .collect()
        .await
}

async fn list_tools(config: &Config, json_out: bool) -> Result<(), HarnessError> {
    if json_out {
        let report = query_tools(config).await;
        let servers: Vec<_> = report
            .iter()
            .map(|(name, outcome)| match outcome {
                Ok(tools) => json!({ "name": name, "tools": tools }),
                Err(error) => json!({ "name": name, "error": error }),
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "servers": servers }))
                .unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }

    println!("{}", format_mcp_tools(config).await);
    Ok(())
}

async fn list_resources(config: &Config, json_out: bool) -> Result<(), HarnessError> {
    let mcp = config.mcp.clone();
    let report: Vec<(String, Result<Vec<harness_mcp::McpResourceInfo>, String>)> =
        futures_util::stream::iter(mcp.servers.into_iter().filter(|s| s.enabled))
            .map(|server| {
                let settings = config.mcp.clone();
                async move {
                    let outcome = match connect_mcp_server(&server, &settings).await {
                        Ok(client) => {
                            let caps = client.capabilities().await;
                            let res = if caps.supports_resources() {
                                client.list_resources().await
                            } else {
                                Ok(Vec::new())
                            };
                            client.close().await;
                            res
                        }
                        Err(e) => Err(e),
                    };
                    (server.name, outcome.map_err(|e| e.to_string()))
                }
            })
            .buffered(MAX_CONCURRENT_MCP_STARTS)
            .collect()
            .await;

    if json_out {
        let servers: Vec<_> = report
            .iter()
            .map(|(name, outcome)| match outcome {
                Ok(resources) => json!({ "name": name, "resources": resources }),
                Err(error) => json!({ "name": name, "error": error }),
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "servers": servers }))
                .unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }

    for (name, outcome) in &report {
        match outcome {
            Ok(resources) if resources.is_empty() => {
                println!("{} {}: no resources advertised", "•".dimmed(), name.cyan());
            }
            Ok(resources) => {
                println!(
                    "{} {} — {} resource(s):",
                    "•".dimmed(),
                    name.cyan().bold(),
                    resources.len()
                );
                for res in resources {
                    println!("    {} ({})", res.uri, res.name);
                }
            }
            Err(error) => {
                println!("{} {}: {}", "✖".red().bold(), name.cyan(), error);
            }
        }
    }
    Ok(())
}

async fn list_prompts(config: &Config, json_out: bool) -> Result<(), HarnessError> {
    let mcp = config.mcp.clone();
    let report: Vec<(String, Result<Vec<harness_mcp::McpPromptInfo>, String>)> =
        futures_util::stream::iter(mcp.servers.into_iter().filter(|s| s.enabled))
            .map(|server| {
                let settings = config.mcp.clone();
                async move {
                    let outcome = match connect_mcp_server(&server, &settings).await {
                        Ok(client) => {
                            let caps = client.capabilities().await;
                            let res = if caps.supports_prompts() {
                                client.list_prompts().await
                            } else {
                                Ok(Vec::new())
                            };
                            client.close().await;
                            res
                        }
                        Err(e) => Err(e),
                    };
                    (server.name, outcome.map_err(|e| e.to_string()))
                }
            })
            .buffered(MAX_CONCURRENT_MCP_STARTS)
            .collect()
            .await;

    if json_out {
        let servers: Vec<_> = report
            .iter()
            .map(|(name, outcome)| match outcome {
                Ok(prompts) => json!({ "name": name, "prompts": prompts }),
                Err(error) => json!({ "name": name, "error": error }),
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "servers": servers }))
                .unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }

    for (name, outcome) in &report {
        match outcome {
            Ok(prompts) if prompts.is_empty() => {
                println!("{} {}: no prompts advertised", "•".dimmed(), name.cyan());
            }
            Ok(prompts) => {
                println!(
                    "{} {} — {} prompt(s):",
                    "•".dimmed(),
                    name.cyan().bold(),
                    prompts.len()
                );
                for prompt in prompts {
                    println!(
                        "    {} — {}",
                        prompt.name,
                        prompt.description.as_deref().unwrap_or("")
                    );
                }
            }
            Err(error) => {
                println!("{} {}: {}", "✖".red().bold(), name.cyan(), error);
            }
        }
    }
    Ok(())
}
