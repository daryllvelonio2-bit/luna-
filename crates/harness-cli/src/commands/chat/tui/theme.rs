//! Visual tokens, colors, and formatting helpers matching OpenCode's TUI design.

use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

use harness_core::{ThemeMode, ThemeVariant};
use ratatui::style::Color;

/// Complete color palette for the full-screen TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub bg_canvas: Color,
    pub bg_surface: Color,
    pub bg_elevated: Color,
    pub bg_code: Color,
    pub bg_selected: Color,
    pub bg_selection: Color,
    pub bg_approval: Color,
    pub bg_approval_selected: Color,
    pub border_subtle: Color,
    pub accent_coral: Color,
    pub accent_plan: Color,
    pub accent_auto: Color,
    pub text_primary: Color,
    pub text_muted: Color,
    pub text_dim: Color,
    pub logo_gray: Color,
    pub green_ok: Color,
    pub red_err: Color,
    pub yellow_warn: Color,
    pub cyan_link: Color,
    pub code_inline: Color,
    pub code_keyword: Color,
    pub code_string: Color,
    pub code_number: Color,
    pub code_comment: Color,
    pub code_function: Color,
    pub code_key: Color,
    pub note_accent: Color,
    pub scanner_trail: [Color; 3],
    /// Background tint behind diff addition lines (paired with `text_primary`).
    pub diff_add_bg: Color,
    /// Background tint behind diff deletion lines (paired with `text_primary`).
    pub diff_del_bg: Color,
    // ---- Colourful-variant semantic slots ---------------------------------
    // Under `ThemeVariant::Default` every slot below aliases the colour the
    // surface already used, so the shipped look is pixel-identical. The
    // Colourful palettes override them; views only ever call the accessors.
    /// Assistant reply label/rail accent.
    pub reply_accent: Color,
    /// Thinking block label/rail accent.
    pub thinking_accent: Color,
    /// Tool-call category accents (header glyph + card rail).
    pub tool_read_accent: Color,
    pub tool_write_accent: Color,
    pub tool_exec_accent: Color,
    pub tool_search_accent: Color,
    pub tool_agent_accent: Color,
    pub tool_generic_accent: Color,
    /// Todo status colours (done / in-progress / pending glyphs + changed row).
    pub todo_done: Color,
    pub todo_active: Color,
    pub todo_pending: Color,
    /// Mid-turn steer / redirect card accent.
    pub steer_accent: Color,
    /// Background-job notice accent.
    pub job_accent: Color,
    /// Subagent lifecycle accent.
    pub subagent_accent: Color,
    /// Markdown structure: headings by level and blockquote bar/text.
    pub heading_h1: Color,
    pub heading_h2: Color,
    pub heading_h3: Color,
    pub quote_accent: Color,
    /// Picker selection: highlighted row pair + animated tick sweep stops.
    pub picker_selected_bg: Color,
    pub picker_selected_fg: Color,
    pub picker_sweep: [Color; 3],
}

pub const DARK_PALETTE: ThemePalette = ThemePalette {
    bg_canvas: Color::Rgb(5, 5, 7),
    bg_surface: Color::Rgb(15, 16, 20),
    bg_elevated: Color::Rgb(21, 23, 29),
    bg_code: Color::Rgb(10, 11, 14),
    bg_selected: Color::Rgb(26, 29, 38),
    bg_selection: Color::Rgb(38, 48, 72),
    bg_approval: Color::Rgb(26, 20, 12),
    bg_approval_selected: Color::Rgb(56, 42, 18),
    border_subtle: Color::Rgb(46, 50, 62),
    accent_coral: Color::Rgb(255, 116, 72),
    accent_plan: Color::Rgb(86, 168, 255),
    accent_auto: Color::Rgb(250, 188, 72),
    text_primary: Color::Rgb(246, 247, 250),
    text_muted: Color::Rgb(158, 166, 182),
    text_dim: Color::Rgb(128, 136, 152),
    logo_gray: Color::Rgb(152, 160, 176),
    green_ok: Color::Rgb(74, 214, 128),
    red_err: Color::Rgb(248, 92, 108),
    yellow_warn: Color::Rgb(245, 196, 88),
    cyan_link: Color::Rgb(82, 196, 246),
    code_inline: Color::Rgb(250, 188, 72),
    code_keyword: Color::Rgb(214, 126, 248),
    code_string: Color::Rgb(136, 214, 128),
    code_number: Color::Rgb(246, 190, 96),
    code_comment: Color::Rgb(118, 126, 144),
    code_function: Color::Rgb(92, 182, 255),
    code_key: Color::Rgb(72, 206, 220),
    note_accent: Color::Rgb(224, 134, 248),
    scanner_trail: [
        Color::Rgb(196, 82, 50),
        Color::Rgb(118, 48, 32),
        Color::Rgb(60, 26, 18),
    ],
    diff_add_bg: Color::Rgb(16, 84, 38),
    diff_del_bg: Color::Rgb(96, 28, 36),
    reply_accent: Color::Rgb(255, 116, 72),
    thinking_accent: Color::Rgb(255, 116, 72),
    tool_read_accent: Color::Rgb(82, 196, 246),
    tool_write_accent: Color::Rgb(74, 214, 128),
    tool_exec_accent: Color::Rgb(255, 116, 72),
    tool_search_accent: Color::Rgb(72, 206, 220),
    tool_agent_accent: Color::Rgb(224, 134, 248),
    tool_generic_accent: Color::Rgb(158, 166, 182),
    todo_done: Color::Rgb(74, 214, 128),
    todo_active: Color::Rgb(245, 196, 88),
    todo_pending: Color::Rgb(128, 136, 152),
    steer_accent: Color::Rgb(82, 196, 246),
    job_accent: Color::Rgb(245, 196, 88),
    subagent_accent: Color::Rgb(224, 134, 248),
    heading_h1: Color::Rgb(255, 116, 72),
    heading_h2: Color::Rgb(250, 188, 72),
    heading_h3: Color::Rgb(246, 247, 250),
    quote_accent: Color::Rgb(158, 166, 182),
    picker_selected_bg: Color::Rgb(30, 34, 46),
    picker_selected_fg: Color::Rgb(246, 247, 250),
    picker_sweep: [
        Color::Rgb(196, 82, 50),
        Color::Rgb(118, 48, 32),
        Color::Rgb(60, 26, 18),
    ],
};

