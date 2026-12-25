# External Appearance File & Smooth Full-Box Water-Wave Animation

## Intent

Two improvements to Luna's active-running TUI visuals:

1. Replace the flat left-rail-only pulse and the thin indeterminate progress track (`────━━━  running…`) inside running tool cards with a **smooth, full-box white water-wave highlight** that glides continuously across every row and column of the active box using per-column true-color RGB alpha blending (zero block characters).
2. Move **all** TUI colors and animation parameters into an external YAML file (`~/.luna/appearance.yaml`, overridable via `$LUNA_APPEARANCE`) so users can design, tweak, and hot-reload Luna's look without recompiling.

## Constraints

- **No local cargo commands except `cargo fmt`.** All compile, clippy, test, and release checks run in GitHub Actions CI.
- **No blocky characters** (`░▒▓█`) for the wave — preserve original glyphs/spaces and interpolate true-color RGB smoothly with a Gaussian crest + curved diagonal wavefront + soft secondary ripple.
- **Zero regressions to accessibility**: `NO_COLOR`, `TERM=dumb`, and `LUNA_REDUCED_MOTION=1` automatically disable wave motion and keep clean static styling.
- **Fail-safe external config**: missing file uses built-in defaults; malformed YAML or invalid color strings warn via `tracing` and keep the last valid appearance (never panic or break the TUI).
- **Centralized theme**: all colors and animation frames resolve through `appearance.rs` / `theme.rs`.

## Approaches Considered

1. **External `~/.luna/appearance.yaml` with throttled mtime hot-reload (selected)**
   - Clean separation from `config.yaml` (no `deny_unknown_fields` churn or cluttering core config).
   - Every field optional (partial overrides merge cleanly over built-in defaults).
   - Hot-reloads within ~1s of saving the file — zero restart or recompile.
   - `luna theme init [--force]` and `luna theme path` let users scaffold and locate the file easily.
2. **Embedding colors & animation keys in `~/.luna/config.yaml` (rejected)**
   - Bloats core config with ~60+ visual keys and risks breaking strict schema validation when users experiment.

## Design Details

### File Resolution & Hot-Reload

- Path: `$LUNA_APPEARANCE` if set and non-empty, else `<home_dir>/.luna/appearance.yaml` (via `harness_core::config::home_dir()`).
- Checked at most once per second on render/tick via file `metadata().modified()` (no disk read unless mtime changed).
- Stored behind `OnceLock<RwLock<CacheState>>` with `Arc<Appearance>` snapshots so zero memory is leaked on reload.

### Smooth Full-Box Water-Wave Shader

- Default direction: **`left_to_right`** (matching column 3 where tool text begins after `│  `), configurable to `right_to_left` or `ping_pong`.
- Continuous phase advances at `wave.speed` columns per animation tick (`tick_ms` default `50ms` = 20 FPS, user-configurable `16..=500ms`).
- Per-row diagonal slant (`slant`) plus gentle sinusoidal liquid curvature (`curve`, `curve_freq`) bends the wavefront organically like water.
- Primary crest uses a smooth Gaussian bell curve (`exp(-0.5 * (d / sigma)^2)`) plus a softer trailing secondary ripple (`secondary_strength`, `secondary_offset`).
- Blends cell background toward `wave.color` and cell foreground toward `wave.fg_color` (separate smart defaults for dark/transparent vs light modes).
- Adjacent cells resolving to identical `(fg, bg, modifiers)` are coalesced into single `Span`s to keep ANSI output compact and flicker-free.
- Left rail (`│`) smoothly rides the wave highlight when `rail_glow` is enabled.
- Removes the old `build_indeterminate_track_spans` row (`────━━━  running…`) from running tool cards; determinate progress bars (real `%`/bytes/speed/ETA from downloads) remain.

### External YAML Schema

```yaml
colors:
  dark: { ... }          # optional overrides over DARK_PALETTE
  light: { ... }         # optional overrides over LIGHT_PALETTE
  transparent: { ... }   # optional overrides over TRANSPARENT_PALETTE
  dark_colourful: { ... }
  light_colourful: { ... }
  transparent_colourful: { ... }

animations:
  tick_ms: 50
  landing_tick_ms: 33
  spinner_frames: ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
  cursor_frames: ["▍", "▌", "▍", "▏"]
  todo_active_frames: ["|", "/", "-", "\\"]
  job_arrow_frames: ["↓", "↘", "→", "↗"]
  voice_waveform_chars: ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"]
  scanner_len: 8
  compaction_spin_hold: 2
  wave:
    enabled: true
    direction: left_to_right   # left_to_right | right_to_left | ping_pong
    color: "#ffffff"           # optional override (mode-aware defaults when omitted)
    fg_color: "#ffffff"
    bg_strength: 0.18
    fg_strength: 0.45
    width: 7.5
    speed: 1.85
    slant: 1.8
    curve: 1.6
    curve_freq: 0.55
    secondary_strength: 0.38
    secondary_offset: 11.0
    cycle_gap: 22.0
    min_alpha: 0.025
    apply_to_tools: true
    apply_to_thinking: true
    apply_to_compaction: true
    rail_glow: true
```

## Non-Goals

- Changing web UI CSS/animations (scoped strictly to the Rust terminal/TUI harness).
- Running local cargo builds/tests (CI runs `fmt`, `clippy`, `test`, and `release`).
