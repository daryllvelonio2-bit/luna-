//! Declarative registry of navigation groups, sections, and row definitions
//! for the full-screen TUI Settings screen.

use std::collections::HashSet;

use harness_core::{MemoryMode, ThemeMode, ThemeVariant};
use harness_providers::{HeadlessDriver, RotationStrategy};

use super::{
    cli_icon, GithubStatusBadge, PreviewCardOption, PreviewStyleKind, SettingsAction,
    SettingsCardDef, SettingsPageDef, SettingsRowDef, SettingsRowKind, SettingsSection,
    SettingsSnapshot,
};

/// Ordered groups rendered in the left navigation rail (blank line between groups).
pub(crate) const NAV_GROUPS: &[&[SettingsSection]] = &[
    &[
        SettingsSection::Preferences,
        SettingsSection::Appearance,
        SettingsSection::Shortcuts,
    ],
    &[
        SettingsSection::Providers,
        SettingsSection::Models,
        SettingsSection::Extensions,
        SettingsSection::Memory,
        SettingsSection::Voice,
    ],
    &[SettingsSection::Socials, SettingsSection::Permissions],
    &[SettingsSection::About],
];

const POPULAR_API_PROVIDERS: &[(&str, &str, &str)] = &[
    (
        "openai",
        "OpenAI",
        "GPT models for fast, capable general AI tasks",
    ),
    ("anthropic", "Anthropic", "Direct access to Claude models"),
    (
        "gemini",
        "Gemini API key",
        "Gemini models for fast, structured responses",
    ),
    (
        "openrouter",
        "OpenRouter",
        "Access all supported models from one provider",
    ),
    ("nvidia", "Nvidia", "NVIDIA NIM hosted open models"),
    (
        "deepseek",
        "DeepSeek",
        "DeepSeek reasoning and coding models",
    ),
    ("groq", "Groq", "Ultra-fast LPU inference"),
    (
        "opencode",
        "OpenCode",
        "Import local OpenCode / Shiina login",
    ),
    ("codex", "Codex login", "Import local Codex / ChatGPT login"),
    (
        "custom",
        "Custom provider",
        "Any OpenAI-compatible HTTP endpoint",
    ),
];

/// Flat navigation order used by `↑`/`↓` in the left rail.
pub(crate) fn all_sections() -> Vec<SettingsSection> {
    let mut out = Vec::new();
    for group in NAV_GROUPS {
        out.extend_from_slice(group);
    }
    out
}

/// Build the full page for `section`, or a live cross-section search page when
/// `query` is non-empty (except inside `Models`, where `query` filters models inline!).
pub(crate) fn build_page(
    section: SettingsSection,
    snap: &SettingsSnapshot,
    query: &str,
    expanded_providers: &HashSet<String>,
) -> SettingsPageDef {
    let trimmed = query.trim();
    if !trimmed.is_empty() && section != SettingsSection::Models {
        return build_search_page(trimmed, snap, expanded_providers);
    }
    build_section_page(section, snap, trimmed, expanded_providers)
}

/// Total number of interactive rows across every card in a page.
pub(crate) fn page_row_count(page: &SettingsPageDef) -> usize {
    page.cards.iter().map(|c| c.rows.len()).sum()
}

/// Look up the Nth row across all cards in a page.
pub(crate) fn page_row_at(page: &SettingsPageDef, index: usize) -> Option<&SettingsRowDef> {
    let mut cursor = 0usize;
    for card in &page.cards {
        if index < cursor + card.rows.len() {
            return card.rows.get(index - cursor);
        }
        cursor += card.rows.len();
    }
    None
}