/// Monochrome palette for `NO_COLOR` / `TERM=dumb`: every fg/bg is
/// `Reset`, so hierarchy survives on bold/reverse alone and no RGB is
/// ever emitted.
pub const MONO_PALETTE: ThemePalette = ThemePalette {
    bg_canvas: Color::Reset,
    bg_surface: Color::Reset,
    bg_elevated: Color::Reset,
    bg_code: Color::Reset,
    bg_selected: Color::Reset,
    bg_selection: Color::Reset,
    bg_approval: Color::Reset,
    bg_approval_selected: Color::Reset,
    border_subtle: Color::Reset,
    accent_coral: Color::Reset,
    accent_plan: Color::Reset,
    accent_auto: Color::Reset,
    text_primary: Color::Reset,
    text_muted: Color::Reset,
    text_dim: Color::Reset,
    logo_gray: Color::Reset,
    green_ok: Color::Reset,
    red_err: Color::Reset,
    yellow_warn: Color::Reset,
    cyan_link: Color::Reset,
    code_inline: Color::Reset,
    code_keyword: Color::Reset,
    code_string: Color::Reset,
    code_number: Color::Reset,
    code_comment: Color::Reset,
    code_function: Color::Reset,
    code_key: Color::Reset,
    note_accent: Color::Reset,
    scanner_trail: [Color::Reset, Color::Reset, Color::Reset],
    diff_add_bg: Color::Reset,
    diff_del_bg: Color::Reset,
    reply_accent: Color::Reset,
    thinking_accent: Color::Reset,
    tool_read_accent: Color::Reset,
    tool_write_accent: Color::Reset,
    tool_exec_accent: Color::Reset,
    tool_search_accent: Color::Reset,
    tool_agent_accent: Color::Reset,
    tool_generic_accent: Color::Reset,
    todo_done: Color::Reset,
    todo_active: Color::Reset,
    todo_pending: Color::Reset,
    steer_accent: Color::Reset,
    job_accent: Color::Reset,
    subagent_accent: Color::Reset,
    heading_h1: Color::Reset,
    heading_h2: Color::Reset,
    heading_h3: Color::Reset,
    quote_accent: Color::Reset,
    picker_selected_bg: Color::Reset,
    picker_selected_fg: Color::Reset,
    picker_sweep: [Color::Reset, Color::Reset, Color::Reset],
};

