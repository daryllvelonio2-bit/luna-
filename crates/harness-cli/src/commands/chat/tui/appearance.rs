//! External user-customizable appearance file (`~/.luna/appearance.yaml`).
//!
//! Stores all TUI color palettes and active-running animation parameters outside
//! the compiled binary so users can design and hot-reload Luna's look without
//! recompiling. Every field is optional: missing keys fall back to the built-in
//! defaults, and malformed files log a warning while keeping the last valid state.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

use harness_core::{ThemeMode, ThemeVariant};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use unicode_width::UnicodeWidthChar;

use super::theme::ThemePalette;

/// Environment variable that overrides the default `~/.luna/appearance.yaml` path.
pub const APPEARANCE_ENV_VAR: &str = "LUNA_APPEARANCE";
/// Relative path under the user's home directory.
pub const APPEARANCE_FILE_RELATIVE: &str = ".luna/appearance.yaml";

/// Minimum gap between `stat()` checks for hot-reloading the external file.
const RELOAD_CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Default live animation tick interval in milliseconds (20 FPS for silky wave motion).
pub const DEFAULT_ANIMATION_TICK_MS: u64 = 50;
/// Default landing shower tick interval in milliseconds (~30 FPS).
pub const DEFAULT_LANDING_TICK_MS: u64 = 33;
/// Lower bound for configurable tick intervals so users cannot starve the event loop.
const MIN_TICK_MS: u64 = 16;
/// Upper bound for configurable tick intervals so animations stay responsive.
const MAX_TICK_MS: u64 = 500;

/// Lower/upper bounds for configurable wave parameters.
const MIN_WAVE_WIDTH: f32 = 1.0;
const MAX_WAVE_WIDTH: f32 = 40.0;
const MIN_WAVE_SPEED: f32 = 0.1;
const MAX_WAVE_SPEED: f32 = 10.0;
const MAX_WAVE_SLANT_ABS: f32 = 12.0;
const MAX_WAVE_CURVE: f32 = 8.0;
const MAX_SECONDARY_OFFSET: f32 = 40.0;
const MAX_CYCLE_GAP: f32 = 120.0;
const MAX_MIN_ALPHA: f32 = 0.5;
const MIN_SCANNER_LEN: usize = 2;
const MAX_SCANNER_LEN: usize = 40;
const MIN_SPIN_HOLD: usize = 1;
const MAX_SPIN_HOLD: usize = 20;

/// Translucent dark-slate base used when blending a background wave on top of
/// `Color::Reset` (transparent terminals).
const TRANSPARENT_WAVE_BASE: Color = Color::Rgb(18, 22, 30);
/// Minimum wave alpha required before painting a translucent tint onto a
/// `Color::Reset` surface so transparent backgrounds stay crisp around the crest.
const TRANSPARENT_BG_THRESHOLD: f32 = 0.25;

/// Built-in dark/transparent wave sheen defaults.
const DARK_DEFAULT_WAVE_COLOR: Color = Color::Rgb(255, 255, 255);
const DARK_DEFAULT_WAVE_FG: Color = Color::Rgb(255, 255, 255);
const DARK_DEFAULT_BG_STRENGTH: f32 = 0.18;
const DARK_DEFAULT_FG_STRENGTH: f32 = 0.45;

/// Built-in light-mode wave sheen defaults.
const LIGHT_DEFAULT_WAVE_COLOR: Color = Color::Rgb(255, 255, 255);
const LIGHT_DEFAULT_WAVE_FG: Color = Color::Rgb(15, 23, 42);
const LIGHT_DEFAULT_BG_STRENGTH: f32 = 0.72;
const LIGHT_DEFAULT_FG_STRENGTH: f32 = 0.12;

/// Built-in wave shape defaults (soft, liquid crest with subtle trailing ripple).
const DEFAULT_WAVE_WIDTH: f32 = 7.5;
const DEFAULT_WAVE_SPEED: f32 = 1.85;
const DEFAULT_WAVE_SLANT: f32 = 1.8;
const DEFAULT_WAVE_CURVE: f32 = 1.6;
const DEFAULT_WAVE_CURVE_FREQ: f32 = 0.55;
const DEFAULT_WAVE_TIME_WOBBLE: f32 = 0.08;
const DEFAULT_SECONDARY_STRENGTH: f32 = 0.38;
const DEFAULT_SECONDARY_OFFSET: f32 = 11.0;
const DEFAULT_SECONDARY_SIGMA_SCALE: f32 = 1.35;
const DEFAULT_CYCLE_GAP: f32 = 22.0;
const DEFAULT_MIN_ALPHA: f32 = 0.025;
const DEFAULT_SCANNER_LEN: usize = 8;
const DEFAULT_COMPACTION_SPIN_HOLD: usize = 2;
const DEFAULT_WAVE_MARGIN_SIGMAS: f32 = 3.0;
const DEFAULT_WAVE_SPAN_PADDING_SIGMAS: f32 = 6.0;

const DEFAULT_SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const DEFAULT_CURSOR_FRAMES: [&str; 4] = ["▍", "▌", "▍", "▏"];
const DEFAULT_TODO_ACTIVE_FRAMES: [&str; 4] = ["|", "/", "-", "\\"];
const DEFAULT_JOB_ARROW_FRAMES: [&str; 4] = ["↓", "↘", "→", "↗"];
const DEFAULT_VOICE_WAVEFORM_CHARS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

/// Direction a full-box water wave travels across active cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaveDirection {
    /// Flows from left (where text starts, column 3) toward the right edge.
    #[default]
    LeftToRight,
    /// Flows from the right edge toward the left rail.
    RightToLeft,
    /// Smoothly oscillates back and forth with cosine easing at both edges.
    PingPong,
}

/// YAML-friendly color wrapper supporting `#RGB`, `#RRGGBB`, `rgb(r, g, b)`, or `"reset"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorSpec(pub Color);

