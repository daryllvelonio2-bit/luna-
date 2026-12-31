//! Full-screen, modular TUI Settings screen modeled after the two-column
//! OpenCode-style layout:
//! - Left rail: `← Back to app`, live `Search`, grouped section navigation.
//! - Right pane: section header (`title`, `subtitle`, optional right action),
//!   section subheading, and rounded cards with thin row dividers, preview
//!   cards, inline dropdowns, and rounded toggle switches.
//!
//! Adding a new setting later is a 3-step change:
//! 1. Add a field to [`SettingsSnapshot`] (if not already present).
//! 2. Add a [`SettingsRowDef`] in [`registry`].
//! 3. Handle its [`SettingsAction`] in [`input`].

pub(crate) mod input;
pub(crate) mod registry;
pub(crate) mod render;

use harness_core::{ApprovalLevel, MemoryMode, ThemeMode, ThemeVariant};
use ratatui::layout::Rect;
use ratatui::style::Color;

use super::super::interactive::state::Env;
use super::state::TuiState;
use super::theme;

pub(in crate::commands::chat) use input::{handle_settings_click, handle_settings_key};
pub(crate) use render::render_settings_screen;

/// Which region of the full-screen settings view owns keyboard input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsFocus {
    #[default]
    Nav,
    Search,
    Content,
}

/// Top-level sections shown in the left navigation rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SettingsSection {
    #[default]
    Preferences,
    Appearance,
    Shortcuts,
    Models,
    Extensions,
    Memory,
    Voice,
    Permissions,
    About,
}

impl SettingsSection {
    /// Map legacy `open_settings_menu(env, st, index)` indices to the matching
    /// section and row so existing pickers/submenus return to the exact spot.
    pub fn from_legacy_index(index: usize) -> (Self, usize) {
        match index {
            0 => (Self::Preferences, 0),
            1 => (Self::Preferences, 1),
            2 => (Self::Preferences, 2),
            3 => (Self::Preferences, 3),
            4 => (Self::Extensions, 0),
            5 => (Self::Extensions, 1),
            6 => (Self::Memory, 0),
            7 => (Self::Memory, 1),
            8 => (Self::Memory, 2),
            9 => (Self::Memory, 3),
            10 => (Self::Models, 0),
            11 => (Self::Models, 1),
            12 => (Self::Voice, 0),
            13 => (Self::Permissions, 0),
            14 => (Self::About, 1),
            15 => (Self::About, 2),
            _ => (Self::Preferences, 0),
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Preferences => "Preferences",
            Self::Appearance => "Appearance",
            Self::Shortcuts => "Shortcuts",
            Self::Models => "Models",
            Self::Extensions => "Extensions",
            Self::Memory => "Memory",
            Self::Voice => "Voice",
            Self::Permissions => "Permissions",
            Self::About => "About",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Preferences => "Customize preferences, theme, and default behavior",
            Self::Appearance => "Tune terminal theme, color variant, and transcript density",
            Self::Shortcuts => "Keyboard and mouse bindings for the full-screen TUI",
            Self::Models => "Choose routing models for approvals and image fallbacks",
            Self::Extensions => "Enable or disable MCP servers and installed skills",
            Self::Memory => "Control saved memory, workspace notes, and distillation",
            Self::Voice => "Configure voice mode, provider, auto-send, and barge-in",
            Self::Permissions => "Manage session approval level and safety behavior",
            Self::About => "Version details, updates, and full configuration summary",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Preferences => "⇄",
            Self::Appearance => "◐",
            Self::Shortcuts => "⇧",
            Self::Models => "✦",
            Self::Extensions => "◫",
            Self::Memory => "◎",
            Self::Voice => "♪",
            Self::Permissions => "⊘",
            Self::About => "ⓘ",
        }
    }
}

