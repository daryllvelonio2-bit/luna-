//! Full-screen, modular TUI Settings screen modeled after the two-column
//! OpenCode-style layout:
//! - Left rail: `← Back to app`, live `Search`, grouped section navigation.
//! - Right pane: section header (`title`, `subtitle`, optional right action),
//!   section subheading, and rounded cards with thin row dividers, preview
//!   cards, inline dropdowns, tag pills, collapsible provider model lists, and
//!   rounded toggle switches.

pub(crate) mod input;
pub(crate) mod registry;
pub(crate) mod render;

use std::collections::HashSet;

use harness_core::{ApprovalLevel, MemoryMode, ThemeMode, ThemeVariant};
use harness_providers::{HeadlessDriver, RotationStrategy, WarmPool, WarmStatus};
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
    Providers,
    Models,
    Extensions,
    Memory,
    Voice,
    Socials,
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
            10 => (Self::Permissions, 1),
            11 => (Self::Models, 0),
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
            Self::Providers => "Providers",
            Self::Models => "Models",
            Self::Extensions => "Extensions",
            Self::Memory => "Memory",
            Self::Voice => "Voice",
            Self::Socials => "Socials",
            Self::Permissions => "Permissions",
            Self::About => "About",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Preferences => "Customize preferences, theme, and default behavior",
            Self::Appearance => "Tune terminal theme, color variant, and transcript density",
            Self::Shortcuts => "Keyboard and mouse bindings for the full-screen TUI",
            Self::Providers => "Connect and manage local CLI drivers and API providers",
            Self::Models => "Choose active models and expand providers to pick from lists",
            Self::Extensions => "Enable or disable MCP servers and installed skills",
            Self::Memory => "Control saved memory, workspace notes, and distillation",
            Self::Voice => "Configure voice mode, provider, auto-send, and barge-in",
            Self::Socials => "Connect optional accounts like GitHub",
            Self::Permissions => "Manage session approval level and safety behavior",
            Self::About => "Version details, updates, and full configuration summary",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Preferences => "⇄",
            Self::Appearance => "◐",
            Self::Shortcuts => "⇧",
            Self::Providers => "◈",
            Self::Models => "✦",
            Self::Extensions => "◫",
            Self::Memory => "◎",
            Self::Voice => "♪",
            Self::Socials => "♡",
            Self::Permissions => "⊘",
            Self::About => "ⓘ",
        }
    }
}

/// One connected API provider surfaced in `Settings → Providers`.
#[derive(Debug, Clone)]
pub struct ConnectedProviderEntry {
    pub id: String,
    pub display_name: String,
    pub account_count: usize,
    pub strategy: RotationStrategy,
    pub is_custom: bool,
}

/// One headless CLI driver entry surfaced in `Settings → Providers`.
#[derive(Debug, Clone)]
pub struct CliDriverEntry {
    pub driver: HeadlessDriver,
    pub installed: bool,
    pub status: WarmStatus,
    pub connected: bool,
}

/// One collapsible provider group inside `Settings → Models`.
#[derive(Debug, Clone)]
pub struct ProviderModelsGroup {
    pub id: String,
    pub display_name: String,
    pub icon: &'static str,
    pub is_cli: bool,
    pub warm_badge: Option<String>,
    pub models: Vec<String>,
}

/// GitHub connection state shown in `Settings → Socials`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubStatusBadge {
    Unknown,
    SignedIn(String),
    SignedOut,
    NotInstalled,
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
    pub current_provider: String,
    pub current_model: String,
    pub approval_model_badge: String,
    pub voice_enabled: bool,
    pub voice_provider: String,
    pub voice_name: String,
    pub voice_auto_send: bool,
    pub voice_barge_in: bool,
    pub approval_level: ApprovalLevel,
    pub approval_hard_deny: bool,
    pub update_available_label: Option<String>,
    pub current_version: String,
    pub github_status: GithubStatusBadge,
    pub cli_drivers: Vec<CliDriverEntry>,
    pub connected_providers: Vec<ConnectedProviderEntry>,
    pub model_groups: Vec<ProviderModelsGroup>,
}

/// Persistent UI state for `ActiveModal::Settings`.
#[derive(Debug, Clone)]
pub struct SettingsState {
    pub section: SettingsSection,
    pub focus: SettingsFocus,
    pub query: String,
    pub selected_row: usize,
    pub scroll: usize,
    pub expanded_providers: HashSet<String>,
    pub snapshot: SettingsSnapshot,
}