impl ColorSpec {
    pub fn parse(raw: &str) -> Result<Color, String> {
        let s = raw.trim().to_ascii_lowercase();
        if matches!(s.as_str(), "reset" | "transparent" | "none") {
            return Ok(Color::Reset);
        }
        if let Some(hex) = s.strip_prefix('#') {
            return parse_hex_color(hex);
        }
        if let Some(inner) = s.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
            let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
            if parts.len() != 3 {
                return Err(format!("expected rgb(r, g, b), got '{raw}'"));
            }
            let r = parts[0]
                .parse::<u8>()
                .map_err(|_| format!("invalid red channel in '{raw}'"))?;
            let g = parts[1]
                .parse::<u8>()
                .map_err(|_| format!("invalid green channel in '{raw}'"))?;
            let b = parts[2]
                .parse::<u8>()
                .map_err(|_| format!("invalid blue channel in '{raw}'"))?;
            return Ok(Color::Rgb(r, g, b));
        }
        Err(format!(
            "invalid color '{raw}'; expected '#RRGGBB', '#RGB', 'rgb(r, g, b)', or 'reset'"
        ))
    }
}

fn parse_hex_color(hex: &str) -> Result<Color, String> {
    match hex.len() {
        3 => {
            let chars: Vec<char> = hex.chars().collect();
            let expand = |c: char| -> Result<u8, String> {
                let d = c
                    .to_digit(16)
                    .ok_or_else(|| format!("invalid hex digit '{c}' in '#{hex}'"))?;
                Ok((d * 17) as u8)
            };
            Ok(Color::Rgb(
                expand(chars[0])?,
                expand(chars[1])?,
                expand(chars[2])?,
            ))
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16)
                .map_err(|_| format!("invalid hex color '#{hex}'"))?;
            let g = u8::from_str_radix(&hex[2..4], 16)
                .map_err(|_| format!("invalid hex color '#{hex}'"))?;
            let b = u8::from_str_radix(&hex[4..6], 16)
                .map_err(|_| format!("invalid hex color '#{hex}'"))?;
            Ok(Color::Rgb(r, g, b))
        }
        _ => Err(format!("hex color must be 3 or 6 digits, got '#{hex}'")),
    }
}

impl Serialize for ColorSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Color::Rgb(r, g, b) => serializer.serialize_str(&format!("#{r:02x}{g:02x}{b:02x}")),
            Color::Reset => serializer.serialize_str("reset"),
            other => serializer.serialize_str(&format!("{other:?}")),
        }
    }
}

impl<'de> Deserialize<'de> for ColorSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s)
            .map(ColorSpec)
            .map_err(serde::de::Error::custom)
    }
}

/// Optional overrides for every semantic token in [`ThemePalette`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PaletteOverrides {
    pub bg_canvas: Option<ColorSpec>,
    pub bg_surface: Option<ColorSpec>,
    pub bg_elevated: Option<ColorSpec>,
    pub bg_code: Option<ColorSpec>,
    pub bg_selected: Option<ColorSpec>,
    pub bg_selection: Option<ColorSpec>,
    pub bg_approval: Option<ColorSpec>,
    pub bg_approval_selected: Option<ColorSpec>,
    pub border_subtle: Option<ColorSpec>,
    pub accent_coral: Option<ColorSpec>,
    pub accent_plan: Option<ColorSpec>,
    pub accent_auto: Option<ColorSpec>,
    pub text_primary: Option<ColorSpec>,
    pub text_muted: Option<ColorSpec>,
    pub text_dim: Option<ColorSpec>,
    pub logo_gray: Option<ColorSpec>,
    pub green_ok: Option<ColorSpec>,
    pub red_err: Option<ColorSpec>,
    pub yellow_warn: Option<ColorSpec>,
    pub cyan_link: Option<ColorSpec>,
    pub code_inline: Option<ColorSpec>,
    pub code_keyword: Option<ColorSpec>,
    pub code_string: Option<ColorSpec>,
    pub code_number: Option<ColorSpec>,
    pub code_comment: Option<ColorSpec>,
    pub code_function: Option<ColorSpec>,
    pub code_key: Option<ColorSpec>,
    pub note_accent: Option<ColorSpec>,
    pub scanner_trail: Option<[ColorSpec; 3]>,
    pub diff_add_bg: Option<ColorSpec>,
    pub diff_del_bg: Option<ColorSpec>,
    pub reply_accent: Option<ColorSpec>,
    pub thinking_accent: Option<ColorSpec>,
    pub tool_read_accent: Option<ColorSpec>,
    pub tool_write_accent: Option<ColorSpec>,
    pub tool_exec_accent: Option<ColorSpec>,
    pub tool_search_accent: Option<ColorSpec>,
    pub tool_agent_accent: Option<ColorSpec>,
    pub tool_generic_accent: Option<ColorSpec>,
    pub todo_done: Option<ColorSpec>,
    pub todo_active: Option<ColorSpec>,
    pub todo_pending: Option<ColorSpec>,
    pub steer_accent: Option<ColorSpec>,
    pub job_accent: Option<ColorSpec>,
    pub subagent_accent: Option<ColorSpec>,
    pub heading_h1: Option<ColorSpec>,
    pub heading_h2: Option<ColorSpec>,
    pub heading_h3: Option<ColorSpec>,
    pub quote_accent: Option<ColorSpec>,
    pub picker_selected_bg: Option<ColorSpec>,
    pub picker_selected_fg: Option<ColorSpec>,
    pub picker_sweep: Option<[ColorSpec; 3]>,
}