fn build_search_page(
    query: &str,
    snap: &SettingsSnapshot,
    expanded_providers: &HashSet<String>,
) -> SettingsPageDef {
    let q = query.to_lowercase();
    let mut cards = Vec::new();
    for sec in all_sections() {
        let page = build_section_page(sec, snap, "", expanded_providers);
        let mut matches = Vec::new();
        for card in page.cards {
            for row in card.rows {
                let hay = format!(
                    "{} {} {} {}",
                    sec.title(),
                    row.title,
                    row.desc,
                    row.keywords
                )
                .to_lowercase();
                if hay.contains(&q) {
                    matches.push(row);
                }
            }
        }
        if !matches.is_empty() {
            cards.push(SettingsCardDef {
                heading: Some(sec.title().to_string()),
                rows: matches,
            });
        }
    }
    SettingsPageDef {
        title: "Search results".to_string(),
        subtitle: format!("Showing settings matching \"{query}\""),
        right_link: None,
        show_inline_search: false,
        cards,
    }
}

fn theme_preview_row(snap: &SettingsSnapshot) -> SettingsRowDef {
    SettingsRowDef {
        title: "Theme".to_string(),
        tag: None,
        desc: "Switch between dark, light, and transparent terminal modes".to_string(),
        kind: SettingsRowKind::PreviewCards(vec![
            PreviewCardOption {
                label: "Dark",
                selected: snap.theme == ThemeMode::Dark,
                action: SettingsAction::SetTheme(ThemeMode::Dark),
                style_kind: PreviewStyleKind::ThemeDark,
            },
            PreviewCardOption {
                label: "Light",
                selected: snap.theme == ThemeMode::Light,
                action: SettingsAction::SetTheme(ThemeMode::Light),
                style_kind: PreviewStyleKind::ThemeLight,
            },
            PreviewCardOption {
                label: "Clear",
                selected: snap.theme == ThemeMode::Transparent,
                action: SettingsAction::SetTheme(ThemeMode::Transparent),
                style_kind: PreviewStyleKind::ThemeTransparent,
            },
        ]),
        action: SettingsAction::CycleTheme,
        step_action: Some(SettingsAction::CycleTheme),
        keywords: "theme dark light transparent clear appearance color",
        standalone: false,
        active: false,
    }
}

fn block_limit_label(limit: Option<usize>) -> String {
    match limit {
        None => "Uncapped".to_string(),
        Some(1) => "1 line".to_string(),
        Some(n) => format!("{n} lines"),
    }
}

fn strategy_label(s: RotationStrategy) -> &'static str {
    match s {
        RotationStrategy::RoundRobin => "round-robin",
        RotationStrategy::FillFirst => "fill-first",
        RotationStrategy::LeastUsed => "least-used",
        RotationStrategy::Random => "random",
        RotationStrategy::Never => "priority-only",
    }
}