impl SettingsState {
    pub fn new(section: SettingsSection, selected_row: usize, snapshot: SettingsSnapshot) -> Self {
        let mut expanded_providers = HashSet::new();
        if !snapshot.current_provider.trim().is_empty() {
            expanded_providers.insert(snapshot.current_provider.clone());
        }
        Self {
            section,
            focus: SettingsFocus::Nav,
            query: String::new(),
            selected_row,
            scroll: 0,
            expanded_providers,
            snapshot,
        }
    }
}

/// One action triggered by clicking, pressing Enter/Space, or stepping `←`/`→`.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    ToggleVoiceEnabled,
    OpenVoiceMenu,
    ToggleVoiceAutoSend,
    ToggleVoiceBargeIn,
    CycleApprovalLevel,
    CheckOrDownloadUpdate,
    ViewSettingsSummary,
    // Providers & `/connect` actions
    ConnectCli(HeadlessDriver),
    WarmOrRestartCli(HeadlessDriver),
    ConnectApiProvider(String),
    ManageProvider(String),
    ImportOpenCode,
    ImportCodex,
    GithubSignIn,
    // Models collapsible group actions
    ToggleProviderModels(String),
    SelectModel(String, String),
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
    /// Action button / chevron row (`+ Connect`, `Download vX.Y.Z`, etc.).
    Action { label: String, emphasize: bool },
    /// Connected provider row with inline value + trailing `⋯` menu indicator.
    Manage { value: String },
    /// Collapsible provider group header row inside `Settings → Models`.
    GroupHeader {
        icon: &'static str,
        expanded: bool,
        badge: Option<String>,
    },
    /// Read-only display row (used for Shortcuts and Version).
    Info { value: String },
}

/// One row inside a rounded settings card.
#[derive(Debug, Clone)]
pub struct SettingsRowDef {
    pub title: String,
    pub tag: Option<String>,
    pub desc: String,
    pub kind: SettingsRowKind,
    pub action: SettingsAction,
    /// Optional separate action when stepping left/right (`←`/`→`).
    pub step_action: Option<SettingsAction>,
    /// Extra search keywords so queries find rows intuitively.
    pub keywords: &'static str,
    /// True when this row is a standalone collapsible header (outside a rounded card).
    pub standalone: bool,
    /// True when this row represents an active/selected item (subtle dot/accent).
    pub active: bool,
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
    pub show_inline_search: bool,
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
    pub tag_bg: Color,
    pub tag_fg: Color,
    pub ok_fg: Color,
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
                tag_bg: Color::Reset,
                tag_fg: Color::Reset,
                ok_fg: Color::Reset,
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
                tag_bg: Color::Rgb(232, 234, 240),
                tag_fg: Color::Rgb(78, 84, 98),
                ok_fg: Color::Rgb(22, 163, 74),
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
            tag_bg: Color::Rgb(38, 40, 48),
            tag_fg: Color::Rgb(166, 170, 182),
            ok_fg: Color::Rgb(74, 214, 128),
        }
    }
}