impl PaletteOverrides {
    /// Apply every populated override onto `palette`.
    pub fn apply_to(&self, p: &mut ThemePalette) {
        macro_rules! set_opt {
            ($field:ident) => {
                if let Some(c) = self.$field {
                    p.$field = c.0;
                }
            };
        }
        set_opt!(bg_canvas);
        set_opt!(bg_surface);
        set_opt!(bg_elevated);
        set_opt!(bg_code);
        set_opt!(bg_selected);
        set_opt!(bg_selection);
        set_opt!(bg_approval);
        set_opt!(bg_approval_selected);
        set_opt!(border_subtle);
        set_opt!(accent_coral);
        set_opt!(accent_plan);
        set_opt!(accent_auto);
        set_opt!(text_primary);
        set_opt!(text_muted);
        set_opt!(text_dim);
        set_opt!(logo_gray);
        set_opt!(green_ok);
        set_opt!(red_err);
        set_opt!(yellow_warn);
        set_opt!(cyan_link);
        set_opt!(code_inline);
        set_opt!(code_keyword);
        set_opt!(code_string);
        set_opt!(code_number);
        set_opt!(code_comment);
        set_opt!(code_function);
        set_opt!(code_key);
        set_opt!(note_accent);
        set_opt!(diff_add_bg);
        set_opt!(diff_del_bg);
        set_opt!(reply_accent);
        set_opt!(thinking_accent);
        set_opt!(tool_read_accent);
        set_opt!(tool_write_accent);
        set_opt!(tool_exec_accent);
        set_opt!(tool_search_accent);
        set_opt!(tool_agent_accent);
        set_opt!(tool_generic_accent);
        set_opt!(todo_done);
        set_opt!(todo_active);
        set_opt!(todo_pending);
        set_opt!(steer_accent);
        set_opt!(job_accent);
        set_opt!(subagent_accent);
        set_opt!(heading_h1);
        set_opt!(heading_h2);
        set_opt!(heading_h3);
        set_opt!(quote_accent);
        set_opt!(picker_selected_bg);
        set_opt!(picker_selected_fg);
        if let Some(trail) = self.scanner_trail {
            p.scanner_trail = [trail[0].0, trail[1].0, trail[2].0];
        }
        if let Some(sweep) = self.picker_sweep {
            p.picker_sweep = [sweep[0].0, sweep[1].0, sweep[2].0];
        }
    }
}

fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Color overrides grouped by theme mode and variant.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorsConfig {
    #[serde(deserialize_with = "null_default")]
    pub dark: PaletteOverrides,
    #[serde(deserialize_with = "null_default")]
    pub light: PaletteOverrides,
    #[serde(deserialize_with = "null_default")]
    pub transparent: PaletteOverrides,
    #[serde(deserialize_with = "null_default")]
    pub dark_colourful: PaletteOverrides,
    #[serde(deserialize_with = "null_default")]
    pub light_colourful: PaletteOverrides,
    #[serde(deserialize_with = "null_default")]
    pub transparent_colourful: PaletteOverrides,
}

/// Raw wave settings as deserialized from YAML (all fields optional).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WaveFileConfig {
    pub enabled: Option<bool>,
    pub direction: Option<WaveDirection>,
    pub color: Option<ColorSpec>,
    pub fg_color: Option<ColorSpec>,
    pub bg_strength: Option<f32>,
    pub fg_strength: Option<f32>,
    pub width: Option<f32>,
    pub speed: Option<f32>,
    pub slant: Option<f32>,
    pub curve: Option<f32>,
    pub curve_freq: Option<f32>,
    pub secondary_strength: Option<f32>,
    pub secondary_offset: Option<f32>,
    pub cycle_gap: Option<f32>,
    pub min_alpha: Option<f32>,
    pub apply_to_tools: Option<bool>,
    pub apply_to_thinking: Option<bool>,
    pub apply_to_compaction: Option<bool>,
    pub rail_glow: Option<bool>,
}

/// Resolved wave shader parameters with safe numeric bounds enforced.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveConfig {
    pub enabled: bool,
    pub direction: WaveDirection,
    pub color: Option<Color>,
    pub fg_color: Option<Color>,
    pub bg_strength: Option<f32>,
    pub fg_strength: Option<f32>,
    pub width: f32,
    pub speed: f32,
    pub slant: f32,
    pub curve: f32,
    pub curve_freq: f32,
    pub secondary_strength: f32,
    pub secondary_offset: f32,
    pub cycle_gap: f32,
    pub min_alpha: f32,
    pub apply_to_tools: bool,
    pub apply_to_thinking: bool,
    pub apply_to_compaction: bool,
    pub rail_glow: bool,
}

impl Default for WaveConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            direction: WaveDirection::LeftToRight,
            color: None,
            fg_color: None,
            bg_strength: None,
            fg_strength: None,
            width: DEFAULT_WAVE_WIDTH,
            speed: DEFAULT_WAVE_SPEED,
            slant: DEFAULT_WAVE_SLANT,
            curve: DEFAULT_WAVE_CURVE,
            curve_freq: DEFAULT_WAVE_CURVE_FREQ,
            secondary_strength: DEFAULT_SECONDARY_STRENGTH,
            secondary_offset: DEFAULT_SECONDARY_OFFSET,
            cycle_gap: DEFAULT_CYCLE_GAP,
            min_alpha: DEFAULT_MIN_ALPHA,
            apply_to_tools: true,
            apply_to_thinking: true,
            apply_to_compaction: true,
            rail_glow: true,
        }
    }
}