fn build_providers_page(snap: &SettingsSnapshot) -> SettingsPageDef {
    let mut connected_rows: Vec<SettingsRowDef> = Vec::new();

    for cli in &snap.cli_drivers {
        if cli.connected {
            let tag = format!("CLI · {}", cli.status.badge());
            connected_rows.push(SettingsRowDef {
                title: format!("{} {}", cli_icon(cli.driver), cli.driver.display_name()),
                tag: Some(tag),
                desc: format!(
                    "Bidirectional `{}` · Luna permissions active",
                    cli.driver.protocol_label()
                ),
                kind: SettingsRowKind::Manage {
                    value: cli.status.badge().to_string(),
                },
                action: SettingsAction::WarmOrRestartCli(cli.driver),
                step_action: Some(SettingsAction::WarmOrRestartCli(cli.driver)),
                keywords: "provider cli headless warm agy claude codex",
                standalone: false,
                active: true,
            });
        }
    }

    for prov in &snap.connected_providers {
        let tag = if prov.account_count > 1 {
            format!("{} keys", prov.account_count)
        } else {
            "API key".to_string()
        };
        connected_rows.push(SettingsRowDef {
            title: format!("◉ {}", prov.display_name),
            tag: Some(tag),
            desc: if prov.is_custom {
                format!("Custom endpoint · {}", prov.id)
            } else {
                format!("Rotation: {}", strategy_label(prov.strategy))
            },
            kind: SettingsRowKind::Manage {
                value: strategy_label(prov.strategy).to_string(),
            },
            action: SettingsAction::ManageProvider(prov.id.clone()),
            step_action: None,
            keywords: "provider connected api key account rotation priority cooldown",
            standalone: false,
            active: false,
        });
    }

    let mut popular_rows: Vec<SettingsRowDef> = Vec::new();

    // Top 3 rows: ToS-safe warm headless CLI drivers (`agy acp`, `claude stream-json`, `codex app-server`)
    for cli in &snap.cli_drivers {
        if cli.connected {
            continue;
        }
        let (tag, btn_label) = if !cli.installed {
            ("Not installed".to_string(), "Setup".to_string())
        } else if cli.driver == HeadlessDriver::Agy {
            ("Recommended".to_string(), "+ Connect".to_string())
        } else {
            (cli.status.badge().to_string(), "+ Connect".to_string())
        };
        let desc = if cli.installed {
            format!(
                "Drive local `{}` headlessly (warm pool · Luna permissions)",
                cli.driver.protocol_label()
            )
        } else {
            cli.driver.install_hint().to_string()
        };
        popular_rows.push(SettingsRowDef {
            title: format!("{} {}", cli_icon(cli.driver), cli.driver.display_name()),
            tag: Some(tag),
            desc,
            kind: SettingsRowKind::Action {
                label: btn_label,
                emphasize: cli.installed,
            },
            action: SettingsAction::ConnectCli(cli.driver),
            step_action: None,
            keywords: "provider cli headless agy claude codex acp warm connect",
            standalone: false,
            active: false,
        });
    }

    for &(id, name, desc) in POPULAR_API_PROVIDERS {
        let already = snap.connected_providers.iter().any(|p| p.id == id);
        if already && id != "custom" {
            continue;
        }
        let action = match id {
            "opencode" => SettingsAction::ImportOpenCode,
            "codex" => SettingsAction::ImportCodex,
            _ => SettingsAction::ConnectApiProvider(id.to_string()),
        };
        let label = match id {
            "custom" => "+ Add".to_string(),
            "opencode" | "codex" => "Import".to_string(),
            _ => "+ Connect".to_string(),
        };
        popular_rows.push(SettingsRowDef {
            title: name.to_string(),
            tag: None,
            desc: desc.to_string(),
            kind: SettingsRowKind::Action {
                label,
                emphasize: false,
            },
            action,
            step_action: None,
            keywords: "provider connect api key import openai anthropic gemini openrouter nvidia deepseek groq custom",
            standalone: false,
            active: false,
        });
    }

    let mut cards = Vec::new();
    if !connected_rows.is_empty() {
        cards.push(SettingsCardDef {
            heading: Some("Connected providers".to_string()),
            rows: connected_rows,
        });
    }
    cards.push(SettingsCardDef {
        heading: Some("Popular providers".to_string()),
        rows: popular_rows,
    });

    SettingsPageDef {
        title: "Providers".to_string(),
        subtitle: "Connect and manage local CLI drivers and model providers".to_string(),
        right_link: None,
        show_inline_search: false,
        cards,
    }
}