/// Build a live snapshot including async credential lookups, rotation strategies,
/// cached model lists, and local headless CLI detection.
pub(in crate::commands::chat) async fn build_settings_snapshot_async(
    env: &Env<'_>,
    st: &TuiState,
) -> SettingsSnapshot {
    let mut snap = build_settings_snapshot(env, st);
    let pool = WarmPool::global();

    // Detect local headless CLIs (`agy`, `claude`, `codex`)
    let mut cli_drivers = Vec::new();
    for det in harness_providers::detect_all_drivers() {
        let status = pool.status(det.driver);
        let connected = det.installed
            && (matches!(status, WarmStatus::Warm | WarmStatus::Warming)
                || env
                    .current_provider
                    .eq_ignore_ascii_case(det.driver.provider_id()));
        cli_drivers.push(CliDriverEntry {
            driver: det.driver,
            installed: det.installed,
            status,
            connected,
        });
    }

    // Read connected API providers from CredentialManager
    let mut connected_providers = Vec::new();
    for desc in harness_providers::get_provider_catalog() {
        if HeadlessDriver::from_provider_id(&desc.id).is_some() {
            continue;
        }
        let creds = env.cred_manager.get_credentials(&desc.id).await;
        if !creds.is_empty() {
            let strategy = env.cred_manager.get_rotation_strategy(&desc.id).await;
            connected_providers.push(ConnectedProviderEntry {
                id: desc.id,
                display_name: desc.display_name,
                account_count: creds.len(),
                strategy,
                is_custom: false,
            });
        }
    }
    for id in env.config.providers.keys() {
        if connected_providers.iter().any(|p| p.id == *id)
            || HeadlessDriver::from_provider_id(id).is_some()
            || harness_providers::is_removed_legacy_provider(
                id,
                env.config
                    .providers
                    .get(id)
                    .and_then(|o| o.base_url.as_deref()),
            )
        {
            continue;
        }
        let creds = env.cred_manager.get_credentials(id).await;
        if !creds.is_empty() {
            let strategy = env.cred_manager.get_rotation_strategy(id).await;
            connected_providers.push(ConnectedProviderEntry {
                id: id.clone(),
                display_name: id.clone(),
                account_count: creds.len(),
                strategy,
                is_custom: true,
            });
        }
    }

    // Build collapsible provider model groups (CLIs first, then connected API providers)
    let cached = env.discovery.cached_models_snapshot();
    let mut model_groups = Vec::new();
    for cli in &cli_drivers {
        if cli.installed {
            let models: Vec<String> = pool
                .discovered_models(cli.driver)
                .or_else(|| cached.get(cli.driver.provider_id()).cloned())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| {
                    cli.driver
                        .default_models()
                        .iter()
                        .map(|m| m.to_string())
                        .collect()
                });
            if pool.discovered_models(cli.driver).is_none() && cli.driver == HeadlessDriver::Agy {
                let d = cli.driver;
                tokio::spawn(async move {
                    let _ = harness_providers::fetch_driver_models(d).await;
                });
            }
            model_groups.push(ProviderModelsGroup {
                id: cli.driver.provider_id().to_string(),
                display_name: cli.driver.display_name().to_string(),
                icon: cli_icon(cli.driver),
                is_cli: true,
                warm_badge: Some(cli.status.badge().to_string()),
                models,
            });
        }
    }
    for prov in &connected_providers {
        let mut models = cached.get(&prov.id).cloned().unwrap_or_default();
        if models.is_empty() {
            let def = harness_providers::get_default_model(&prov.id);
            if !def.is_empty() {
                models.push(def.to_string());
            }
        }
        model_groups.push(ProviderModelsGroup {
            id: prov.id.clone(),
            display_name: prov.display_name.clone(),
            icon: "◉",
            is_cli: false,
            warm_badge: None,
            models,
        });
    }

    snap.cli_drivers = cli_drivers;
    snap.connected_providers = connected_providers;
    snap.model_groups = model_groups;
    snap.github_status = match crate::commands::github::status().await {
        crate::commands::github::GhStatus::LoggedIn { login } => GithubStatusBadge::SignedIn(login),
        crate::commands::github::GhStatus::LoggedOut => GithubStatusBadge::SignedOut,
        crate::commands::github::GhStatus::NotInstalled => GithubStatusBadge::NotInstalled,
    };
    snap
}

pub(crate) fn cli_icon(driver: HeadlessDriver) -> &'static str {
    match driver {
        HeadlessDriver::Agy => "◆",
        HeadlessDriver::Claude => "✳",
        HeadlessDriver::Codex => "◎",
    }
}