impl WaveConfig {
    fn from_file(raw: WaveFileConfig) -> Self {
        let mut cfg = Self::default();
        if let Some(v) = raw.enabled {
            cfg.enabled = v;
        }
        if let Some(v) = raw.direction {
            cfg.direction = v;
        }
        cfg.color = raw.color.map(|c| c.0);
        cfg.fg_color = raw.fg_color.map(|c| c.0);
        cfg.bg_strength = raw.bg_strength.map(|v| sanitize_unit(v, 0.18));
        cfg.fg_strength = raw.fg_strength.map(|v| sanitize_unit(v, 0.45));
        if let Some(v) = raw.width.filter(|v| v.is_finite()) {
            cfg.width = v.clamp(MIN_WAVE_WIDTH, MAX_WAVE_WIDTH);
        }
        if let Some(v) = raw.speed.filter(|v| v.is_finite()) {
            cfg.speed = v.clamp(MIN_WAVE_SPEED, MAX_WAVE_SPEED);
        }
        if let Some(v) = raw.slant.filter(|v| v.is_finite()) {
            cfg.slant = v.clamp(-MAX_WAVE_SLANT_ABS, MAX_WAVE_SLANT_ABS);
        }
        if let Some(v) = raw.curve.filter(|v| v.is_finite()) {
            cfg.curve = v.clamp(0.0, MAX_WAVE_CURVE);
        }
        if let Some(v) = raw.curve_freq.filter(|v| v.is_finite()) {
            cfg.curve_freq = v.clamp(-4.0, 4.0);
        }
        if let Some(v) = raw.secondary_strength.filter(|v| v.is_finite()) {
            cfg.secondary_strength = v.clamp(0.0, 1.0);
        }
        if let Some(v) = raw.secondary_offset.filter(|v| v.is_finite()) {
            cfg.secondary_offset = v.clamp(0.0, MAX_SECONDARY_OFFSET);
        }
        if let Some(v) = raw.cycle_gap.filter(|v| v.is_finite()) {
            cfg.cycle_gap = v.clamp(0.0, MAX_CYCLE_GAP);
        }
        if let Some(v) = raw.min_alpha.filter(|v| v.is_finite()) {
            cfg.min_alpha = v.clamp(0.0, MAX_MIN_ALPHA);
        }
        if let Some(v) = raw.apply_to_tools {
            cfg.apply_to_tools = v;
        }
        if let Some(v) = raw.apply_to_thinking {
            cfg.apply_to_thinking = v;
        }
        if let Some(v) = raw.apply_to_compaction {
            cfg.apply_to_compaction = v;
        }
        if let Some(v) = raw.rail_glow {
            cfg.rail_glow = v;
        }
        cfg
    }

    fn resolve_colors(self, mode: ThemeMode) -> (Color, Color, f32, f32) {
        match mode {
            ThemeMode::Light => (
                self.color.unwrap_or(LIGHT_DEFAULT_WAVE_COLOR),
                self.fg_color.unwrap_or(LIGHT_DEFAULT_WAVE_FG),
                self.bg_strength.unwrap_or(LIGHT_DEFAULT_BG_STRENGTH),
                self.fg_strength.unwrap_or(LIGHT_DEFAULT_FG_STRENGTH),
            ),
            ThemeMode::Dark | ThemeMode::Transparent => (
                self.color.unwrap_or(DARK_DEFAULT_WAVE_COLOR),
                self.fg_color.unwrap_or(DARK_DEFAULT_WAVE_FG),
                self.bg_strength.unwrap_or(DARK_DEFAULT_BG_STRENGTH),
                self.fg_strength.unwrap_or(DARK_DEFAULT_FG_STRENGTH),
            ),
        }
    }
}

fn sanitize_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

/// Raw animation section deserialized from YAML.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimationsFileConfig {
    pub tick_ms: Option<u64>,
    pub landing_tick_ms: Option<u64>,
    pub spinner_frames: Option<Vec<String>>,
    pub cursor_frames: Option<Vec<String>>,
    pub todo_active_frames: Option<Vec<String>>,
    pub job_arrow_frames: Option<Vec<String>>,
    pub voice_waveform_chars: Option<Vec<String>>,
    pub scanner_len: Option<usize>,
    pub compaction_spin_hold: Option<usize>,
    #[serde(deserialize_with = "null_default")]
    pub wave: WaveFileConfig,
}

/// Resolved animation config with guaranteed non-empty frame sequences.
#[derive(Debug, Clone)]
pub struct AnimationsConfig {
    pub tick_ms: u64,
    pub landing_tick_ms: u64,
    pub spinner_frames: Vec<String>,
    pub cursor_frames: Vec<String>,
    pub todo_active_frames: Vec<String>,
    pub job_arrow_frames: Vec<String>,
    pub voice_waveform_chars: Vec<String>,
    pub scanner_len: usize,
    pub compaction_spin_hold: usize,
    pub wave: WaveConfig,
}

impl Default for AnimationsConfig {
    fn default() -> Self {
        Self {
            tick_ms: DEFAULT_ANIMATION_TICK_MS,
            landing_tick_ms: DEFAULT_LANDING_TICK_MS,
            spinner_frames: default_vec(&DEFAULT_SPINNER_FRAMES),
            cursor_frames: default_vec(&DEFAULT_CURSOR_FRAMES),
            todo_active_frames: default_vec(&DEFAULT_TODO_ACTIVE_FRAMES),
            job_arrow_frames: default_vec(&DEFAULT_JOB_ARROW_FRAMES),
            voice_waveform_chars: default_vec(&DEFAULT_VOICE_WAVEFORM_CHARS),
            scanner_len: DEFAULT_SCANNER_LEN,
            compaction_spin_hold: DEFAULT_COMPACTION_SPIN_HOLD,
            wave: WaveConfig::default(),
        }
    }
}

impl AnimationsConfig {
    fn from_file(raw: AnimationsFileConfig) -> Self {
        let mut cfg = Self::default();
        if let Some(ms) = raw.tick_ms {
            cfg.tick_ms = ms.clamp(MIN_TICK_MS, MAX_TICK_MS);
        }
        if let Some(ms) = raw.landing_tick_ms {
            cfg.landing_tick_ms = ms.clamp(MIN_TICK_MS, MAX_TICK_MS);
        }
        if let Some(frames) = non_empty_frames(raw.spinner_frames) {
            cfg.spinner_frames = frames;
        }
        if let Some(frames) = non_empty_frames(raw.cursor_frames) {
            cfg.cursor_frames = frames;
        }
        if let Some(frames) = non_empty_frames(raw.todo_active_frames) {
            cfg.todo_active_frames = frames;
        }
        if let Some(frames) = non_empty_frames(raw.job_arrow_frames) {
            cfg.job_arrow_frames = frames;
        }
        if let Some(chars) = non_empty_frames(raw.voice_waveform_chars) {
            cfg.voice_waveform_chars = chars;
        }
        if let Some(len) = raw.scanner_len {
            cfg.scanner_len = len.clamp(MIN_SCANNER_LEN, MAX_SCANNER_LEN);
        }
        if let Some(hold) = raw.compaction_spin_hold {
            cfg.compaction_spin_hold = hold.clamp(MIN_SPIN_HOLD, MAX_SPIN_HOLD);
        }
        cfg.wave = WaveConfig::from_file(raw.wave);
        cfg
    }
}