fn build_models_page(
    snap: &SettingsSnapshot,
    query: &str,
    expanded_providers: &HashSet<String>,
) -> SettingsPageDef {
    let q = query.trim().to_lowercase();
    let mut cards: Vec<SettingsCardDef> = Vec::new();

    // Collapsible provider model groups (exact match to screenshot)
    for group in &snap.model_groups {
        let filtered_models: Vec<&String> = group
            .models
            .iter()
            .filter(|m| {
                q.is_empty()
                    || m.to_lowercase().contains(&q)
                    || group.display_name.to_lowercase().contains(&q)
            })
            .collect();
        if !q.is_empty() && filtered_models.is_empty() {
            continue;
        }
        let expanded = !q.is_empty() || expanded_providers.contains(&group.id);
        // Standalone collapsible header row (`›  ◆ Antigravity CLI     ⋯`)
        cards.push(SettingsCardDef {
            heading: None,
            rows: vec![SettingsRowDef {
                title: group.display_name.clone(),
                tag: group.warm_badge.clone(),
                desc: String::new(),
                kind: SettingsRowKind::GroupHeader {
                    icon: group.icon,
                    expanded,
                    badge: Some(format!("{} models", filtered_models.len())),
                },
                action: SettingsAction::ToggleProviderModels(group.id.clone()),
                step_action: Some(SettingsAction::ToggleProviderModels(group.id.clone())),
                keywords: "provider models collapsible expand",
                standalone: true,
                active: snap.current_provider == group.id,
            }],
        });

        if expanded && !filtered_models.is_empty() {
            let model_rows = filtered_models
                .into_iter()
                .map(|m| {
                    let is_active = snap.current_provider == group.id && snap.current_model == *m;
                    SettingsRowDef {
                        title: m.clone(),
                        tag: if is_active {
                            Some("Active".to_string())
                        } else {
                            None
                        },
                        desc: if group.is_cli {
                            "Select to switch & pre-warm headless CLI".to_string()
                        } else {
                            format!("Use via {}", group.display_name)
                        },
                        kind: SettingsRowKind::Action {
                            label: if is_active {
                                "Selected".to_string()
                            } else {
                                "Use".to_string()
                            },
                            emphasize: is_active,
                        },
                        action: SettingsAction::SelectModel(group.id.clone(), m.clone()),
                        step_action: None,
                        keywords: "model select",
                        standalone: false,
                        active: is_active,
                    }
                })
                .collect();
            cards.push(SettingsCardDef {
                heading: None,
                rows: model_rows,
            });
        }
    }

    SettingsPageDef {
        title: "Models".to_string(),
        subtitle: "Choose active models and expand providers to pick from lists".to_string(),
        right_link: None,
        show_inline_search: true,
        cards,
    }
}

fn build_socials_page(snap: &SettingsSnapshot) -> SettingsPageDef {
    let (tag, desc, label, emphasize, active) = match &snap.github_status {
        GithubStatusBadge::SignedIn(login) => (
            Some("Signed in".to_string()),
            format!("Logged in as @{login} · git push/pull, repositories, and PRs are ready"),
            "Signed in".to_string(),
            true,
            true,
        ),
        GithubStatusBadge::SignedOut => (
            None,
            "Optional — sign in with your browser to enable push/pull, repos, PRs, and GitHub tools"
                .to_string(),
            "Sign in".to_string(),
            true,
            false,
        ),
        GithubStatusBadge::NotInstalled => (
            Some("gh missing".to_string()),
            "Install GitHub CLI (gh) from https://cli.github.com, then press Sign in"
                .to_string(),
            "Sign in".to_string(),
            false,
            false,
        ),
        GithubStatusBadge::Unknown => (
            None,
            "Checking GitHub login…".to_string(),
            "Sign in".to_string(),
            false,
            false,
        ),
    };
    SettingsPageDef {
        title: "Socials".to_string(),
        subtitle: "Connect optional accounts; nothing here is required to chat".to_string(),
        right_link: None,
        show_inline_search: false,
        cards: vec![SettingsCardDef {
            heading: Some("Accounts".to_string()),
            rows: vec![SettingsRowDef {
                title: "GitHub".to_string(),
                tag,
                desc,
                kind: SettingsRowKind::Action { label, emphasize },
                action: SettingsAction::GithubSignIn,
                step_action: None,
                keywords: "socials social github account sign in login gh push pull pr",
                standalone: false,
                active,
            }],
        }],
    }
}