pub const LIGHT_PALETTE: ThemePalette = ThemePalette {
    bg_canvas: Color::Rgb(252, 252, 254),
    bg_surface: Color::Rgb(236, 239, 245),
    bg_elevated: Color::Rgb(244, 246, 250),
    bg_code: Color::Rgb(230, 234, 242),
    bg_selected: Color::Rgb(204, 214, 234),
    bg_selection: Color::Rgb(166, 196, 242),
    bg_approval: Color::Rgb(254, 244, 224),
    bg_approval_selected: Color::Rgb(245, 222, 174),
    border_subtle: Color::Rgb(166, 174, 190),
    accent_coral: Color::Rgb(198, 62, 24),
    accent_plan: Color::Rgb(24, 92, 188),
    accent_auto: Color::Rgb(164, 96, 0),
    text_primary: Color::Rgb(12, 14, 18),
    text_muted: Color::Rgb(66, 72, 86),
    // WCAG: previous (106,114,128) read 4.21:1 on light surface (fails
    // 4.5:1). (92,98,112) reads ~5.3:1 while staying dimmer than muted.
    text_dim: Color::Rgb(92, 98, 112),
    logo_gray: Color::Rgb(92, 98, 112),
    green_ok: Color::Rgb(18, 122, 54),
    red_err: Color::Rgb(188, 28, 44),
    yellow_warn: Color::Rgb(154, 92, 0),
    cyan_link: Color::Rgb(12, 104, 168),
    code_inline: Color::Rgb(160, 74, 4),
    code_keyword: Color::Rgb(132, 34, 168),
    code_string: Color::Rgb(22, 116, 48),
    code_number: Color::Rgb(156, 82, 0),
    code_comment: Color::Rgb(92, 98, 112),
    code_function: Color::Rgb(18, 90, 176),
    code_key: Color::Rgb(8, 114, 130),
    note_accent: Color::Rgb(132, 34, 168),
    scanner_trail: [
        Color::Rgb(208, 108, 76),
        Color::Rgb(218, 152, 130),
        Color::Rgb(228, 192, 180),
    ],
    diff_add_bg: Color::Rgb(196, 236, 206),
    diff_del_bg: Color::Rgb(247, 206, 212),
    reply_accent: Color::Rgb(198, 62, 24),
    thinking_accent: Color::Rgb(198, 62, 24),
    tool_read_accent: Color::Rgb(12, 104, 168),
    tool_write_accent: Color::Rgb(18, 122, 54),
    tool_exec_accent: Color::Rgb(198, 62, 24),
    tool_search_accent: Color::Rgb(8, 114, 130),
    tool_agent_accent: Color::Rgb(132, 34, 168),
    tool_generic_accent: Color::Rgb(66, 72, 86),
    todo_done: Color::Rgb(18, 122, 54),
    todo_active: Color::Rgb(154, 92, 0),
    todo_pending: Color::Rgb(92, 98, 112),
    steer_accent: Color::Rgb(12, 104, 168),
    job_accent: Color::Rgb(154, 92, 0),
    subagent_accent: Color::Rgb(132, 34, 168),
    heading_h1: Color::Rgb(198, 62, 24),
    heading_h2: Color::Rgb(164, 96, 0),
    heading_h3: Color::Rgb(12, 14, 18),
    quote_accent: Color::Rgb(66, 72, 86),
    picker_selected_bg: Color::Rgb(204, 214, 234),
    picker_selected_fg: Color::Rgb(12, 14, 18),
    picker_sweep: [
        Color::Rgb(208, 108, 76),
        Color::Rgb(218, 152, 130),
        Color::Rgb(228, 192, 180),
    ],
};

/// Dark accents and no painted background: every full-area surface is [`Color::Reset`], so the
/// terminal's own background (a translucent or image-backed profile) shows through instead of the
/// charcoal canvas. Only the small selection surfaces keep a real color — a highlight drawn as
/// `Reset` would be invisible.
pub const TRANSPARENT_PALETTE: ThemePalette = ThemePalette {
    bg_canvas: Color::Reset,
    bg_surface: Color::Reset,
    bg_elevated: Color::Reset,
    bg_code: Color::Reset,
    bg_selected: Color::Rgb(28, 31, 40),
    bg_selection: Color::Rgb(42, 54, 82),
    bg_approval: Color::Reset,
    bg_approval_selected: Color::Rgb(56, 42, 18),
    border_subtle: Color::Rgb(96, 102, 120),
    accent_coral: Color::Rgb(255, 116, 72),
    accent_plan: Color::Rgb(86, 168, 255),
    accent_auto: Color::Rgb(250, 188, 72),
    text_primary: Color::Rgb(246, 247, 250),
    text_muted: Color::Rgb(158, 166, 182),
    text_dim: Color::Rgb(128, 136, 152),
    logo_gray: Color::Rgb(152, 160, 176),
    green_ok: Color::Rgb(74, 214, 128),
    red_err: Color::Rgb(248, 92, 108),
    yellow_warn: Color::Rgb(245, 196, 88),
    cyan_link: Color::Rgb(82, 196, 246),
    code_inline: Color::Rgb(250, 188, 72),
    code_keyword: Color::Rgb(214, 126, 248),
    code_string: Color::Rgb(136, 214, 128),
    code_number: Color::Rgb(246, 190, 96),
    code_comment: Color::Rgb(118, 126, 144),
    code_function: Color::Rgb(92, 182, 255),
    code_key: Color::Rgb(72, 206, 220),
    note_accent: Color::Rgb(224, 134, 248),
    scanner_trail: [
        Color::Rgb(196, 82, 50),
        Color::Rgb(118, 48, 32),
        Color::Rgb(60, 26, 18),
    ],
    diff_add_bg: Color::Rgb(16, 84, 38),
    diff_del_bg: Color::Rgb(96, 28, 36),
    reply_accent: Color::Rgb(255, 116, 72),
    thinking_accent: Color::Rgb(255, 116, 72),
    tool_read_accent: Color::Rgb(82, 196, 246),
    tool_write_accent: Color::Rgb(74, 214, 128),
    tool_exec_accent: Color::Rgb(255, 116, 72),
    tool_search_accent: Color::Rgb(72, 206, 220),
    tool_agent_accent: Color::Rgb(224, 134, 248),
    tool_generic_accent: Color::Rgb(158, 166, 182),
    todo_done: Color::Rgb(74, 214, 128),
    todo_active: Color::Rgb(245, 196, 88),
    todo_pending: Color::Rgb(128, 136, 152),
    steer_accent: Color::Rgb(82, 196, 246),
    job_accent: Color::Rgb(245, 196, 88),
    subagent_accent: Color::Rgb(224, 134, 248),
    heading_h1: Color::Rgb(255, 116, 72),
    heading_h2: Color::Rgb(250, 188, 72),
    heading_h3: Color::Rgb(246, 247, 250),
    quote_accent: Color::Rgb(158, 166, 182),
    picker_selected_bg: Color::Rgb(30, 34, 46),
    picker_selected_fg: Color::Rgb(246, 247, 250),
    picker_sweep: [
        Color::Rgb(196, 82, 50),
        Color::Rgb(118, 48, 32),
        Color::Rgb(60, 26, 18),
    ],
};