/// Self-contained snapshot of live settings values consumed by the pure renderer.
#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub theme: ThemeMode,
    pub theme_variant: ThemeVariant,
    pub block_limit: Option<usize>,
    pub auto_collapse: bool,
    pub auto_hide_thinking: bool,
    pub mcp_badge: String,
    pub mcp_on: bool,
    pub skills_badge: String,
    pub skills_on: bool,
    pub memory_badge: String,
    pub memory_on: bool,
    pub notes_badge: String,
    pub notes_on: bool,
    pub memory_mode: MemoryMode,
    pub memory_cards_per_turn: usize,
    pub approval_model_badge: String,
    pub image_fallback_badge: String,
    pub voice_enabled: bool,
    pub voice_provider: String,
    pub voice_name: String,
    pub voice_auto_send: bool,
    pub voice_barge_in: bool,
    pub approval_level: ApprovalLevel,
    pub approval_hard_deny: bool,
    pub update_available_label: Option<String>,
    pub current_version: String,
}

/// Persistent UI state for `ActiveModal::Settings`.
#[derive(Debug, Clone)]
pub struct SettingsState {
    pub section: SettingsSection,
    pub focus: SettingsFocus,
    pub query: String,
    pub selected_row: usize,
    pub scroll: usize,
    pub snapshot: SettingsSnapshot,
}

impl SettingsState {
    pub fn new(section: SettingsSection, selected_row: usize, snapshot: SettingsSnapshot) -> Self {
        Self {
            section,
            focus: SettingsFocus::Nav,
            query: String::new(),
            selected_row,
            scroll: 0,
            snapshot,
        }
    }
}

/// One action triggered by clicking, pressing Enter/Space, or stepping `←`/`→`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    None,
    SetTheme(ThemeMode),
    CycleTheme,
    CycleThemeVariant,
    CycleBlockLimit,
    OpenBlockLimitPicker,
    ToggleAutoCollapse,
    ToggleAutoHideThinking,
    ToggleMcp,
    ToggleSkills,
    ToggleMemory,
    ToggleNotes,
    ToggleMemoryMode,
    CycleMemoryCards,
    OpenMemoryCardsPicker,
    OpenApprovalModelPicker,
    OpenImageFallbackPicker,
    ToggleVoiceEnabled,
    OpenVoiceMenu,
    ToggleVoiceAutoSend,
    ToggleVoiceBargeIn,
    CycleApprovalLevel,
    CheckOrDownloadUpdate,
    ViewSettingsSummary,
}