fn default_vec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn non_empty_frames(raw: Option<Vec<String>>) -> Option<Vec<String>> {
    let cleaned: Vec<String> = raw?.into_iter().filter(|s| !s.is_empty()).collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Top-level external YAML document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceFile {
    #[serde(deserialize_with = "null_default")]
    pub colors: ColorsConfig,
    #[serde(deserialize_with = "null_default")]
    pub animations: AnimationsFileConfig,
}

/// Validated, in-memory snapshot shared across theme and renderer calls.
#[derive(Debug, Clone, Default)]
pub struct Appearance {
    pub colors: ColorsConfig,
    pub animations: AnimationsConfig,
}

impl Appearance {
    pub fn from_yaml(yaml: &str) -> Result<Self, serde_yaml::Error> {
        let parsed: AppearanceFile = serde_yaml::from_str(yaml)?;
        Ok(Self {
            colors: parsed.colors,
            animations: AnimationsConfig::from_file(parsed.animations),
        })
    }

    pub fn apply_palette(
        &self,
        mode: ThemeMode,
        variant: ThemeVariant,
        base: ThemePalette,
    ) -> ThemePalette {
        let mut p = base;
        match (mode, variant) {
            (ThemeMode::Dark, ThemeVariant::Default) => self.colors.dark.apply_to(&mut p),
            (ThemeMode::Dark, ThemeVariant::Colourful) => {
                self.colors.dark.apply_to(&mut p);
                self.colors.dark_colourful.apply_to(&mut p);
            }
            (ThemeMode::Light, ThemeVariant::Default) => self.colors.light.apply_to(&mut p),
            (ThemeMode::Light, ThemeVariant::Colourful) => {
                self.colors.light.apply_to(&mut p);
                self.colors.light_colourful.apply_to(&mut p);
            }
            (ThemeMode::Transparent, ThemeVariant::Default) => {
                self.colors.transparent.apply_to(&mut p);
            }
            (ThemeMode::Transparent, ThemeVariant::Colourful) => {
                self.colors.transparent.apply_to(&mut p);
                self.colors.transparent_colourful.apply_to(&mut p);
            }
        }
        p
    }
}

struct CacheState {
    appearance: Arc<Appearance>,
    last_check: Instant,
    last_mtime: Option<SystemTime>,
    last_path: PathBuf,
}

fn cache() -> &'static RwLock<CacheState> {
    static STORE: OnceLock<RwLock<CacheState>> = OnceLock::new();
    STORE.get_or_init(|| {
        let path = appearance_file_path();
        let (appearance, mtime) =
            load_from_path(&path).unwrap_or_else(|| (Appearance::default(), None));
        RwLock::new(CacheState {
            appearance: Arc::new(appearance),
            last_check: Instant::now(),
            last_mtime: mtime,
            last_path: path,
        })
    })
}

/// Resolve the external appearance file path: `$LUNA_APPEARANCE` if set and
/// non-empty, otherwise `~/.luna/appearance.yaml`.
pub fn appearance_file_path() -> PathBuf {
    if let Ok(raw) = std::env::var(APPEARANCE_ENV_VAR) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    harness_core::config::home_dir().join(APPEARANCE_FILE_RELATIVE)
}

fn load_from_path(path: &Path) -> Option<(Appearance, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok();
    let content = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed to read appearance file");
            return None;
        }
    };
    match Appearance::from_yaml(&content) {
        Ok(app) => Some((app, mtime)),
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "invalid appearance YAML; keeping previous appearance");
            None
        }
    }
}

/// Hot-reload the external appearance file when its modification time changed.
/// Throttled to at most one `stat()` per [`RELOAD_CHECK_INTERVAL`].
pub fn maybe_reload() {
    let lock = cache();
    let should_check = {
        let guard = lock.read().unwrap_or_else(|e| e.into_inner());
        guard.last_check.elapsed() >= RELOAD_CHECK_INTERVAL
    };
    if !should_check {
        return;
    }

    let path = appearance_file_path();
    let mtime = std::fs::metadata(&path)
        .ok()
        .and_then(|m| m.modified().ok());
    let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
    guard.last_check = Instant::now();

    if path == guard.last_path && mtime == guard.last_mtime {
        return;
    }
    guard.last_path = path.clone();

    if mtime.is_none() {
        // File removed: cleanly restore built-in defaults.
        guard.last_mtime = None;
        guard.appearance = Arc::new(Appearance::default());
        return;
    }

    match std::fs::read_to_string(&path) {
        Ok(content) => match Appearance::from_yaml(&content) {
            Ok(app) => {
                guard.appearance = Arc::new(app);
                guard.last_mtime = mtime;
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "invalid appearance YAML; keeping previous appearance");
                guard.last_mtime = mtime;
            }
        },
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed to read appearance file");
            guard.last_mtime = mtime;
        }
    }
}

/// Return the currently loaded external appearance snapshot.
pub fn current() -> Arc<Appearance> {
    let guard = cache().read().unwrap_or_else(|e| e.into_inner());
    Arc::clone(&guard.appearance)
}

/// Current live animation tick duration derived from `animations.tick_ms`.
pub fn animation_interval() -> Duration {
    Duration::from_millis(current().animations.tick_ms)
}