static ACTIVE_THEME: AtomicU8 = AtomicU8::new(0);
static ACTIVE_VARIANT: AtomicU8 = AtomicU8::new(0);

/// `NO_COLOR` (any value, per spec) or `TERM=dumb` requests the mono
/// palette. Checked once and cached: env vars do not change mid-run.
pub(crate) fn mono_requested() -> bool {
    static MONO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MONO.get_or_init(|| {
        std::env::var_os("NO_COLOR").is_some() || std::env::var("TERM").is_ok_and(|t| t == "dumb")
    })
}

pub fn set_active_theme(mode: ThemeMode, variant: ThemeVariant) {
    ACTIVE_THEME.store(mode.index() as u8, Ordering::Relaxed);
    ACTIVE_VARIANT.store(variant.index() as u8, Ordering::Relaxed);
}

pub fn active_theme() -> ThemeMode {
    ThemeMode::from_index(ACTIVE_THEME.load(Ordering::Relaxed) as usize)
}

pub fn active_variant() -> ThemeVariant {
    ThemeVariant::from_index(ACTIVE_VARIANT.load(Ordering::Relaxed) as usize)
}

/// Colourful semantic overrides applied over a mode's base palette: surfaces
/// and accents keep their hue family, semantic slots get saturated, distinct
/// colours. `Default` palettes never pass through here.
const fn colourful_semantics(mut p: ThemePalette) -> ThemePalette {
    // Reply / thinking get their own identities instead of sharing coral.
    p.reply_accent = Color::Rgb(126, 231, 135);
    p.thinking_accent = Color::Rgb(180, 140, 255);
    p.tool_read_accent = Color::Rgb(82, 196, 246);
    p.tool_write_accent = Color::Rgb(74, 214, 128);
    p.tool_exec_accent = Color::Rgb(255, 116, 72);
    p.tool_search_accent = Color::Rgb(72, 206, 220);
    p.tool_agent_accent = Color::Rgb(224, 134, 248);
    p.tool_generic_accent = Color::Rgb(250, 188, 72);
    p.todo_done = Color::Rgb(74, 214, 128);
    p.todo_active = Color::Rgb(255, 184, 72);
    p.todo_pending = Color::Rgb(140, 150, 170);
    p.steer_accent = Color::Rgb(82, 196, 246);
    p.job_accent = Color::Rgb(250, 188, 72);
    p.subagent_accent = Color::Rgb(224, 134, 248);
    p.heading_h1 = Color::Rgb(255, 116, 72);
    p.heading_h2 = Color::Rgb(126, 231, 135);
    p.heading_h3 = Color::Rgb(82, 196, 246);
    p.quote_accent = Color::Rgb(180, 140, 255);
    p.picker_selected_bg = Color::Rgb(38, 48, 72);
    p.picker_selected_fg = Color::Rgb(255, 255, 255);
    p.picker_sweep = [
        Color::Rgb(255, 116, 72),
        Color::Rgb(250, 188, 72),
        Color::Rgb(82, 196, 246),
    ];
    p
}

/// Dark + Colourful: saturated semantics on the shipped dark surfaces.
pub const DARK_COLOURFUL_PALETTE: ThemePalette = colourful_semantics(DARK_PALETTE);

/// Transparent + Colourful: dark semantics, still no painted surfaces.
pub const TRANSPARENT_COLOURFUL_PALETTE: ThemePalette = colourful_semantics(TRANSPARENT_PALETTE);