/// One visual mini-preview option rendered inside a [`SettingsRowKind::PreviewCards`] row.
#[derive(Debug, Clone)]
pub struct PreviewCardOption {
    pub label: &'static str,
    pub selected: bool,
    pub action: SettingsAction,
    pub style_kind: PreviewStyleKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewStyleKind {
    ThemeDark,
    ThemeLight,
    ThemeTransparent,
    VariantDefault,
    VariantColourful,
}

/// Right-hand inline control drawn for a single row inside a settings card.
#[derive(Debug, Clone)]
pub enum SettingsRowKind {
    /// Two or three small visual preview cards with a blue checkmark on the active one.
    PreviewCards(Vec<PreviewCardOption>),
    /// Inline borderless selector (`Value ⌄`), supporting both `←`/`→` stepping and Enter.
    Select { value: String },
    /// Rounded-square toggle switch (`ON` blue track, `OFF` muted track, white thumb).
    Toggle { on: bool, badge: Option<String> },
    /// Action button / chevron row (`Open →`, `Download vX.Y.Z`, etc.).
    Action { label: String, emphasize: bool },
    /// Read-only display row (used for Shortcuts and Version).
    Info { value: String },
}

/// One row inside a rounded settings card.
#[derive(Debug, Clone)]
pub struct SettingsRowDef {
    pub title: String,
    pub desc: String,
    pub kind: SettingsRowKind,
    pub action: SettingsAction,
    /// Optional separate action when stepping left/right (`←`/`→`).
    pub step_action: Option<SettingsAction>,
    /// Extra search keywords so queries find rows intuitively.
    pub keywords: &'static str,
}

/// One rounded card container holding a stack of divider-separated rows.
#[derive(Debug, Clone)]
pub struct SettingsCardDef {
    pub heading: Option<String>,
    pub rows: Vec<SettingsRowDef>,
}

/// Complete page contents for either one section or live search results.
#[derive(Debug, Clone)]
pub struct SettingsPageDef {
    pub title: String,
    pub subtitle: String,
    pub right_link: Option<String>,
    pub cards: Vec<SettingsCardDef>,
}

/// Interactive click target recorded on every frame draw.
#[derive(Debug, Clone)]
pub struct SettingsHitBox {
    pub rect: Rect,
    pub target: SettingsHitTarget,
}

#[derive(Debug, Clone)]
pub enum SettingsHitTarget {
    Close,
    Search,
    Nav(SettingsSection),
    Row(usize),
    PreviewCard(usize, SettingsAction),
    RightLink,
}

/// Color tokens matching the crisp dark two-column reference screenshot while
/// remaining legible in light and monochrome/transparent terminals.
#[derive(Debug, Clone, Copy)]
pub struct SettingsPalette {
    pub canvas: Color,
    pub card: Color,
    pub border: Color,
    pub divider: Color,
    pub nav_active: Color,
    pub nav_active_fg: Color,
    pub nav_fg: Color,
    pub text: Color,
    pub desc: Color,
    pub dim: Color,
    pub accent_blue: Color,
    pub toggle_off: Color,
    pub toggle_thumb: Color,
    pub row_focus: Color,
    pub preview_border: Color,
    pub preview_border_active: Color,
    pub btn_bg: Color,
}

impl SettingsPalette {
    pub fn active() -> Self {
        let active_pal = theme::palette();
        if active_pal.bg_canvas == Color::Reset && active_pal.text_primary == Color::Reset {
            return Self {
                canvas: Color::Reset,
                card: Color::Reset,
                border: Color::Reset,
                divider: Color::Reset,
                nav_active: Color::Reset,
                nav_active_fg: Color::Reset,
                nav_fg: Color::Reset,
                text: Color::Reset,
                desc: Color::Reset,
                dim: Color::Reset,
                accent_blue: Color::Reset,
                toggle_off: Color::Reset,
                toggle_thumb: Color::Reset,
                row_focus: Color::Reset,
                preview_border: Color::Reset,
                preview_border_active: Color::Reset,
                btn_bg: Color::Reset,
            };
        }
        if theme::active_theme() == ThemeMode::Light {
            return Self {
                canvas: Color::Rgb(245, 245, 247),
                card: Color::Rgb(255, 255, 255),
                border: Color::Rgb(220, 222, 228),
                divider: Color::Rgb(234, 236, 240),
                nav_active: Color::Rgb(228, 230, 236),
                nav_active_fg: Color::Rgb(18, 18, 22),
                nav_fg: Color::Rgb(92, 96, 108),
                text: Color::Rgb(20, 22, 28),
                desc: Color::Rgb(104, 108, 120),
                dim: Color::Rgb(136, 140, 152),
                accent_blue: Color::Rgb(79, 110, 247),
                toggle_off: Color::Rgb(202, 206, 214),
                toggle_thumb: Color::Rgb(255, 255, 255),
                row_focus: Color::Rgb(238, 242, 252),
                preview_border: Color::Rgb(212, 216, 224),
                preview_border_active: Color::Rgb(79, 110, 247),
                btn_bg: Color::Rgb(234, 236, 242),
            };
        }
        let canvas = if theme::active_theme() == ThemeMode::Transparent {
            Color::Reset
        } else {
            Color::Rgb(17, 17, 19)
        };
        Self {
            canvas,
            card: Color::Rgb(24, 24, 27),
            border: Color::Rgb(42, 42, 48),
            divider: Color::Rgb(36, 36, 41),
            nav_active: Color::Rgb(46, 46, 51),
            nav_active_fg: Color::Rgb(245, 245, 248),
            nav_fg: Color::Rgb(158, 158, 166),
            text: Color::Rgb(238, 238, 242),
            desc: Color::Rgb(140, 140, 150),
            dim: Color::Rgb(112, 112, 122),
            accent_blue: Color::Rgb(79, 110, 247),
            toggle_off: Color::Rgb(46, 46, 52),
            toggle_thumb: Color::Rgb(246, 246, 250),
            row_focus: Color::Rgb(32, 33, 39),
            preview_border: Color::Rgb(48, 48, 56),
            preview_border_active: Color::Rgb(108, 112, 128),
            btn_bg: Color::Rgb(40, 40, 46),
        }
    }
}

/// Snapshot current live values from `Env` and `TuiState`.
pub(in crate::commands::chat) fn build_settings_snapshot(
    env: &Env<'_>,
    st: &TuiState,
) -> SettingsSnapshot {
    use super::actions::{feature_status_badge, format_approval_model_badge};
    use crate::commands::chat::commands::Feature;

    let cfg = &env.config;
    let image_fallback_badge = match (
        cfg.model.image_fallback_provider.as_deref(),
        cfg.model.image_fallback_model.as_deref(),
    ) {
        (Some(p), Some(m)) => format!("{p}/{m}"),
        _ => "None".to_string(),
    };
    SettingsSnapshot {
        theme: cfg.display.theme,
        theme_variant: cfg.display.theme_variant,
        block_limit: cfg.display.block_limit,
        auto_collapse: cfg.display.auto_collapse,
        auto_hide_thinking: cfg.display.auto_hide_thinking,
        mcp_badge: feature_status_badge(env, Feature::Mcp),
        mcp_on: env.feature_toggles.enabled(Feature::Mcp),
        skills_badge: feature_status_badge(env, Feature::Skills),
        skills_on: env.feature_toggles.enabled(Feature::Skills),
        memory_badge: feature_status_badge(env, Feature::Memory),
        memory_on: env.feature_toggles.enabled(Feature::Memory),
        notes_badge: feature_status_badge(env, Feature::Notes),
        notes_on: env.feature_toggles.enabled(Feature::Notes),
        memory_mode: cfg.memory.mode,
        memory_cards_per_turn: cfg.memory.cards_per_turn,
        approval_model_badge: format_approval_model_badge(env, st),
        image_fallback_badge,
        voice_enabled: cfg.voice.enabled,
        voice_provider: cfg.voice.provider.clone(),
        voice_name: cfg.voice.voice_name.clone(),
        voice_auto_send: cfg.voice.auto_send,
        voice_barge_in: cfg.voice.enable_barge_in,
        approval_level: env.approval_level(),
        approval_hard_deny: cfg.tools.approval == harness_core::ApprovalMode::Deny,
        update_available_label: st.update_status.as_ref().map(|u| u.latest_label()),
        current_version: crate::commands::update::CURRENT_DISPLAY.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn sample_snapshot() -> SettingsSnapshot {
        SettingsSnapshot {
            theme: ThemeMode::Dark,
            theme_variant: ThemeVariant::Default,
            block_limit: None,
            auto_collapse: true,
            auto_hide_thinking: false,
            mcp_badge: "ON".to_string(),
            mcp_on: true,
            skills_badge: "ON".to_string(),
            skills_on: true,
            memory_badge: "ON".to_string(),
            memory_on: true,
            notes_badge: "ON".to_string(),
            notes_on: true,
            memory_mode: MemoryMode::Session,
            memory_cards_per_turn: 12,
            approval_model_badge: "same as default".to_string(),
            image_fallback_badge: "None".to_string(),
            voice_enabled: false,
            voice_provider: "gemini".to_string(),
            voice_name: "Aoede".to_string(),
            voice_auto_send: false,
            voice_barge_in: true,
            approval_level: ApprovalLevel::Auto,
            approval_hard_deny: false,
            update_available_label: None,
            current_version: "0.4.77".to_string(),
        }
    }

    #[test]
    fn renders_full_screen_two_column_settings_layout() {
        let backend = TestBackend::new(110, 32);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut state = SettingsState::new(SettingsSection::Preferences, 0, sample_snapshot());
        let mut hit_boxes = Vec::new();
        terminal
            .draw(|frame| render_settings_screen(frame, frame.area(), &mut state, &mut hit_boxes))
            .expect("draw");
        let buf = terminal.backend().buffer();
        let all: String = (0..32)
            .map(|y| (0..110).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("Back to app"), "{all}");
        assert!(all.contains("Search"), "{all}");
        assert!(all.contains("Preferences"), "{all}");
        assert!(all.contains("General"), "{all}");
        assert!(all.contains("Display block limit"), "{all}");
        assert!(!hit_boxes.is_empty());
    }

    #[test]
    fn search_filters_across_sections() {
        let snap = sample_snapshot();
        let page = registry::build_page(SettingsSection::Preferences, &snap, "barge");
        assert_eq!(page.title, "Search results");
        assert_eq!(registry::page_row_count(&page), 1);
        assert_eq!(
            registry::page_row_at(&page, 0).map(|r| r.title.as_str()),
            Some("Barge-in interrupt")
        );
    }
}