/// Snapshot current live values from `Env` and `TuiState` synchronously.
/// Preserves the existing provider/model lists from an open Settings modal.
pub(in crate::commands::chat) fn build_settings_snapshot(
    env: &Env<'_>,
    st: &TuiState,
) -> SettingsSnapshot {
    use super::actions::{feature_status_badge, format_approval_model_badge};
    use crate::commands::chat::commands::Feature;

    let (prev_cli, prev_conn, prev_groups, prev_github) = match &st.modal {
        super::state::ActiveModal::Settings(s) => (
            s.snapshot.cli_drivers.clone(),
            s.snapshot.connected_providers.clone(),
            s.snapshot.model_groups.clone(),
            s.snapshot.github_status.clone(),
        ),
        _ => (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            GithubStatusBadge::Unknown,
        ),
    };

    let cfg = &env.config;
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
        current_provider: env.current_provider.clone(),
        current_model: env.current_model.clone(),
        approval_model_badge: format_approval_model_badge(env, st),
        voice_enabled: cfg.voice.enabled,
        voice_provider: cfg.voice.provider.clone(),
        voice_name: cfg.voice.voice_name.clone(),
        voice_auto_send: cfg.voice.auto_send,
        voice_barge_in: cfg.voice.enable_barge_in,
        approval_level: env.approval_level(),
        approval_hard_deny: cfg.tools.approval == harness_core::ApprovalMode::Deny,
        update_available_label: st.update_status.as_ref().map(|u| u.latest_label()),
        current_version: crate::commands::update::CURRENT_DISPLAY.to_string(),
        github_status: prev_github,
        cli_drivers: prev_cli,
        connected_providers: prev_conn,
        model_groups: prev_groups,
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
            current_provider: "codex-cli".to_string(),
            current_model: "gpt-5-codex".to_string(),
            approval_model_badge: "same as default".to_string(),
            voice_enabled: false,
            voice_provider: "gemini".to_string(),
            voice_name: "Aoede".to_string(),
            voice_auto_send: false,
            voice_barge_in: true,
            approval_level: ApprovalLevel::Auto,
            approval_hard_deny: false,
            update_available_label: None,
            current_version: "0.4.78".to_string(),
            github_status: GithubStatusBadge::SignedOut,
            cli_drivers: vec![
                CliDriverEntry {
                    driver: HeadlessDriver::Agy,
                    installed: true,
                    status: WarmStatus::Idle,
                    connected: false,
                },
                CliDriverEntry {
                    driver: HeadlessDriver::Claude,
                    installed: false,
                    status: WarmStatus::NotInstalled,
                    connected: false,
                },
                CliDriverEntry {
                    driver: HeadlessDriver::Codex,
                    installed: true,
                    status: WarmStatus::Warm,
                    connected: true,
                },
            ],
            connected_providers: vec![ConnectedProviderEntry {
                id: "nvidia".to_string(),
                display_name: "Nvidia".to_string(),
                account_count: 1,
                strategy: RotationStrategy::RoundRobin,
                is_custom: false,
            }],
            model_groups: vec![ProviderModelsGroup {
                id: "codex-cli".to_string(),
                display_name: "Codex CLI".to_string(),
                icon: "◎",
                is_cli: true,
                warm_badge: Some("Warm".to_string()),
                models: vec!["gpt-5-codex".to_string(), "o3".to_string()],
            }],
        }
    }

    fn render_to_string(state: &mut SettingsState) -> String {
        let backend = TestBackend::new(112, 34);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut hit_boxes = Vec::new();
        terminal
            .draw(|frame| render_settings_screen(frame, frame.area(), state, &mut hit_boxes))
            .expect("draw");
        let buf = terminal.backend().buffer();
        (0..34)
            .map(|y| (0..112).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn renders_full_screen_two_column_settings_layout() {
        let mut state = SettingsState::new(SettingsSection::Preferences, 0, sample_snapshot());
        let all = render_to_string(&mut state);
        assert!(all.contains("Back to app"), "{all}");
        assert!(all.contains("Search"), "{all}");
        assert!(all.contains("Preferences"), "{all}");
        assert!(all.contains("Providers"), "{all}");
        assert!(all.contains("General"), "{all}");
    }

    #[test]
    fn renders_providers_with_connected_and_popular_headless_clis() {
        let mut state = SettingsState::new(SettingsSection::Providers, 0, sample_snapshot());
        let all = render_to_string(&mut state);
        assert!(all.contains("Connected providers"), "{all}");
        assert!(all.contains("Popular providers"), "{all}");
        assert!(all.contains("Antigravity CLI"), "{all}");
        assert!(all.contains("Claude Code CLI"), "{all}");
        assert!(all.contains("Codex CLI"), "{all}");
        assert!(all.contains("Nvidia"), "{all}");
    }

    #[test]
    fn renders_collapsible_models_groups() {
        let mut state = SettingsState::new(SettingsSection::Models, 0, sample_snapshot());
        let all = render_to_string(&mut state);
        assert!(all.contains("Search models"), "{all}");
        assert!(all.contains("Codex CLI"), "{all}");
        assert!(all.contains("gpt-5-codex"), "{all}");
    }

    #[test]
    fn search_filters_across_sections() {
        let snap = sample_snapshot();
        let empty = HashSet::new();
        let page = registry::build_page(SettingsSection::Preferences, &snap, "barge", &empty);
        assert_eq!(page.title, "Search results");
        assert_eq!(registry::page_row_count(&page), 1);
        assert_eq!(
            registry::page_row_at(&page, 0).map(|r| r.title.as_str()),
            Some("Barge-in interrupt")
        );
    }
}