/// Light + Colourful: deep, saturated semantics that stay legible on light
/// surfaces (a dark-mode spectrum would fail contrast here).
pub const LIGHT_COLOURFUL_PALETTE: ThemePalette = {
    let mut p = LIGHT_PALETTE;
    p.reply_accent = Color::Rgb(14, 116, 44);
    p.thinking_accent = Color::Rgb(109, 40, 217);
    p.tool_read_accent = Color::Rgb(12, 104, 168);
    p.tool_write_accent = Color::Rgb(18, 122, 54);
    p.tool_exec_accent = Color::Rgb(198, 62, 24);
    p.tool_search_accent = Color::Rgb(8, 114, 130);
    p.tool_agent_accent = Color::Rgb(162, 28, 175);
    p.tool_generic_accent = Color::Rgb(154, 92, 0);
    p.todo_done = Color::Rgb(18, 122, 54);
    p.todo_active = Color::Rgb(180, 83, 9);
    p.todo_pending = Color::Rgb(92, 98, 112);
    p.steer_accent = Color::Rgb(12, 104, 168);
    p.job_accent = Color::Rgb(154, 92, 0);
    p.subagent_accent = Color::Rgb(162, 28, 175);
    p.heading_h1 = Color::Rgb(198, 62, 24);
    p.heading_h2 = Color::Rgb(14, 116, 44);
    p.heading_h3 = Color::Rgb(12, 104, 168);
    p.quote_accent = Color::Rgb(109, 40, 217);
    p.picker_selected_bg = Color::Rgb(59, 91, 219);
    p.picker_selected_fg = Color::Rgb(255, 255, 255);
    p.picker_sweep = [
        Color::Rgb(198, 62, 24),
        Color::Rgb(154, 92, 0),
        Color::Rgb(12, 104, 168),
    ];
    p
};

#[inline]
pub fn palette_for(mode: ThemeMode, variant: ThemeVariant) -> ThemePalette {
    if mono_requested() {
        return MONO_PALETTE;
    }
    let base = match (mode, variant) {
        (ThemeMode::Light, ThemeVariant::Colourful) => LIGHT_COLOURFUL_PALETTE,
        (ThemeMode::Transparent, ThemeVariant::Colourful) => TRANSPARENT_COLOURFUL_PALETTE,
        (ThemeMode::Dark, ThemeVariant::Colourful) => DARK_COLOURFUL_PALETTE,
        (ThemeMode::Light, ThemeVariant::Default) => LIGHT_PALETTE,
        (ThemeMode::Transparent, ThemeVariant::Default) => TRANSPARENT_PALETTE,
        (ThemeMode::Dark, ThemeVariant::Default) => DARK_PALETTE,
    };
    super::appearance::current().apply_palette(mode, variant, base)
}

#[inline]
pub fn palette() -> ThemePalette {
    palette_for(active_theme(), active_variant())
}

