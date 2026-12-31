//! Declarative registry of navigation groups, sections, and row definitions
//! for the full-screen TUI Settings screen.

use harness_core::{MemoryMode, ThemeMode, ThemeVariant};

use super::{
    PreviewCardOption, PreviewStyleKind, SettingsAction, SettingsCardDef, SettingsPageDef,
    SettingsRowDef, SettingsRowKind, SettingsSection, SettingsSnapshot,
};

/// Ordered groups rendered in the left navigation rail (blank line between groups).
pub(crate) const NAV_GROUPS: &[&[SettingsSection]] = &[
    &[
        SettingsSection::Preferences,
        SettingsSection::Appearance,
        SettingsSection::Shortcuts,
    ],
    &[
        SettingsSection::Models,
        SettingsSection::Extensions,
        SettingsSection::Memory,
        SettingsSection::Voice,
    ],
    &[SettingsSection::Permissions],
    &[SettingsSection::About],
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
/// `query` is non-empty.
pub(crate) fn build_page(
    section: SettingsSection,
    snap: &SettingsSnapshot,
    query: &str,
) -> SettingsPageDef {
    let trimmed = query.trim();
    if !trimmed.is_empty() {
        return build_search_page(trimmed, snap);
    }
    build_section_page(section, snap)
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

fn build_search_page(query: &str, snap: &SettingsSnapshot) -> SettingsPageDef {
    let q = query.to_lowercase();
    let mut cards = Vec::new();
    for sec in all_sections() {
        let page = build_section_page(sec, snap);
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
        cards,
    }
}

fn theme_preview_row(snap: &SettingsSnapshot) -> SettingsRowDef {
    SettingsRowDef {
        title: "Theme".to_string(),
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
    }
}

fn block_limit_label(limit: Option<usize>) -> String {
    match limit {
        None => "Uncapped".to_string(),
        Some(1) => "1 line".to_string(),
        Some(n) => format!("{n} lines"),
    }
}

fn build_section_page(section: SettingsSection, snap: &SettingsSnapshot) -> SettingsPageDef {
    match section {
        SettingsSection::Preferences => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: Some("Summary ↗".to_string()),
            cards: vec![SettingsCardDef {
                heading: Some("General".to_string()),
                rows: vec![
                    theme_preview_row(snap),
                    SettingsRowDef {
                        title: "Display block limit".to_string(),
                        desc: "Lines shown per execution block while running".to_string(),
                        kind: SettingsRowKind::Select {
                            value: block_limit_label(snap.block_limit),
                        },
                        action: SettingsAction::OpenBlockLimitPicker,
                        step_action: Some(SettingsAction::CycleBlockLimit),
                        keywords: "block limit lines output truncate uncapped",
                    },
                    SettingsRowDef {
                        title: "Auto-collapse on turn finish".to_string(),
                        desc: "Collapse tool trace summary automatically when a turn completes"
                            .to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.auto_collapse,
                            badge: None,
                        },
                        action: SettingsAction::ToggleAutoCollapse,
                        step_action: Some(SettingsAction::ToggleAutoCollapse),
                        keywords: "collapse auto tool trace finish",
                    },
                    SettingsRowDef {
                        title: "Auto-hide thinking during tools".to_string(),
                        desc: "Keep live execution view focused on active tool output".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.auto_hide_thinking,
                            badge: None,
                        },
                        action: SettingsAction::ToggleAutoHideThinking,
                        step_action: Some(SettingsAction::ToggleAutoHideThinking),
                        keywords: "thinking hide collapse reasoning tool",
                    },
                    SettingsRowDef {
                        title: "Approvals".to_string(),
                        desc: "Session permission mode (never persisted to disk)".to_string(),
                        kind: SettingsRowKind::Select {
                            value: snap.approval_level.as_str().to_string(),
                        },
                        action: SettingsAction::CycleApprovalLevel,
                        step_action: Some(SettingsAction::CycleApprovalLevel),
                        keywords: "approval permission ask auto yolo safety",
                    },
                ],
            }],
        },
        SettingsSection::Appearance => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            cards: vec![SettingsCardDef {
                heading: Some("Theme & color".to_string()),
                rows: vec![
                    theme_preview_row(snap),
                    SettingsRowDef {
                        title: "Color variant".to_string(),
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
                    },
                    SettingsRowDef {
                        title: "Display block limit".to_string(),
                        desc: "Cap lines displayed inside active command and tool blocks"
                            .to_string(),
                        kind: SettingsRowKind::Select {
                            value: block_limit_label(snap.block_limit),
                        },
                        action: SettingsAction::OpenBlockLimitPicker,
                        step_action: Some(SettingsAction::CycleBlockLimit),
                        keywords: "limit lines density block",
                    },
                ],
            }],
        },
        SettingsSection::Shortcuts => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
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
        SettingsSection::Models => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            cards: vec![SettingsCardDef {
                heading: Some("Routing".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "Approval model".to_string(),
                        desc: "Decision model used when approval mode is set to auto".to_string(),
                        kind: SettingsRowKind::Action {
                            label: snap.approval_model_badge.clone(),
                            emphasize: false,
                        },
                        action: SettingsAction::OpenApprovalModelPicker,
                        step_action: None,
                        keywords: "approval decision model auto router",
                    },
                    SettingsRowDef {
                        title: "Image fallback model".to_string(),
                        desc: "Vision model used when the active model cannot read images"
                            .to_string(),
                        kind: SettingsRowKind::Action {
                            label: snap.image_fallback_badge.clone(),
                            emphasize: false,
                        },
                        action: SettingsAction::OpenImageFallbackPicker,
                        step_action: None,
                        keywords: "image vision fallback model",
                    },
                ],
            }],
        },
        SettingsSection::Extensions => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            cards: vec![SettingsCardDef {
                heading: Some("Tools & integrations".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "MCP servers".to_string(),
                        desc: "Cycles ON → OFF (session) → OFF (global)".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.mcp_on,
                            badge: Some(snap.mcp_badge.clone()),
                        },
                        action: SettingsAction::ToggleMcp,
                        step_action: Some(SettingsAction::ToggleMcp),
                        keywords: "mcp server tool extension toggle",
                    },
                    SettingsRowDef {
                        title: "Skills".to_string(),
                        desc: "Cycles ON → OFF (session) → OFF (global)".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.skills_on,
                            badge: Some(snap.skills_badge.clone()),
                        },
                        action: SettingsAction::ToggleSkills,
                        step_action: Some(SettingsAction::ToggleSkills),
                        keywords: "skills extension prompt toggle",
                    },
                ],
            }],
        },
        SettingsSection::Memory => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            cards: vec![SettingsCardDef {
                heading: Some("Memory & notes".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "Saved memory".to_string(),
                        desc: "Cycles ON → OFF (session) → OFF (global)".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.memory_on,
                            badge: Some(snap.memory_badge.clone()),
                        },
                        action: SettingsAction::ToggleMemory,
                        step_action: Some(SettingsAction::ToggleMemory),
                        keywords: "memory saved recall remember",
                    },
                    SettingsRowDef {
                        title: "Workspace notes".to_string(),
                        desc: "Cycles ON → OFF (session) → OFF (global)".to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.notes_on,
                            badge: Some(snap.notes_badge.clone()),
                        },
                        action: SettingsAction::ToggleNotes,
                        step_action: Some(SettingsAction::ToggleNotes),
                        keywords: "notes workspace markdown",
                    },
                    SettingsRowDef {
                        title: "Memory saver".to_string(),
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
                    },
                    SettingsRowDef {
                        title: "Memory cards per turn".to_string(),
                        desc: "How many recalled memory cards are injected into each turn"
                            .to_string(),
                        kind: SettingsRowKind::Select {
                            value: format!("{} cards", snap.memory_cards_per_turn),
                        },
                        action: SettingsAction::OpenMemoryCardsPicker,
                        step_action: Some(SettingsAction::CycleMemoryCards),
                        keywords: "memory cards per turn limit recall",
                    },
                ],
            }],
        },
        SettingsSection::Voice => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            cards: vec![SettingsCardDef {
                heading: Some("Audio & speech".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "Voice mode".to_string(),
                        desc: format!("{} · {}", snap.voice_provider, snap.voice_name),
                        kind: SettingsRowKind::Toggle {
                            on: snap.voice_enabled,
                            badge: None,
                        },
                        action: SettingsAction::ToggleVoiceEnabled,
                        step_action: Some(SettingsAction::ToggleVoiceEnabled),
                        keywords: "voice audio mic speech tts stt",
                    },
                    SettingsRowDef {
                        title: "Provider & voice".to_string(),
                        desc: "Choose Gemini, OpenAI, or Groq and pick the speaking voice"
                            .to_string(),
                        kind: SettingsRowKind::Action {
                            label: "Configure →".to_string(),
                            emphasize: false,
                        },
                        action: SettingsAction::OpenVoiceMenu,
                        step_action: None,
                        keywords: "voice provider gemini openai groq speaker",
                    },
                    SettingsRowDef {
                        title: "Auto-send voice transcripts".to_string(),
                        desc: "Send transcribed speech immediately without reviewing first"
                            .to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.voice_auto_send,
                            badge: None,
                        },
                        action: SettingsAction::ToggleVoiceAutoSend,
                        step_action: Some(SettingsAction::ToggleVoiceAutoSend),
                        keywords: "voice auto send transcript",
                    },
                    SettingsRowDef {
                        title: "Barge-in interrupt".to_string(),
                        desc: "Stop spoken playback automatically when you start speaking"
                            .to_string(),
                        kind: SettingsRowKind::Toggle {
                            on: snap.voice_barge_in,
                            badge: None,
                        },
                        action: SettingsAction::ToggleVoiceBargeIn,
                        step_action: Some(SettingsAction::ToggleVoiceBargeIn),
                        keywords: "voice barge in interrupt playback",
                    },
                ],
            }],
        },
        SettingsSection::Permissions => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: None,
            cards: vec![SettingsCardDef {
                heading: Some("Safety".to_string()),
                rows: vec![
                    SettingsRowDef {
                        title: "Approval level".to_string(),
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
                    },
                    SettingsRowDef {
                        title: "Approval model".to_string(),
                        desc: "Model used to evaluate mutating calls in auto mode".to_string(),
                        kind: SettingsRowKind::Action {
                            label: snap.approval_model_badge.clone(),
                            emphasize: false,
                        },
                        action: SettingsAction::OpenApprovalModelPicker,
                        step_action: None,
                        keywords: "approval model decider auto",
                    },
                ],
            }],
        },
        SettingsSection::About => SettingsPageDef {
            title: section.title().to_string(),
            subtitle: section.subtitle().to_string(),
            right_link: Some("Summary ↗".to_string()),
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
                    },
                    SettingsRowDef {
                        title: "Current settings summary".to_string(),
                        desc: "Inspect the full resolved configuration in a readable view"
                            .to_string(),
                        kind: SettingsRowKind::Action {
                            label: "View →".to_string(),
                            emphasize: false,
                        },
                        action: SettingsAction::ViewSettingsSummary,
                        step_action: None,
                        keywords: "summary config dump inspect",
                    },
                ],
            }],
        },
    }
}

fn info_row(title: &str, desc: &str, value: &str) -> SettingsRowDef {
    SettingsRowDef {
        title: title.to_string(),
        desc: desc.to_string(),
        kind: SettingsRowKind::Info {
            value: value.to_string(),
        },
        action: SettingsAction::None,
        step_action: None,
        keywords: "",
    }
}