/// Current landing animation tick duration derived from `animations.landing_tick_ms`.
pub fn landing_interval() -> Duration {
    Duration::from_millis(current().animations.landing_tick_ms)
}

/// Pick the spinner frame for `tick` from the active appearance config.
pub fn spinner_frame(tick: usize) -> String {
    let app = current();
    let frames = &app.animations.spinner_frames;
    frames[tick % frames.len()].clone()
}

/// Pick the streaming cursor frame for `tick` from the active appearance config.
pub fn cursor_frame(tick: usize) -> String {
    let app = current();
    let frames = &app.animations.cursor_frames;
    frames[tick % frames.len()].clone()
}

/// Pick the in-progress todo glyph for `tick` from the active appearance config.
pub fn todo_active_frame(tick: usize) -> String {
    let app = current();
    let frames = &app.animations.todo_active_frames;
    frames[tick % frames.len()].clone()
}

/// Pick the background-job arrow glyph for `tick` from the active appearance config.
pub fn job_arrow_frame(tick: usize) -> String {
    let app = current();
    let frames = &app.animations.job_arrow_frames;
    frames[tick % frames.len()].clone()
}

/// Build the animated voice waveform string using `animations.voice_waveform_chars`.
pub fn voice_waveform_bars(tick: usize, level: f32) -> String {
    let app = current();
    let chars = &app.animations.voice_waveform_chars;
    let max_idx = chars.len().saturating_sub(1);
    let amp = level.clamp(0.15, 1.0);
    let mut out = String::new();
    for i in 0..5usize {
        let phase = ((tick + i * 2) % 8) as f32 / 7.0;
        let wave = 0.45 + 0.55 * (1.0 - (phase - 0.5).abs() * 2.0);
        let idx = ((amp * wave) * max_idx as f32)
            .round()
            .clamp(0.0, max_idx as f32) as usize;
        out.push_str(&chars[idx]);
    }
    out
}

/// Configured composer `esc interrupt` scanner bar length.
pub fn scanner_len() -> usize {
    current().animations.scanner_len
}

/// Configured ticks per compaction spinner frame.
pub fn compaction_spin_hold() -> usize {
    current().animations.compaction_spin_hold
}

/// Target surface scope for the full-box water-wave shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveSurface {
    Tool,
    Thinking,
    Compaction,
}

impl WaveConfig {
    pub fn enabled_for(&self, surface: WaveSurface) -> bool {
        if !self.enabled {
            return false;
        }
        match surface {
            WaveSurface::Tool => self.apply_to_tools,
            WaveSurface::Thinking => self.apply_to_thinking,
            WaveSurface::Compaction => self.apply_to_compaction,
        }
    }
}