#[inline]
pub fn bg_canvas() -> Color {
    palette().bg_canvas
}
#[inline]
pub fn bg_surface() -> Color {
    palette().bg_surface
}
#[inline]
pub fn bg_elevated() -> Color {
    palette().bg_elevated
}
#[inline]
pub fn bg_code() -> Color {
    palette().bg_code
}
#[inline]
pub fn bg_selected() -> Color {
    palette().bg_selected
}
#[inline]
pub fn bg_selection() -> Color {
    palette().bg_selection
}
#[inline]
pub fn bg_approval() -> Color {
    palette().bg_approval
}
#[inline]
pub fn bg_approval_selected() -> Color {
    palette().bg_approval_selected
}
#[inline]
pub fn border_subtle() -> Color {
    palette().border_subtle
}
#[inline]
pub fn accent_coral() -> Color {
    palette().accent_coral
}
#[inline]
pub fn accent_plan() -> Color {
    palette().accent_plan
}
#[inline]
pub fn accent_auto() -> Color {
    palette().accent_auto
}
#[inline]
pub fn text_primary() -> Color {
    palette().text_primary
}
#[inline]
pub fn text_muted() -> Color {
    palette().text_muted
}
#[inline]
pub fn text_dim() -> Color {
    palette().text_dim
}
#[inline]
pub fn logo_gray() -> Color {
    palette().logo_gray
}
#[inline]
pub fn green_ok() -> Color {
    palette().green_ok
}
#[inline]
pub fn red_err() -> Color {
    palette().red_err
}
#[inline]
pub fn yellow_warn() -> Color {
    palette().yellow_warn
}
#[inline]
pub fn cyan_link() -> Color {
    palette().cyan_link
}
#[inline]
pub fn code_inline() -> Color {
    palette().code_inline
}
#[inline]
pub fn code_keyword() -> Color {
    palette().code_keyword
}
#[inline]
pub fn code_string() -> Color {
    palette().code_string
}
#[inline]
pub fn code_number() -> Color {
    palette().code_number
}
#[inline]
pub fn code_comment() -> Color {
    palette().code_comment
}
#[inline]
pub fn code_function() -> Color {
    palette().code_function
}
#[inline]
pub fn code_key() -> Color {
    palette().code_key
}
#[inline]
pub fn note_accent() -> Color {
    palette().note_accent
}
#[inline]
pub fn diff_add_bg() -> Color {
    palette().diff_add_bg
}
#[inline]
pub fn diff_del_bg() -> Color {
    palette().diff_del_bg
}
#[inline]
pub fn reply_accent() -> Color {
    palette().reply_accent
}
#[inline]
pub fn thinking_accent() -> Color {
    palette().thinking_accent
}
#[inline]
pub fn tool_read_accent() -> Color {
    palette().tool_read_accent
}
#[inline]
pub fn tool_write_accent() -> Color {
    palette().tool_write_accent
}
#[inline]
pub fn tool_exec_accent() -> Color {
    palette().tool_exec_accent
}
#[inline]
pub fn tool_search_accent() -> Color {
    palette().tool_search_accent
}
#[inline]
pub fn tool_agent_accent() -> Color {
    palette().tool_agent_accent
}
#[inline]
pub fn tool_generic_accent() -> Color {
    palette().tool_generic_accent
}
#[inline]
pub fn todo_done() -> Color {
    palette().todo_done
}
#[inline]
pub fn todo_active() -> Color {
    palette().todo_active
}
#[inline]
pub fn todo_pending() -> Color {
    palette().todo_pending
}
#[inline]
pub fn todo_status_color(status: harness_core::tools::todo::TodoStatus) -> Color {
    match status {
        harness_core::tools::todo::TodoStatus::Done => todo_done(),
        harness_core::tools::todo::TodoStatus::InProgress => todo_active(),
        harness_core::tools::todo::TodoStatus::Pending => todo_pending(),
    }
}
#[inline]
pub fn steer_accent() -> Color {
    palette().steer_accent
}
#[inline]
pub fn job_accent() -> Color {
    palette().job_accent
}
#[inline]
pub fn subagent_accent() -> Color {
    palette().subagent_accent
}
#[inline]
pub fn heading_h1() -> Color {
    palette().heading_h1
}
#[inline]
pub fn heading_h2() -> Color {
    palette().heading_h2
}
#[inline]
pub fn heading_h3() -> Color {
    palette().heading_h3
}
#[inline]
pub fn quote_accent() -> Color {
    palette().quote_accent
}
#[inline]
pub fn picker_selected_bg() -> Color {
    palette().picker_selected_bg
}
#[inline]
pub fn picker_selected_fg() -> Color {
    palette().picker_selected_fg
}
#[inline]
pub fn picker_sweep_color(dist: usize) -> Color {
    let sweep = palette().picker_sweep;
    match dist {
        0 => sweep[0],
        1 => sweep[1],
        _ => sweep[2],
    }
}

/// Accent for a tool by category: reads/searches cool, writes green, exec
/// coral, subagents magenta. Under `Default` this still resolves through the
/// palette (aliased to the previous per-surface colours), so views never
/// hardcode a category colour.
pub fn tool_accent(tool_name: &str) -> Color {
    match tool_name {
        "read_file" | "view_image" | "list_files" | "fetch" | "web_fetch" => tool_read_accent(),
        "search_files" | "web_search" | "grep" | "search" => tool_search_accent(),
        "patch" | "edit" | "edit_file" | "write_file" | "write" | "create_file" | "apply_patch" => {
            tool_write_accent()
        }
        "terminal" | "shell" | "bash" | "exec" => tool_exec_accent(),
        "delegate_task" | "subagent" | "spawn_subagent" => tool_agent_accent(),
        "todo_list" => accent_plan(),
        _ => tool_generic_accent(),
    }
}
/// SGR reverse-video escapes for the legacy string renderers (landing banner), which build
/// plain `String`s rather than ratatui spans. Centralized here so raw escape literals never
/// appear in views; emitted unconditionally (unlike TTY-gated styling helpers).
pub const ANSI_REVERSE_VIDEO_ON: &str = "\x1b[7m";
/// [`ANSI_REVERSE_VIDEO_ON`] counterpart.
pub const ANSI_REVERSE_VIDEO_OFF: &str = "\x1b[27m";

/// OSC 111 resets the terminal emulator's default background color back to the
/// user's profile setting (paired with [`osc_set_background`]).
pub const OSC_RESET_BACKGROUND: &str = "\x1b]111\x1b\\";

/// Format an OSC 11 sequence setting the terminal's default background color
/// to `color` so outer padding, fractional-cell edges, and gutters match
/// `bg_canvas` instead of exposing the terminal profile's gray default.
/// Returns `None` for non-RGB colors (`Color::Reset` keeps the terminal's own background).
pub(crate) fn osc_set_background(color: Color) -> Option<String> {
    match color {
        Color::Rgb(r, g, b) => Some(format!("\x1b]11;#{r:02x}{g:02x}{b:02x}\x1b\\")),
        _ => None,
    }
}