fn build_section_page(
    section: SettingsSection,
    snap: &SettingsSnapshot,
    query: &str,
    expanded_providers: &HashSet<String>,
) -> SettingsPageDef {
    match section {
        SettingsSection::Providers => build_providers_page(snap),
        SettingsSection::Models => build_models_page(snap, query, expanded_providers),
        SettingsSection::Socials => build_socials_page(snap),
        SettingsSection::Preferences => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: Some("Summary ↗".to_string()),
            show_inline_search: false,
            cards: vec![SettingsCardDef {
                heading: Some("General".to_string()),
                rows: vec![
                    theme_preview_row(snap),
                    SettingsRowDef {
                        title: "Display block limit".to_string(),
                        tag: None,
                        desc: "Lines shown per execution block while running".to_string(),
                        kind: SettingsRowKind::Select {
                            value: block_limit_label(snap.block_limit),
                        },
                        action: SettingsAction::OpenBlockLimitPicker,
                        step_action: Some(SettingsAction::CycleBlockLimit),
                        keywords: "block limit lines output truncate uncapped",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Auto-collapse on turn finish".to_string(),
                        tag: None,
                        desc: "Collapse tool trace summary automatically when a turn completes"
                            .to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.auto_collapse,
                            badge: None,
                        },
                        action: SettingsAction::ToggleAutoCollapse,
                        step_action: Some(SettingsAction::ToggleAutoCollapse),
                        keywords: "collapse auto tool trace finish",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Auto-hide thinking during tools".to_string(),
                        tag: None,
                        desc: "Keep live execution view focused on active tool output".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.auto_hide_thinking,
                            badge: None,
                        },
                        action: SettingsAction::ToggleAutoHideThinking,
                        step_action: Some(SettingsAction::ToggleAutoHideThinking),
                        keywords: "thinking hide collapse reasoning tool",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Approvals".to_string(),
                        tag: None,
                        desc: "Session permission mode (never persisted to disk)".to_string(),
                        kind: SettingsRowKind::Select {
                            value: snap.approval_level.as_str().to_string(),
                        },
                        action: SettingsAction::CycleApprovalLevel,
                        step_action: Some(SettingsAction::CycleApprovalLevel),
                        keywords: "approval permission ask auto yolo safety",
                        standalone: false,
                        active: false,
                    },
                ],
            }],
        },
        SettingsSection::Appearance => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            show_inline_search: false,
            cards: vec![SettingsCardDef {
                heading: Some("Theme & color".to_string()),
                rows: vec![
                    theme_preview_row(snap),
                    SettingsRowDef {
                        title: "Color variant".to_string(),
                        tag: None,
                        desc: "Choose the default look or richer semantic accents everywhere"
                            .to_string(),
                        kind: SettingsRowKind::PreviewCards(vec![
                            PreviewCardOption {
                                label: "Default",
                                selected: snap.theme_variant == ThemeVariant::Default,
                                action: SettingsAction::CycleThemeVariant,
                                style_kind: PreviewStyleKind::VariantDefault,
                            },
                            PreviewCardOption {
                                label: "Colourful",
                                selected: snap.theme_variant == ThemeVariant::Colourful,
                                action: SettingsAction::CycleThemeVariant,
                                style_kind: PreviewStyleKind::VariantColourful,
                            },
                        ]),
                        action: SettingsAction::CycleThemeVariant,
                        step_action: Some(SettingsAction::CycleThemeVariant),
                        keywords: "variant colorful colourful accent default theme",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Display block limit".to_string(),
                        tag: None,
                        desc: "Cap lines displayed inside active command and tool blocks"
                            .to_string(),
                        kind: SettingsRowKind::Select {
                            value: block_limit_label(snap.block_limit),
                        },
                        action: SettingsAction::OpenBlockLimitPicker,
                        step_action: Some(SettingsAction::CycleBlockLimit),
                        keywords: "limit lines density block",
                        standalone: false,
                        active: false,
                    },
                ],
            }],
        },
        SettingsSection::Shortcuts => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            show_inline_search: false,
            cards: vec![SettingsCardDef {
                heading: Some("Navigation".to_string()),
                rows: vec![
                    info_row(
                        "Command palette",
                        "Quick-jump actions and commands",
                        "Ctrl+P",
                    ),
                    info_row(
                        "Background drawer",
                        "Inspect running shell jobs and subagents",
                        "Ctrl+B",
                    ),
                    info_row(
                        "Expand tool output",
                        "Toggle live tail for the active tool",
                        "Ctrl+O",
                    ),
                    info_row(
                        "Switch settings pane",
                        "Move between sidebar, search, and rows",
                        "Tab / ← →",
                    ),
                    info_row(
                        "Search settings",
                        "Filter all settings from any section",
                        "/",
                    ),
                    info_row(
                        "Back to app",
                        "Close settings and return to conversation",
                        "Esc",
                    ),
                ],
            }],
        },
        SettingsSection::Extensions => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            show_inline_search: false,
            cards: vec![SettingsCardDef {
                heading: Some("Tools & integrations".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "MCP servers".to_string(),
                        tag: None,
                        desc: "Cycles ON → OFF (session) → OFF (global)".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.mcp_on,
                            badge: Some(snap.mcp_badge.clone()),
                        },
                        action: SettingsAction::ToggleMcp,
                        step_action: Some(SettingsAction::ToggleMcp),
                        keywords: "mcp server tool extension toggle",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Skills".to_string(),
                        tag: None,
                        desc: "Cycles ON → OFF (session) → OFF (global)".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.skills_on,
                            badge: Some(snap.skills_badge.clone()),
                        },
                        action: SettingsAction::ToggleSkills,
                        step_action: Some(SettingsAction::ToggleSkills),
                        keywords: "skills extension prompt toggle",
                        standalone: false,
                        active: false,
                    },
                ],
            }],
        },
        SettingsSection::Memory => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            show_inline_search: false,
            cards: vec![SettingsCardDef {
                heading: Some("Memory & notes".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "Saved memory".to_string(),
                        tag: None,
                        desc: "Cycles ON → OFF (session) → OFF (global)".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.memory_on,
                            badge: Some(snap.memory_badge.clone()),
                        },
                        action: SettingsAction::ToggleMemory,
                        step_action: Some(SettingsAction::ToggleMemory),
                        keywords: "memory saved recall remember",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Workspace notes".to_string(),
                        tag: None,
                        desc: "Cycles ON → OFF (session) → OFF (global)".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.notes_on,
                            badge: Some(snap.notes_badge.clone()),
                        },
                        action: SettingsAction::ToggleNotes,
                        step_action: Some(SettingsAction::ToggleNotes),
                        keywords: "notes workspace markdown",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Memory saver".to_string(),
                        tag: None,
                        desc: "In-turn session writer or post-turn background distillation"
                            .to_string(),
                        kind: SettingsRowKind::Select {
                            value: match snap.memory_mode {
                                MemoryMode::Session => "Session writer".to_string(),
                                MemoryMode::Background => "Background saver".to_string(),
                            },
                        },
                        action: SettingsAction::ToggleMemoryMode,
                        step_action: Some(SettingsAction::ToggleMemoryMode),
                        keywords: "memory mode saver session background",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Memory cards per turn".to_string(),
                        tag: None,
                        desc: "How many recalled memory cards are injected into each turn"
                            .to_string(),
                        kind: SettingsRowKind::Select {
                            value: format!("{} cards", snap.memory_cards_per_turn),
                        },
                        action: SettingsAction::OpenMemoryCardsPicker,
                        step_action: Some(SettingsAction::CycleMemoryCards),
                        keywords: "memory cards per turn limit recall",
                        standalone: false,
                        active: false,
                    },
                ],
            }],
        },
        SettingsSection::Voice => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            show_inline_search: false,
            cards: vec![SettingsCardDef {
                heading: Some("Audio & speech".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "Voice mode".to_string(),
                        tag: None,
                        desc: format!("{} · {}", snap.voice_provider, snap.voice_name),
                        kind: SettingsRowKind::Toggle {
                            on: snap.voice_enabled,
                            badge: None,
                        },
                        action: SettingsAction::ToggleVoiceEnabled,
                        step_action: Some(SettingsAction::ToggleVoiceEnabled),
                        keywords: "voice audio mic speech tts stt",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Provider & voice".to_string(),
                        tag: None,
                        desc: "Choose Gemini, OpenAI, or Groq and pick the speaking voice"
                            .to_string(),
                        kind: SettingsRowKind::Action {
                            label: "Configure →".to_string(),
                            emphasize: false,
                        },
                        action: SettingsAction::OpenVoiceMenu,
                        step_action: None,
                        keywords: "voice provider gemini openai groq speaker",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Auto-send voice transcripts".to_string(),
                        tag: None,
                        desc: "Send transcribed speech immediately without reviewing first"
                            .to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.voice_auto_send,
                            badge: None,
                        },
                        action: SettingsAction::ToggleVoiceAutoSend,
                        step_action: Some(SettingsAction::ToggleVoiceAutoSend),
                        keywords: "voice auto send transcript",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Barge-in interrupt".to_string(),
                        tag: None,
                        desc: "Stop spoken playback automatically when you start speaking"
                            .to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.voice_barge_in,
                            badge: None,
                        },
                        action: SettingsAction::ToggleVoiceBargeIn,
                        step_action: Some(SettingsAction::ToggleVoiceBargeIn),
                        keywords: "voice barge in interrupt playback",
                        standalone: false,
                        active: false,
                    },
                ],
            }],
        },
        SettingsSection::Permissions => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            show_inline_search: false,
            cards: vec![SettingsCardDef {
                heading: Some("Safety".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "Approval level".to_string(),
                        tag: None,
                        desc: if snap.approval_hard_deny {
                            "Locked by tools.approval=deny in config".to_string()
                        } else {
                            snap.approval_level.description().to_string()
                        },
                        kind: SettingsRowKind::Select {
                            value: snap.approval_level.as_str().to_string(),
                        },
                        action: SettingsAction::CycleApprovalLevel,
                        step_action: Some(SettingsAction::CycleApprovalLevel),
                        keywords: "approval permission ask auto yolo deny",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Approval model".to_string(),
                        tag: None,
                        desc: "Model used to evaluate mutating calls in auto mode".to_string(),
                        kind: SettingsRowKind::Action {
                            label: snap.approval_model_badge.clone(),
                            emphasize: false,
                        },
                        action: SettingsAction::OpenApprovalModelPicker,
                        step_action: None,
                        keywords: "approval model decider auto",
                        standalone: false,
                        active: false,
                    },
                ],
            }],
        },
        SettingsSection::About => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: Some("Summary ↗".to_string()),
            show_inline_search: false,
            cards: vec![SettingsCardDef {
                heading: Some("Luna CLI".to_string()),
                rows: vec![
                    info_row(
                        "Version",
                        "Installed Luna binary build",
                        &snap.current_version,
                    ),
                    SettingsRowDef {
                        title: match &snap.update_available_label {
                            Some(tag) => format!("Update available · {tag}"),
                            None => "Luna updates".to_string(),
                        },
                        tag: None,
                        desc: match &snap.update_available_label {
                            Some(_) => "Install the latest GitHub release directly".to_string(),
                            None => "Check GitHub for a newer Luna release".to_string(),
                        },
                        kind: SettingsRowKind::Action {
                            label: match &snap.update_available_label {
                                Some(tag) => format!("Download {tag}"),
                                None => "Check now".to_string(),
                            },
                            emphasize: snap.update_available_label.is_some(),
                        },
                        action: SettingsAction::CheckOrDownloadUpdate,
                        step_action: None,
                        keywords: "update version release download github",
                        standalone: false,
                        active: false,
                    },
                    SettingsRowDef {
                        title: "Current settings summary".to_string(),
                        tag: None,
                        desc: "Inspect the full resolved configuration in a readable view"
                            .to_string(),
                        kind: SettingsRowKind::Action {
                            label: "View →".to_string(),
                            emphasize: false,
                        },
                        action: SettingsAction::ViewSettingsSummary,
                        step_action: None,
                        keywords: "summary config dump inspect",
                        standalone: false,
                        active: false,
                    },
                ],
            }],
        },
    }
}

fn info_row(title: &str, desc: &str, value: &str) -> SettingsRowDef {
    SettingsRowDef {
        title: title.to_string(),
        tag: None,
        desc: desc.to_string(),
        kind: SettingsRowKind::Info {
            value: value.to_string(),
        },
        action: SettingsAction::None,
        step_action: None,
        keywords: "",
        standalone: false,
        active: false,
    }
}