/// Linearly interpolate two RGB colors by `t` (`0.0..=1.0`).
#[inline]
pub fn blend_rgb(base: Color, target: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (base, target) {
        (Color::Rgb(br, bg, bb), Color::Rgb(tr, tg, tb)) => {
            let lerp = |a: u8, b: u8| -> u8 {
                (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Color::Rgb(lerp(br, tr), lerp(bg, tg), lerp(bb, tb))
        }
        _ => base,
    }
}

/// Compute the continuous water-wave crest position and travel direction for a tick.
fn wave_head(width: usize, spinner_tick: usize, cfg: &WaveConfig) -> (f32, f32) {
    let w = width.max(1) as f32;
    let margin = cfg.width * DEFAULT_WAVE_MARGIN_SIGMAS;
    let span = w + cfg.cycle_gap + cfg.width * DEFAULT_WAVE_SPAN_PADDING_SIGMAS;
    let raw = (spinner_tick as f32 * cfg.speed) % span;
    match cfg.direction {
        WaveDirection::LeftToRight => (raw - margin, 1.0),
        WaveDirection::RightToLeft => ((w + margin) - raw, -1.0),
        WaveDirection::PingPong => {
            let phase = (raw / span) * std::f32::consts::TAU;
            let travel = w + cfg.width * 2.0;
            let head = (0.5 - 0.5 * phase.cos()) * travel - cfg.width;
            let dir = if phase.sin() >= 0.0 { 1.0 } else { -1.0 };
            (head, dir)
        }
    }
}

/// Evaluate the smooth Gaussian liquid wave intensity (`0.0..=1.0`) at `(col, row)`.
pub fn wave_alpha(
    col: usize,
    row: usize,
    width: usize,
    spinner_tick: usize,
    cfg: &WaveConfig,
) -> f32 {
    let (head, dir_sign) = wave_head(width, spinner_tick, cfg);
    let sigma = cfg.width.max(MIN_WAVE_WIDTH);
    let slant_off = row as f32 * cfg.slant;
    let curve_off = (row as f32 * cfg.curve_freq + spinner_tick as f32 * DEFAULT_WAVE_TIME_WOBBLE)
        .sin()
        * cfg.curve;
    let local_x = col as f32 - slant_off + curve_off;

    let d1 = local_x - head;
    let primary = (-0.5 * (d1 / sigma).powi(2)).exp();

    let secondary = if cfg.secondary_strength > 0.0 {
        let d2 = local_x - (head - dir_sign * cfg.secondary_offset);
        let sigma2 = sigma * DEFAULT_SECONDARY_SIGMA_SCALE;
        cfg.secondary_strength * (-0.5 * (d2 / sigma2).powi(2)).exp()
    } else {
        0.0
    };

    (primary + secondary).clamp(0.0, 1.0)
}

/// Smoothly glow a card's left rail (`│`) using the active wave highlight at column 0.
pub fn wave_rail_color(
    base_rail: Color,
    row: usize,
    width: usize,
    spinner_tick: usize,
    surface: WaveSurface,
) -> Color {
    if spinner_tick == 0 || super::reduced_motion() || super::theme::mono_requested() {
        return base_rail;
    }
    let app = current();
    let cfg = app.animations.wave;
    if !cfg.enabled_for(surface) || !cfg.rail_glow {
        return base_rail;
    }
    let mode = super::theme::active_theme();
    let (_, fg_target, _, _) = cfg.resolve_colors(mode);
    let alpha = wave_alpha(0, row, width, spinner_tick, &cfg);
    if alpha < cfg.min_alpha {
        return base_rail;
    }
    blend_rgb(base_rail, fg_target, alpha)
}

/// Apply the smooth full-box water-wave RGB highlight across every column of `line`.
///
/// Original characters and spaces are preserved verbatim (never replaced with block
/// glyphs). Adjacent cells that resolve to identical `(fg, bg, modifier)` styles are
/// coalesced into single spans so terminal output stays compact and flicker-free.
pub fn apply_wave_to_line(
    line: Line<'static>,
    row: usize,
    card_width: usize,
    spinner_tick: usize,
    surface: WaveSurface,
) -> Line<'static> {
    if spinner_tick == 0
        || card_width == 0
        || super::reduced_motion()
        || super::theme::mono_requested()
    {
        return line;
    }
    let app = current();
    let cfg = app.animations.wave;
    if !cfg.enabled_for(surface) {
        return line;
    }
    let mode = super::theme::active_theme();
    let (bg_target, fg_target, bg_strength, fg_strength) = cfg.resolve_colors(mode);
    let is_transparent = mode == ThemeMode::Transparent;

    let mut out_spans: Vec<Span<'static>> = Vec::with_capacity(line.spans.len() + 4);
    let mut run_text = String::new();
    let mut run_style: Option<Style> = None;
    let mut col = 0usize;

    for span in line.spans {
        let base_style = span.style;
        for ch in span.content.chars() {
            let cw = ch.width().unwrap_or(0);
            let alpha = wave_alpha(col, row, card_width, spinner_tick, &cfg);
            let styled = if alpha >= cfg.min_alpha {
                let new_bg = match base_style.bg {
                    Some(base_bg @ Color::Rgb(_, _, _)) => {
                        Some(blend_rgb(base_bg, bg_target, alpha * bg_strength))
                    }
                    Some(Color::Reset) | None
                        if is_transparent && alpha >= TRANSPARENT_BG_THRESHOLD =>
                    {
                        let lift =
                            (alpha - TRANSPARENT_BG_THRESHOLD) / (1.0 - TRANSPARENT_BG_THRESHOLD);
                        Some(blend_rgb(
                            TRANSPARENT_WAVE_BASE,
                            bg_target,
                            lift * bg_strength,
                        ))
                    }
                    other => other,
                };
                let new_fg = match base_style.fg {
                    Some(base_fg @ Color::Rgb(_, _, _)) => {
                        Some(blend_rgb(base_fg, fg_target, alpha * fg_strength))
                    }
                    other => other,
                };
                let mut s = base_style;
                if let Some(bg) = new_bg {
                    s = s.bg(bg);
                }
                if let Some(fg) = new_fg {
                    s = s.fg(fg);
                }
                s
            } else {
                base_style
            };

            if run_style == Some(styled) {
                run_text.push(ch);
            } else {
                if let Some(prev) = run_style.replace(styled) {
                    out_spans.push(Span::styled(std::mem::take(&mut run_text), prev));
                }
                run_text.push(ch);
            }
            col += cw;
        }
    }

    if let Some(prev) = run_style {
        out_spans.push(Span::styled(run_text, prev));
    }

    Line::from(out_spans)
}

/// Write the documented default template to `path`, refusing to overwrite unless `force`.
pub fn write_default_template(path: &Path, force: bool) -> Result<(), String> {
    if path.exists() && !force {
        return Err(format!(
            "appearance file already exists at {} (pass --force to overwrite)",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }
    std::fs::write(path, DEFAULT_APPEARANCE_YAML)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    Ok(())
}

/// Human-editable template written by `luna theme init`.
pub const DEFAULT_APPEARANCE_YAML: &str = r##"# Luna external appearance & animation configuration.
# Location: ~/.luna/appearance.yaml (override with $LUNA_APPEARANCE)
# Changes are hot-reloaded automatically within ~1s — no recompile needed.
# Every field is optional; remove any line to fall back to the built-in default.
# Colors accept "#RRGGBB", "#RGB", "rgb(r, g, b)", or "reset".

animations:
  # Live animation tick interval in milliseconds (16..=500; default 50 = 20 FPS).
  tick_ms: 50
  # Landing shower tick interval in milliseconds (16..=500; default 33 = ~30 FPS).
  landing_tick_ms: 33

  # Spinner glyphs used across running tool cards, thinking headers, tabs, modals.
  spinner_frames: ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
  # Breathing streaming cursor at the end of live assistant text.
  cursor_frames: ["▍", "▌", "▍", "▏"]
  # Active todo row glyph sequence.
  todo_active_frames: ["|", "/", "-", "\\"]
  # Background-job indicator arrow sequence in the composer hint row.
  job_arrow_frames: ["↓", "↘", "→", "↗"]
  # Voice waveform bar characters ordered low -> high amplitude.
  voice_waveform_chars: ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"]
  # Length of the composer `esc interrupt` scanner bar.
  scanner_len: 8
  # Animation ticks each compaction spinner frame holds.
  compaction_spin_hold: 2

  # Full-box smooth water-wave highlight (true-color RGB blending, zero block chars).
  wave:
    enabled: true
    # Direction: left_to_right (matches text flow) | right_to_left | ping_pong
    direction: left_to_right
    # Optional explicit tint overrides (omit to use smart dark/light defaults):
    # color: "#ffffff"
    # fg_color: "#ffffff"
    # bg_strength: 0.18
    # fg_strength: 0.45
    # Gaussian crest width in columns (bigger = softer, wider wave).
    width: 7.5
    # Travel speed in columns per tick.
    speed: 1.85
    # Diagonal column offset per row (tilts the wavefront like flowing water).
    slant: 1.8
    # Sinusoidal liquid bend amplitude in columns (0 = straight diagonal).
    curve: 1.6
    # Wavefront bend frequency across rows.
    curve_freq: 0.55
    # Subtle trailing secondary ripple (0.0 disables it).
    secondary_strength: 0.38
    # Columns between primary crest and trailing ripple.
    secondary_offset: 11.0
    # Calm pause (in virtual columns) between successive waves.
    cycle_gap: 22.0
    # Skip blending below this intensity threshold to keep ANSI output lean.
    min_alpha: 0.025
    # Where the smooth wave applies:
    apply_to_tools: true
    apply_to_thinking: true
    apply_to_compaction: true
    # Smoothly brighten the left `│` rail as the wave enters column 0.
    rail_glow: true

# Optional color overrides per mode/variant.
# Uncomment any field to customize without touching Rust code.
colors:
  dark:
    # bg_canvas: "#050507"
    # bg_surface: "#0f1014"
    # bg_elevated: "#15171d"
    # bg_code: "#0a0b0e"
    # bg_selected: "#1e222e"
    # bg_selection: "#34446c"
    # border_subtle: "#2e323e"
    # accent_coral: "#ff7448"
    # accent_plan: "#56a8ff"
    # accent_auto: "#fabc48"
    # text_primary: "#f6f7fa"
    # text_muted: "#9ea6b6"
    # text_dim: "#808898"
    # green_ok: "#4ad680"
    # red_err: "#f85c6c"
    # yellow_warn: "#f5c458"
    # cyan_link: "#52c4f6"
    # scanner_trail: ["#c45232", "#763020", "#3c1a12"]
    # picker_sweep: ["#c45232", "#763020", "#3c1a12"]
  # light: {}
  # transparent: {}
  # dark_colourful: {}
  # light_colourful: {}
  # transparent_colourful: {}
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_spec_parses_hex_rgb_and_reset() {
        assert_eq!(ColorSpec::parse("#fff").unwrap(), Color::Rgb(255, 255, 255));
        assert_eq!(ColorSpec::parse("#0f1014").unwrap(), Color::Rgb(15, 16, 20));
        assert_eq!(
            ColorSpec::parse("rgb(10, 20, 30)").unwrap(),
            Color::Rgb(10, 20, 30)
        );
        assert_eq!(ColorSpec::parse("reset").unwrap(), Color::Reset);
        assert!(ColorSpec::parse("#12345").is_err());
        assert!(ColorSpec::parse("not-a-color").is_err());
    }

    #[test]
    fn default_appearance_yaml_parses_cleanly() {
        let app = Appearance::from_yaml(DEFAULT_APPEARANCE_YAML).expect("template parses");
        assert!(app.animations.wave.enabled);
        assert_eq!(app.animations.wave.direction, WaveDirection::LeftToRight);
        assert_eq!(app.animations.tick_ms, DEFAULT_ANIMATION_TICK_MS);
        assert!(!app.animations.spinner_frames.is_empty());
    }

    #[test]
    fn empty_frame_arrays_fall_back_to_defaults() {
        let yaml = r#"
animations:
  spinner_frames: []
  cursor_frames: []
  todo_active_frames: []
  job_arrow_frames: []
  voice_waveform_chars: []
"#;
        let app = Appearance::from_yaml(yaml).expect("parses");
        assert_eq!(
            app.animations.spinner_frames.len(),
            DEFAULT_SPINNER_FRAMES.len()
        );
        assert_eq!(
            app.animations.cursor_frames.len(),
            DEFAULT_CURSOR_FRAMES.len()
        );
        assert_eq!(
            app.animations.todo_active_frames.len(),
            DEFAULT_TODO_ACTIVE_FRAMES.len()
        );
        assert_eq!(
            app.animations.job_arrow_frames.len(),
            DEFAULT_JOB_ARROW_FRAMES.len()
        );
        assert_eq!(
            app.animations.voice_waveform_chars.len(),
            DEFAULT_VOICE_WAVEFORM_CHARS.len()
        );
    }

    #[test]
    fn partial_color_override_only_changes_specified_token() {
        let yaml = r##"
colors:
  dark:
    accent_coral: "#00ff88"
"##;
        let app = Appearance::from_yaml(yaml).expect("parses");
        let patched = app.apply_palette(
            ThemeMode::Dark,
            ThemeVariant::Default,
            super::super::theme::DARK_PALETTE,
        );
        assert_eq!(patched.accent_coral, Color::Rgb(0, 255, 136));
        assert_eq!(
            patched.bg_surface,
            super::super::theme::DARK_PALETTE.bg_surface
        );
    }

    #[test]
    fn wave_alpha_is_smooth_bounded_and_moves_left_to_right() {
        let cfg = WaveConfig::default();
        let a_early = wave_alpha(5, 0, 60, 15, &cfg);
        let a_late = wave_alpha(30, 0, 60, 29, &cfg);
        assert!((0.0..=1.0).contains(&a_early));
        assert!((0.0..=1.0).contains(&a_late));
        assert!(a_early > 0.5, "expected crest near col 5, got {a_early}");
        assert!(a_late > 0.5, "expected crest near col 30, got {a_late}");
    }

    #[test]
    fn apply_wave_preserves_text_and_blends_bg_smoothly() {
        let line = Line::from(vec![
            Span::styled(
                "│",
                Style::default()
                    .fg(Color::Rgb(255, 116, 72))
                    .bg(Color::Rgb(15, 16, 20)),
            ),
            Span::styled(
                "  $ cargo test                              ",
                Style::default()
                    .fg(Color::Rgb(246, 247, 250))
                    .bg(Color::Rgb(15, 16, 20)),
            ),
        ]);
        let original_text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let waved = apply_wave_to_line(line, 1, 45, 20, WaveSurface::Tool);
        let waved_text: String = waved.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            original_text, waved_text,
            "wave must never replace text with glyphs"
        );
        assert!(
            waved.spans.len() > 2,
            "smooth wave should produce multiple blended RGB spans"
        );
    }
}