/// Return the OSC sequence needed to transition the terminal's default
/// background from `previous` to `current`, or `None` when already in sync.
/// Switching from an RGB canvas back to `Color::Reset` (e.g. `Transparent` or
/// `NO_COLOR`) emits [`OSC_RESET_BACKGROUND`] so the profile background returns.
pub(crate) fn terminal_bg_sync_sequence(previous: Option<Color>, current: Color) -> Option<String> {
    if previous == Some(current) {
        return None;
    }
    match current {
        Color::Rgb(..) => osc_set_background(current),
        _ if matches!(previous, Some(Color::Rgb(..))) => Some(OSC_RESET_BACKGROUND.to_string()),
        _ => None,
    }
}

#[inline]
pub fn scanner_color(dist: usize) -> Color {
    let p = palette();
    match dist {
        0 => p.accent_coral,
        1 => p.scanner_trail[0],
        2 => p.scanner_trail[1],
        _ => p.scanner_trail[2],
    }
}

/// 3-row geometric pixel/half-block wordmark for `luna` styled like `opencode` in Screenshot 1:
/// `lu` in muted gray (`logo_gray()`), `na` in primary text (`text_primary()`).
///
/// Each character is 6 cells wide (except `l` = 4 cells) with 1 space between letters.
pub const LUNA_LOGO_LEFT: [&str; 3] = ["█     █   █ ", "█     █   █ ", "▀▀▀▀  ▀███▀ "];

pub const LUNA_LOGO_RIGHT: [&str; 3] = ["▄▀▀█▄  ▄▀▀▀█", "█   █  █   █", "▀   ▀  ▀▀▀▀▀"];

/// Nicer display title for the active agent mode.
pub fn mode_accent(mode_name: &str) -> Color {
    match mode_name {
        "Plan" => accent_plan(),
        "Auto" => accent_auto(),
        _ => accent_coral(),
    }
}

/// Format a raw provider id into a clean display label (e.g. `nvidia` -> `Nvidia`, `opencode` -> `OpenCode`).
pub fn friendly_provider_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "opencode" | "opencode-cli" => "OpenCode".to_string(),
        "openai" => "OpenAI".to_string(),
        "anthropic" => "Anthropic".to_string(),
        "gemini" => "Gemini".to_string(),
        "nvidia" => "Nvidia".to_string(),
        "groq" => "Groq".to_string(),
        "mistral" => "Mistral".to_string(),
        "codex" => "Codex".to_string(),
        "antigravity" => "Antigravity".to_string(),
        "openrouter" => "OpenRouter".to_string(),
        "deepseek" => "DeepSeek".to_string(),
        "kilocode" => "KiloCode".to_string(),
        "tokenharbor" => "TokenHarbor".to_string(),
        "cline" => "Cline".to_string(),
        "" => "Provider".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

/// Format a raw model slug into a readable display label while keeping version numbers crisp.
pub fn friendly_model_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "No model".to_string();
    }
    // Strip vendor prefix when present (e.g. `deepseek-ai/deepseek-v4.1-flash` -> `deepseek-v4.1-flash`)
    let leaf = trimmed.rsplit('/').next().unwrap_or(trimmed);
    // Strip `:free` tag into `Free` suffix or clean up `-` separators
    let (base, suffix) = if let Some(b) = leaf.strip_suffix(":free") {
        (b, " Free")
    } else if let Some(b) = leaf.strip_suffix("-free") {
        (b, " Free")
    } else {
        (leaf, "")
    };

    let words: Vec<String> = base
        .split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let lower = part.to_ascii_lowercase();
            match lower.as_str() {
                "gpt" => "GPT".to_string(),
                "oss" => "OSS".to_string(),
                "vl" => "VL".to_string(),
                "ai" => "AI".to_string(),
                "deepseek" => "DeepSeek".to_string(),
                "nemotron" => "Nemotron".to_string(),
                "claude" => "Claude".to_string(),
                "gemini" => "Gemini".to_string(),
                "qwen" => "Qwen".to_string(),
                "llama" => "Llama".to_string(),
                "mistral" => "Mistral".to_string(),
                "minimax" => "MiniMax".to_string(),
                "glm" => "GLM".to_string(),
                "kimi" => "Kimi".to_string(),
                _ if lower.starts_with('v')
                    && lower.chars().nth(1).is_some_and(|c| c.is_ascii_digit()) =>
                {
                    format!("V{}", &part[1..])
                }
                _ if lower.chars().all(|c| c.is_ascii_digit() || c == '.') => part.to_string(),
                _ if (lower.ends_with('b') || lower.ends_with("tb"))
                    && lower.chars().next().is_some_and(|c| c.is_ascii_digit()) =>
                {
                    part.to_ascii_uppercase()
                }
                _ => {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                        None => String::new(),
                    }
                }
            }
        })
        .collect();

    if words.is_empty() {
        trimmed.to_string()
    } else {
        format!("{}{}", words.join(" "), suffix)
    }
}

/// Shorten a workspace path for the bottom-left footer (`~` when under `$HOME`).
pub fn shorten_cwd(path: &Path) -> String {
    let raw = path.display().to_string();
    let home = harness_core::config::home_dir()
        .to_string_lossy()
        .into_owned();
    if !home.is_empty() {
        if raw == home {
            return "~".to_string();
        }
        if let Some(rest) = raw.strip_prefix(&format!("{home}/")) {
            return format!("~/{rest}");
        }
        // Windows paths separate with `\`, so the same shortening needs the native separator.
        let sep = std::path::MAIN_SEPARATOR;
        if let Some(rest) = raw.strip_prefix(&format!("{home}{sep}")) {
            return format!("~{sep}{rest}");
        }
    }
    raw
}

/// Compact token formatter. Delegates to the one shared implementation
/// (`render::humanize_footer_tokens`): sub-10k exact, then `k`/`M` — the
/// same digits the status line and turn footers print.
pub fn humanize_tokens(tokens: u32) -> String {
    crate::commands::chat::render::humanize_footer_tokens(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_palette_paints_no_background_but_keeps_text_and_selection() {
        let t = palette_for(ThemeMode::Transparent, ThemeVariant::Default);
        // Nothing full-area is painted, so the terminal's own background survives.
        assert_eq!(t.bg_canvas, Color::Reset);
        assert_eq!(t.bg_surface, Color::Reset);
        assert_eq!(t.bg_elevated, Color::Reset);
        assert_eq!(t.bg_code, Color::Reset);
        assert_eq!(t.bg_approval, Color::Reset);
        // A selection must stay visible, so it keeps a real color.
        assert_ne!(t.bg_selected, Color::Reset);
        assert_ne!(t.bg_selection, Color::Reset);
        // Text and accents are the dark palette's, so it stays legible on a dark terminal.
        assert_eq!(t.text_primary, DARK_PALETTE.text_primary);
        // Colourful transparent keeps the no-paint surfaces.
        let tc = palette_for(ThemeMode::Transparent, ThemeVariant::Colourful);
        assert_eq!(tc.bg_canvas, Color::Reset);
        assert_ne!(tc.picker_selected_bg, Color::Reset);
        assert_eq!(t.accent_coral, DARK_PALETTE.accent_coral);
        assert_eq!(
            ThemeMode::from_index(ThemeMode::Transparent.index()),
            ThemeMode::Transparent
        );
    }

    #[test]
    fn dark_and_light_palettes_have_distinct_canvas_and_readable_text() {
        let dark = palette_for(ThemeMode::Dark, ThemeVariant::Default);
        let light = palette_for(ThemeMode::Light, ThemeVariant::Default);
        assert_ne!(dark.bg_canvas, light.bg_canvas);
        assert_ne!(dark.text_primary, light.text_primary);

        let luma = |c: Color| -> u32 {
            match c {
                Color::Rgb(r, g, b) => r as u32 + g as u32 + b as u32,
                _ => 0,
            }
        };
        assert!(luma(dark.bg_canvas) < luma(dark.text_primary));
        assert!(luma(light.bg_canvas) > luma(light.text_primary));
        assert_eq!(ThemeMode::default(), ThemeMode::Dark);
    }

    #[test]
    fn osc_background_sync_tracks_transitions_and_resets_cleanly() {
        let dark_bg = DARK_PALETTE.bg_canvas;
        let light_bg = LIGHT_PALETTE.bg_canvas;

        // First enter on RGB theme emits OSC 11 matching the exact canvas hex.
        assert_eq!(
            osc_set_background(dark_bg).as_deref(),
            Some("\x1b]11;#050507\x1b\\")
        );
        assert_eq!(
            terminal_bg_sync_sequence(None, dark_bg).as_deref(),
            Some("\x1b]11;#050507\x1b\\")
        );
        // Repeating the same color emits nothing (no per-frame escape churn).
        assert_eq!(terminal_bg_sync_sequence(Some(dark_bg), dark_bg), None);
        // Switching themes updates the terminal background to the new RGB value.
        assert_eq!(
            terminal_bg_sync_sequence(Some(dark_bg), light_bg).as_deref(),
            Some("\x1b]11;#fcfcfe\x1b\\")
        );
        // Switching from RGB to Reset (Transparent / MONO) restores profile default via OSC 111.
        assert_eq!(
            terminal_bg_sync_sequence(Some(light_bg), Color::Reset).as_deref(),
            Some(OSC_RESET_BACKGROUND)
        );
        // Staying on Reset never emits OSC 11 or OSC 111.
        assert_eq!(osc_set_background(Color::Reset), None);
        assert_eq!(terminal_bg_sync_sequence(None, Color::Reset), None);
        assert_eq!(
            terminal_bg_sync_sequence(Some(Color::Reset), Color::Reset),
            None
        );
    }
}
