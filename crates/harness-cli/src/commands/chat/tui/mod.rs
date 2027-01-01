//! Full-screen `ratatui` TUI modeled after OpenCode's interface.
//!
//! Layout & components:
//! - [`theme`]: OpenCode charcoal/coral palette, geometric `luna` logo, model/provider formatting
//! - [`markdown`]: `pulldown-cmark` to wrapped `ratatui::text::Line`s
//! - [`state`]: `TuiState`, `AgentMode`, `ComposerState`, `ActiveModal`, session tabs
//! - [`render`]: top session tabs, centered landing screen, scrollable transcript, pinned composer
//! - [`input`]: `crossterm::event::EventStream` keyboard, mouse, and paste handling
//! - [`actions`]: turn lifecycle, slash commands, session switching, pickers

pub(in crate::commands::chat) mod actions;
pub(crate) mod appearance;
mod input;
mod markdown;
pub(crate) mod onboarding;
mod render;
pub(in crate::commands::chat::tui) mod session_lock;
pub(crate) mod settings_view;
pub(crate) mod state;
pub(in crate::commands::chat) mod theme;
pub(crate) mod web_bridge;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Minimum gap between worker-turn syncs while a background turn streams: keeps redraw latency
/// snappy without re-querying the store on every keystroke.
const WORKER_SYNC_INTERVAL_MS: u64 = 250;
/// Minimum gap between subagent-panel refreshes: the inspector is informational, so a half-second
/// cadence stays smooth without hammering the store.
const SUBAGENT_REFRESH_INTERVAL_MS: u64 = 500;
/// Minimum gap between elapsed-timer snapshot bumps on animation ticks.
const ELAPSED_REFRESH_INTERVAL_MS: u64 = 250;
/// Maximum number of ready WebSocket events drained per event-loop turn before
/// yielding back to `tokio::select!` (keeps input responsive during bursts).
const MAX_REMOTE_EVENT_BATCH: usize = 64;
/// Streaming frame coalesce interval (~30 fps).
const STREAM_COALESCE_INTERVAL: Duration = Duration::from_millis(33);

/// Idle wake cadence for minute-granularity quota countdowns (avoids waking every 1s when idle).
const IDLE_QUOTA_CLOCK_INTERVAL: Duration = Duration::from_secs(15);
/// Minimum gap between daemon bypass-state polls when `opencode-free` is active.
const BYPASS_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Background-job poll cadence while at least one non-daemon shell job is running.
const BG_JOBS_REFRESH_ACTIVE_INTERVAL: Duration = Duration::from_secs(2);
/// Background-job poll cadence while a turn is active with no tracked job yet
/// (catches `background: true` / `wait_ms_before_async` spawns without waiting for idle).
const BG_JOBS_REFRESH_TURN_INTERVAL: Duration = Duration::from_secs(3);
/// Background-job poll cadence while no background shell job is active (safety net alongside WS).
const BG_JOBS_REFRESH_IDLE_INTERVAL: Duration = Duration::from_secs(15);

fn bg_jobs_poll_interval(has_jobs: bool, turn_active: bool) -> Duration {
    if has_jobs {
        BG_JOBS_REFRESH_ACTIVE_INTERVAL
    } else if turn_active {
        BG_JOBS_REFRESH_TURN_INTERVAL
    } else {
        BG_JOBS_REFRESH_IDLE_INTERVAL
    }
}

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    EventStream,
};
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use futures_util::StreamExt;
use harness_core::{HarnessError, SessionBinding, SessionStore, TurnOutcome};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio_util::sync::CancellationToken;

use super::commands::Feature;
use super::helpers::IdleMemoryPass;
use super::history::{
    adjust_history_cursor, merge_prompt_history_file, prompt_history_file_entries,
    prompt_history_from_turns,
};
use super::interactive::state::{Env, Flow};
use super::render::parse_turns_from_history;
use super::setup::ChatRuntime;
use super::status::{
    refresh_provider_quota_owned, refresh_provider_status_if_needed, QUOTA_REFRESH_INTERVAL,
};
use super::todo;
use crate::commands::context_window::context_window;
use actions::{handle_background_turn_end, handle_turn_end, maybe_wake_work, run_slash_command};
use render::{draw, BypassIndicator, FeatureLandingItem, FooterInfo, LandingFeaturesStatus};
use state::{
    ActiveModal, AgentMode, BackgroundSession, ComposerState, LiveThinkingView, SlashPopupState,
    TuiState, TurnMeta,
};
use theme::shorten_cwd;

/// Ensures raw mode, mouse capture, bracketed paste, terminal background sync,
/// and the alternate screen are always restored.
struct TuiTerminalGuard {
    last_terminal_bg: Option<ratatui::style::Color>,
}

impl TuiTerminalGuard {
    fn enter() -> Result<Self, HarnessError> {
        crossterm::terminal::enable_raw_mode()?;
        if let Err(e) = crossterm::execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        ) {
            let _ = crossterm::terminal::disable_raw_mode();
            return Err(e.into());
        }
        // Kitty keyboard enhancement: makes Shift+Enter, Ctrl+Shift+O and
        // friends distinguishable instead of collapsing into their plain
        // counterparts. Best-effort only — terminals without support error
        // instead of ignoring the flags (the legacy Windows console API
        // returns "Keyboard progressive enhancement not implemented"), and
        // plain key decoding still works there, so failure must not abort
        // the TUI.
        let _ = crossterm::execute!(
            io::stdout(),
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
            )
        );
        Ok(Self {
            last_terminal_bg: None,
        })
    }

    /// Sync the terminal emulator's default background (OSC 11/111) to `bg` so
    /// padding, fractional-cell edges, and gutters match the active canvas.
    /// Best-effort: terminals that ignore dynamic color sequences keep working.
    fn sync_background(&mut self, bg: ratatui::style::Color) {
        if let Some(seq) = theme::terminal_bg_sync_sequence(self.last_terminal_bg, bg) {
            use std::io::Write;
            let mut out = io::stdout();
            let _ = out.write_all(seq.as_bytes());
            let _ = out.flush();
            self.last_terminal_bg = Some(bg);
        }
    }
}

impl Drop for TuiTerminalGuard {
    fn drop(&mut self) {
        // Restore the terminal profile's default background only if we changed it.
        if matches!(self.last_terminal_bg, Some(ratatui::style::Color::Rgb(..))) {
            use std::io::Write;
            let mut out = io::stdout();
            let _ = out.write_all(theme::OSC_RESET_BACKGROUND.as_bytes());
            let _ = out.flush();
        }
        // Separate best-effort pop (unsupported on the legacy Windows
        // console, as in `enter`) so its failure cannot skip teardown.
        let _ = crossterm::execute!(io::stdout(), crossterm::event::PopKeyboardEnhancementFlags);
        let _ = crossterm::execute!(
            io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// `LUNA_REDUCED_MOTION=1`: freeze spinner glyphs at frame 0. Cached once;
/// elapsed readouts still advance because they read wall-clock time.
pub(crate) fn reduced_motion() -> bool {
    static REDUCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *REDUCED.get_or_init(|| std::env::var("LUNA_REDUCED_MOTION").is_ok_and(|v| v == "1"))
}

/// Append a timestamped line to `$LUNA_TUI_TRACE` when tracing is enabled.
/// Diagnostics only: it lets a pty probe separate time spent inside a key handler from time spent
/// drawing, which a screenshot alone cannot show.
pub(crate) fn trace_event(label: &str) {
    use std::io::Write;
    let Some(path) = std::env::var_os("LUNA_TUI_TRACE") else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let _ = writeln!(file, "{:?} {label}", std::time::SystemTime::now());
}

/// Run the main TUI with the team grid already open (`luna team <name>`).
pub(in crate::commands::chat) async fn run_with_team_grid(
    runtime: &mut ChatRuntime,
    team_name: String,
) -> Result<(), HarnessError> {
    run(runtime, Some(team_name)).await
}

/// Run the full-screen OpenCode-style TUI until the user exits.
pub(in crate::commands::chat) async fn run(
    runtime: &mut ChatRuntime,
    open_team: Option<String>,
) -> Result<(), HarnessError> {
    let initial_lock = session_lock::TuiSessionLock::acquire(
        &crate::commands::web::runtime_dir(&runtime.config),
        &runtime.session_id,
    )?;
    runtime.ui.set_tui_mode(true);
    // Web-only: the system prompt is built per turn on the daemon, so the
    // rich-output block is enabled there via the bridge (best-effort at
    // startup; `WebBridge::set_session_tui_output`).
    let mut term_guard = TuiTerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut env = Env::new(runtime);
    theme::set_active_theme(env.config.display.theme, env.config.display.theme_variant);
    term_guard.sync_background(theme::bg_canvas());
    crate::startup_trace::mark("tui_terminal_entered");
    let onboarding_allowed = open_team.is_none();
    let mut st = init_tui_state(&mut env, open_team).await?;
    st.session_lock = Some(initial_lock);
    // Shared bridge: `setup::web_only` already connected the mandatory
    // daemon and created the event channel. Keep a `TuiState` mirror for
    // render paths that only receive `st`.
    st.web_bridge = env.web_bridge.clone();
    st.remote_event_rx = env.remote_event_rx.take();
    actions::hydrate_remote_active_turn(&env, &mut st).await;

    // First-run onboarding runs directly in the TUI, before any GitHub popup.
    if env.config.first_run && onboarding_allowed {
        st.modal = ActiveModal::Onboarding(Box::new(state::OnboardingState::new(&env.config)));
        st.modal_rect = None;
    }

    // Provider picker rows in the background (see the `provider_items` field): the modal
    // opens from cached rows and `apply_picker_load` folds these in when they land.
    // `picker_loading` stays set until the first load lands so an early `/model`
    // shows "Loading providers…" instead of an empty match.
    st.picker_loading = Some(env.current_provider.clone());
    {
        let tx = st.picker_tx.clone();
        let cred_manager = env.cred_manager.clone();
        let config_providers = env.config.providers.clone();
        let current_provider = env.current_provider.clone();
        let usage_db = env.config.paths.usage_db.clone();
        tokio::spawn(async move {
            let items = actions::build_provider_items_with_usage(
                cred_manager,
                Some(&config_providers),
                &current_provider,
                Some(&usage_db),
            )
            .await;
            let _ = tx.send(state::PickerLoad::Providers(items));
        });
    }

    // Startup chrome deferred off the critical path: the session tab strip,
    // the stored session name, and the session-pinned skills were all awaited
    // in `init_tui_state` before the first frame. They land on channels the
    // loop already polls — tabs via `tabs_refresh_rx`, name/pinned via a
    // `PickerLoad::StartupChrome` — and pop in without a redraw storm.
    {
        let store = env.store.clone();
        let tx = st.tabs_refresh_tx.clone();
        tokio::spawn(async move {
            if let Ok(sessions) = store.list().await {
                let _ = tx.send(sessions);
            }
        });
    }
    {
        let store = env.store.clone();
        let session_id = env.session_id.clone();
        let tx = st.picker_tx.clone();
        tokio::spawn(async move {
            let session_name = store
                .get(session_id.as_str())
                .await
                .map(|s| s.name)
                .unwrap_or_default();
            let session_pinned_skills = store
                .get_pinned_skills(session_id.as_str())
                .await
                .unwrap_or_default();
            let _ = tx.send(state::PickerLoad::StartupChrome {
                session_name,
                session_pinned_skills,
            });
        });
    }
    // Prompt history file half: `history.txt` is read on a blocking thread so
    // the first frame only carries the turn-derived seed. The loop merges the
    // file entries ahead of that seed when the read lands on `history_load_rx`.
    {
        let history_path = st.history_path.clone();
        let tx = st.history_load_tx.clone();
        tokio::spawn(async move {
            let entries = tokio::task::spawn_blocking(move || {
                prompt_history_file_entries(history_path.as_deref())
            })
            .await
            .unwrap_or_default();
            let _ = tx.send(entries);
        });
    }

    // Warm model catalog in the background so `/model` and context window sizing stay crisp.
    {
        let discovery = env.discovery.clone();
        let cred_manager = env.cred_manager.clone();
        let provider = env.current_provider.clone();
        tokio::spawn(async move {
            let _ = discovery.get_models(&provider, &cred_manager, false).await;
        });
    }

    let update_config = env.config.clone();
    let (update_tx, mut update_rx) =
        tokio::sync::mpsc::unbounded_channel::<crate::commands::update::UpdateStatus>();
    let mut update_rx_open = true;
    tokio::spawn(async move {
        if let Some(status) = crate::commands::update::check_at_launch(&update_config).await {
            let _ = update_tx.send(status);
        }
    });

    // Optional GitHub login check: never blocks the first frame, and never runs when the
    // user chose "Not now" before (`github.login_prompt: false`).
    let (github_tx, mut github_rx) =
        tokio::sync::mpsc::unbounded_channel::<crate::commands::github::GhStatus>();
    let mut github_rx_open = env.config.github.login_prompt;
    if github_rx_open {
        tokio::spawn(async move {
            let status = crate::commands::github::status().await;
            let _ = github_tx.send(status);
        });
    }

    // Bidirectional permission bridge for warm headless CLI drivers (`agy acp`,
    // `claude stream-json`, `codex app-server`): routes tool requests into Luna's
    // own approval policy (`ask` modal / `auto` / `yolo` / hard `deny`).
    let (cli_perm_tx, mut cli_perm_rx) = tokio::sync::mpsc::unbounded_channel::<(
        harness_providers::CliPermissionRequest,
        tokio::sync::oneshot::Sender<harness_providers::CliPermissionDecision>,
    )>();
    harness_providers::set_permission_bridge(Some(Arc::new(move |req| {
        let tx = cli_perm_tx.clone();
        Box::pin(async move {
            let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
            if tx.send((req, resp_tx)).is_err() {
                return harness_providers::CliPermissionDecision::Deny;
            }
            resp_rx
                .await
                .unwrap_or(harness_providers::CliPermissionDecision::Deny)
        })
    })));

    let tui_notifier = env.ui.tui_notifier();
    let mut events = input::EventReader::new(EventStream::new());

    let mut animation_period = appearance::animation_interval();
    let mut animation = tokio::time::interval(animation_period);
    animation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // No fixed idle interval: the loop sleeps until the next real deadline
    // (quota refresh, work wake, idle-memory pass) instead of waking every
    // two seconds to redraw an unchanged frame. When nothing is pending the
    // future stays pending forever and only real input wakes the loop.

    let mut needs_redraw = true;
    let mut first_frame = true;
    // Redraw coalescing while streaming: token deltas notify far faster than a
    // human can read, and every notify used to force a full snapshot clone +
    // frame. Cap streaming redraws at ~30 fps; real input (keys, resize,
    // turn end) still redraws immediately via `needs_redraw`.
    let mut last_draw_at: Option<std::time::Instant> = None;
    let mut pending_stream_redraw = false;
    let mut last_snapshot_version: u64 = u64::MAX;
    // In-flight tools deep-clone gate: the vec clone (args JSON, diff lines,
    // outputs) ran every frame. A cheap length fingerprint decides reuse;
    // verdict stamps change call/result lengths, so they never stale.
    let mut cached_tools: Vec<crate::commands::chat::render::TurnProcessItem> = Vec::new();
    let mut cached_tools_fp: Vec<(usize, usize, usize, u64, bool, usize)> = Vec::new();
    // Cached landing features: recomputing them cloned the pinned-skills list
    // and re-matched names on every single frame.
    let mut cached_pinned_skills: Vec<String> = Vec::new();
    let mut cached_pinned_source: Vec<String> = Vec::new();
    let mut cached_pinned_session: Vec<String> = Vec::new();
    // Throttle elapsed-timer snapshot bumps so `animation.tick()` does not force a full snapshot
    // clone on every spinner frame.
    let mut last_elapsed_bump: Option<std::time::Instant> = None;
    // The subagent inspector refresh replays a full transcript and re-reads the wing log;
    // at the 80ms animation tick that starved key input. 500ms is plenty for a live tail.
    let mut last_subagent_refresh: Option<std::time::Instant> = None;
    // `opencode-free` bypass footer indicator: daemon arm state is cached and
    // refreshed off-loop (throttled) only while that provider is active —
    // recovery runs in the daemon, so the TUI-local flag would be invisible
    // in web-only mode, and awaiting it inline would stall redraws.
    let cached_bypass: Arc<Mutex<Option<BypassIndicator>>> = Arc::new(Mutex::new(None));
    let bypass_in_flight = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut last_bypass_refresh: Option<std::time::Instant> = None;
    // Footer `↓ N shell ·` hint: refreshed on the same cadence as the bypass
    // indicator so detached jobs appear/disappear without opening the drawer.
    let mut last_bg_jobs_refresh: Option<std::time::Instant> = None;
    // Skip redundant full redraws when terminal mouse tracking reports sub-cell jitter on the
    // exact same `(column, row)` cell.
    let mut last_mouse_cell: Option<(u16, u16)> = None;
    // `sync_worker_turns` clones every subagent record; at the 80ms animation tick that
    // is pure waste while a delegate runs (its elapsed text changes once a second).
    let mut last_worker_sync: Option<std::time::Instant> = None;
    let mut snap = {
        let w = terminal.size().map(|s| s.width as usize).unwrap_or(100);
        env.ui.tui_snapshot(w)
    };

    loop {
        // Fold in an off-loop settle replay the moment it lands. This is a
        // cheap try_recv while pending and never waits on the replay itself —
        // the freeze this replaces was the inline replay blocking key input.
        if actions::apply_settle_replay(&mut env, &mut st).await {
            needs_redraw = true;
            pending_stream_redraw = false;
        }
        // Flush a coalesced streaming redraw once its deadline has passed
        // without blocking input (future waits inside `tokio::select!` below).
        if pending_stream_redraw
            && !needs_redraw
            && last_draw_at.is_none_or(|t| t.elapsed() >= STREAM_COALESCE_INTERVAL)
        {
            pending_stream_redraw = false;
            needs_redraw = true;
        }
        if needs_redraw {
            let t_draw = std::time::Instant::now();
            // Render current frame (never await env.agent.lock() here — the running turn holds it!).
            // Keep the thinking display, theme, and voice settings in step with `/settings` changes.
            st.auto_hide_thinking = env.config.display.auto_hide_thinking;
            st.block_limit = env.config.display.block_limit;
            st.voice_auto_send = env.config.voice.auto_send;
            appearance::maybe_reload();
            let desired_period = appearance::animation_interval();
            if desired_period != animation_period {
                animation_period = desired_period;
                animation = tokio::time::interval(animation_period);
                animation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            }
            theme::set_active_theme(env.config.display.theme, env.config.display.theme_variant);
            term_guard.sync_background(theme::bg_canvas());
            let w = terminal.size().map(|s| s.width as usize).unwrap_or(100);
            // Skip the snapshot clone when nothing the snapshot contains has
            // changed since the last frame (e.g. a redraw forced by the 1 Hz
            // clock tick or a no-op notify).
            let cur_version = env.ui.snapshot_version();
            if cur_version != last_snapshot_version || first_frame {
                snap = env.ui.tui_snapshot(w);
                last_snapshot_version = cur_version;
            }
            let reasoning_effort = st.reasoning_effort;
            let tools_snapshot: &Vec<crate::commands::chat::render::TurnProcessItem> = {
                let guard = env
                    .in_flight_tools
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let tool_fp = |it: &crate::commands::chat::render::TurnProcessItem| {
                    (
                        it.call_formatted.len(),
                        it.result_formatted.len(),
                        it.output.len(),
                        it.duration_secs
                            .map(|s| s.to_bits() as u64)
                            .unwrap_or(u64::MAX),
                        it.is_error,
                        it.diff_lines.len(),
                    )
                };
                let fresh = guard.len() == cached_tools_fp.len()
                    && guard
                        .iter()
                        .zip(cached_tools_fp.iter())
                        .all(|(it, fp)| tool_fp(it) == *fp);
                if !fresh {
                    cached_tools = guard.clone();
                    cached_tools_fp.clear();
                    cached_tools_fp.extend(guard.iter().map(tool_fp));
                }
                &cached_tools
            };
            let now_secs = harness_core::Config::current_unix_secs();
            let days_left = |until: Option<u64>| -> Option<u64> {
                until
                    .filter(|&u| u > now_secs)
                    .map(|u| (u - now_secs).div_ceil(86_400))
            };
            let pinned_skills = if cached_pinned_source == env.config.agent.pinned_skills
                && cached_pinned_session == st.session_pinned_skills
            {
                cached_pinned_skills.clone()
            } else {
                let mut v = env.config.agent.pinned_skills.clone();
                for s in &st.session_pinned_skills {
                    if !v.iter().any(|p| harness_plugins::names_match(p, s)) {
                        v.push(s.clone());
                    }
                }
                cached_pinned_source = env.config.agent.pinned_skills.clone();
                cached_pinned_session = st.session_pinned_skills.clone();
                cached_pinned_skills = v.clone();
                v
            };
            let features = LandingFeaturesStatus {
                mcp: FeatureLandingItem {
                    enabled: env.feature_toggles.enabled(Feature::Mcp),
                    disabled_days_left: days_left(env.config.features.mcp_disabled_until),
                },
                skills: FeatureLandingItem {
                    enabled: env.feature_toggles.enabled(Feature::Skills),
                    disabled_days_left: days_left(env.config.features.skills_disabled_until),
                },
                memory: FeatureLandingItem {
                    enabled: env.feature_toggles.enabled(Feature::Memory),
                    disabled_days_left: days_left(env.config.features.memory_disabled_until),
                },
                notes: FeatureLandingItem {
                    enabled: env.feature_toggles.enabled(Feature::Notes),
                    disabled_days_left: days_left(env.config.features.notes_disabled_until),
                },
                memory_mode: env.config.memory.mode,
                pinned_skills,
            };
            // Bypass indicator state — only for `opencode-free`; every other
            // provider gets None and the footer renders exactly as before.
            // Refreshed off-loop so redraws never stall on a daemon HTTP call.
            let bypass_armed = if env.current_provider.eq_ignore_ascii_case("opencode-free") {
                if last_bypass_refresh.is_none_or(|t| t.elapsed() >= BYPASS_REFRESH_INTERVAL)
                    && bypass_in_flight
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    last_bypass_refresh = Some(std::time::Instant::now());
                    let slot = cached_bypass.clone();
                    let in_flight = bypass_in_flight.clone();
                    let notify = tui_notifier.clone();
                    if let Some(bridge) = env.web_bridge.clone() {
                        tokio::spawn(async move {
                            if let Ok(state) = bridge.get_opencode_free_bypass().await {
                                let next = BypassIndicator {
                                    armed: state
                                        .get("armed")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false),
                                    resets: state
                                        .get("reset_count")
                                        .and_then(|v| v.as_u64())
                                        .unwrap_or(0),
                                    stage: state.get("stage").and_then(|v| v.as_u64()).unwrap_or(0)
                                        as u8,
                                };
                                let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                                let changed = guard.is_none_or(|prev| {
                                    prev.armed != next.armed
                                        || prev.resets != next.resets
                                        || prev.stage != next.stage
                                });
                                *guard = Some(next);
                                drop(guard);
                                if changed {
                                    notify.notify_one();
                                }
                            }
                            in_flight.store(false, Ordering::Release);
                        });
                    } else {
                        let usage = env.usage.clone();
                        tokio::spawn(async move {
                            let next = BypassIndicator {
                                armed: harness_core::quota_recovery::global_bypass().is_armed(),
                                resets: usage.bypass_reset_count().await,
                                stage: harness_core::quota_recovery::recovery_stage(),
                            };
                            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                            let changed = guard.is_none_or(|prev| {
                                prev.armed != next.armed
                                    || prev.resets != next.resets
                                    || prev.stage != next.stage
                            });
                            *guard = Some(next);
                            drop(guard);
                            if changed {
                                notify.notify_one();
                            }
                            in_flight.store(false, Ordering::Release);
                        });
                    }
                }
                let val = *cached_bypass.lock().unwrap_or_else(|e| e.into_inner());
                Some(val.unwrap_or(BypassIndicator {
                    armed: false,
                    resets: 0,
                    stage: 0,
                }))
            } else {
                None
            };
            let info = FooterInfo {
                provider: env.current_provider,
                model: env.current_model,
                reasoning_effort,
                approval_level: env.approval_level(),
                bypass_armed,
                session_id: env.session_id,
                in_flight_tools: tools_snapshot,
                features,
            };
            terminal.draw(|frame| draw(frame, &mut st, &snap, &info))?;
            if first_frame {
                first_frame = false;
                crate::startup_trace::mark("first_frame_drawn");
            }
            trace_event(&format!("draw {:?}", t_draw.elapsed()));
            needs_redraw = false;
            last_draw_at = Some(t_draw);
        }

        let has_bg_active = st
            .background_sessions
            .values()
            .any(|s| s.remote_turn_active);

        // Whether anything the user is looking at is moving. The animation arm
        // advances `spinner_tick` and forces a full redraw, so it must only run
        // while that redraw changes something on screen: this session's own
        // turn, a foreground compaction/distillation, a live modal, voice, the
        // diff roll, or a queued message waiting on this session. A busy
        // *background* tab or a lingering finished-delegate count used to keep
        // this true forever, redrawing at 12.5 fps (72 bytes a frame for one
        // tab glyph) while the viewed session sat completely idle.
        let main_activity = st.is_turn_active()
            || st.session_switching.is_some()
            || st.picker_loading.is_some()
            || env.compacting.load(Ordering::SeqCst)
            || env.ui.is_compacting()
            || snap.compacting.is_some()
            || snap.background_job_count > 0
            || actions::has_pending_worker_turns(&st)
            || matches!(
                st.modal,
                ActiveModal::SubagentInspector { .. }
                    | ActiveModal::JobInspector { .. }
                    | ActiveModal::SubagentsModal { .. }
                    | ActiveModal::Approval { asking: true, .. }
            )
            // The Colourful session picker sweeps its highlight; Default is
            // static, so only then does the open picker count as activity.
            || (matches!(st.modal, ActiveModal::SessionPicker { .. })
                && crate::commands::chat::tui::theme::active_variant()
                    == harness_core::ThemeVariant::Colourful)
            || st.voice_speaking_detected
            || st.voice_transcribing
            || st.voice_is_playing.load(Ordering::SeqCst)
            || st.is_diff_animating()
            || !st.queue.is_empty()
            || !st.deferred_commands.is_empty();

        // Sleep straight until the next timer-driven deadline. Everything else
        // in the idle arm is event-driven already (quota refresh notifies via
        // `tui_notifier`, the queue drains on turn end, completions arrive over
        // the bridge), so at true idle this future never completes and the loop
        // costs zero wakeups — the next keystroke, event or redraw is instant.
        let idle_deadline = {
            let mut next: Option<std::time::Instant> = None;
            let mut consider = |at: std::time::Instant| {
                next = Some(match next {
                    Some(cur) => cur.min(at),
                    None => at,
                });
            };
            // Quota countdown refresh (5 min cadence, only when a quota readout exists).
            // The countdown text turns over on a minute boundary, so wake on the
            // 1s clock cadence (still never past the fetch deadline) instead of
            // freezing the readout until the next fetch.
            if snap
                .tokenharbor_usage
                .as_ref()
                .is_some_and(|u| !u.accounts.is_empty())
            {
                consider(
                    (std::time::Instant::now() + IDLE_QUOTA_CLOCK_INTERVAL)
                        .min(st.quota_refreshed_at + QUOTA_REFRESH_INTERVAL),
                );
            }
            // Sleeping Work run wake (interruptible by queued input, checked on wake).
            if let Some(wake_at) = st.work_wake_at {
                consider(wake_at);
            }
            // Background-job refresh deadline: wake on schedule even at true
            // idle (no quota readout, no sweep) so the footer shell count never
            // lags behind daemon ground truth.
            {
                let bg_interval =
                    bg_jobs_poll_interval(snap.background_job_count > 0, st.is_turn_active());
                let next_bg = match last_bg_jobs_refresh {
                    Some(t) => t + bg_interval,
                    None => std::time::Instant::now(),
                };
                consider(next_bg);
            }
            // Watchdog sweep deadline: wake at true idle once per sweep
            // interval so missed job/delegate completions are re-polled
            // from daemon ground truth (the idle arm below runs the sweep
            // + pending-completion drain on this wake).
            if env.web_bridge.is_some() {
                let next_sweep = match st.last_watchdog_sweep {
                    Some(t) => t + actions::WATCHDOG_SWEEP_INTERVAL,
                    None => std::time::Instant::now(),
                };
                consider(next_sweep);
            }
            // One-shot idle memory pass after the transcript goes quiet.
            if !main_activity {
                if let Some(at) = st
                    .idle_pass
                    .next_deadline(st.turns.len(), env.config.memory.background_idle_secs)
                {
                    consider(at);
                }
            }
            // Approval prompt upkeep while a modal is asking/editing (the
            // approval activity notify keeps a waiting decision from timing
            // out; the animation arm covers this while a turn runs).
            if matches!(
                st.modal,
                ActiveModal::Approval { asking: true, .. }
                    | ActiveModal::Approval { reply: Some(_), .. }
            ) {
                consider(std::time::Instant::now() + Duration::from_secs(2));
            }
            next
        };

        // A command deferred while a turn held the agent lock runs here, as soon as the lock is
        // free. Deferring again cannot happen: the check above and this one use the same
        // non-blocking probe, so nothing re-queues forever.
        if !st.deferred_commands.is_empty() && !st.is_turn_active() {
            if let Some(cmd) = st.deferred_commands.pop_front() {
                let display = cmd.clone();
                needs_redraw = true;
                if run_slash_command(&mut env, &mut st, &mut terminal, &cmd, &display).await?
                    == Flow::Break
                {
                    break;
                }
            }
        }

        if env.web_bridge.as_ref().is_some_and(|b| b.take_resync()) {
            actions::resync_remote_session(&mut env, &mut st).await;
            needs_redraw = true;
        }

        tokio::select! {
            biased;

            maybe_ev = events.next() => {
                match maybe_ev {
                    Some(Ok(ev)) => {
                        let should_redraw = match &ev {
                            crossterm::event::Event::Mouse(m) => {
                                let cell = (m.column, m.row);
                                let unchanged_move = matches!(
                                    m.kind,
                                    crossterm::event::MouseEventKind::Moved
                                ) && last_mouse_cell == Some(cell);
                                last_mouse_cell = Some(cell);
                                !unchanged_move
                            }
                            crossterm::event::Event::Key(k) => {
                                k.kind != crossterm::event::KeyEventKind::Release
                            }
                            crossterm::event::Event::FocusGained
                            | crossterm::event::Event::FocusLost => false,
                            _ => true,
                        };
                        if input::handle_event(&mut env, &mut st, &mut terminal, ev).await? == Flow::Break {
                            break;
                        }
                        if st.promote_pending_modal() {
                            needs_redraw = true;
                        }
                        if should_redraw {
                            needs_redraw = true;
                        }
                    }
                    Some(Err(_)) | None => break,
                }
            }

            _ = tui_notifier.notified() => {
                // Coalesce streaming notifies: tokens arrive much faster than
                // 30 fps needs. Mark pending and let the select arm wake when
                // the next frame is due; real input/cancel arms bypass this.
                if last_draw_at.is_none_or(|t| {
                    t.elapsed() >= STREAM_COALESCE_INTERVAL
                }) {
                    needs_redraw = true;
                } else {
                    pending_stream_redraw = true;
                }
                actions::pump_voice_streaming_tts(&env, &mut st);
                if last_worker_sync
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(WORKER_SYNC_INTERVAL_MS))
                {
                    last_worker_sync = Some(std::time::Instant::now());
                    actions::sync_worker_turns(&env, &mut st).await;
                }
                let bg_interval =
                    bg_jobs_poll_interval(snap.background_job_count > 0, st.is_turn_active());
                if last_bg_jobs_refresh.is_none_or(|t| t.elapsed() >= bg_interval) {
                    last_bg_jobs_refresh = Some(std::time::Instant::now());
                    actions::spawn_refresh_background_job_count(&env);
                }
                if env.ui.take_compaction_completed() {
                    actions::apply_compaction_completed(&env, &mut st).await;
                }
                actions::drain_active_queue(&env, &mut st);
                // Completion wake: a job/subagent that finished while this
                // session sat idle (or whose event was lost to a dead
                // socket) pends a reacting turn; start it now that the
                // composer is quiet.
                if actions::drain_pending_completion_turn(&env, &mut st) {
                    needs_redraw = true;
                }
                // Watchdog: poll daemon ground truth on the sweep cadence
                // so a completion missed by the event stream is still
                // detected (bounded reads make the stream itself recover
                // fast; this is the safety net).
                let sweep_due = st
                    .last_watchdog_sweep
                    .is_none_or(|t| t.elapsed() >= actions::WATCHDOG_SWEEP_INTERVAL);
                if sweep_due && env.web_bridge.is_some() {
                    actions::watchdog_sweep(&env, &mut st).await;
                    if actions::drain_pending_completion_turn(&env, &mut st) {
                        needs_redraw = true;
                    }
                }
            }

            turn_res = async {
                if let Some(ref mut handle) = st.active_turn {
                    handle.await
                } else {
                    std::future::pending().await
                }
            } => {
                handle_turn_end(&mut env, &mut st, turn_res).await;
            }

            bg_done = poll_any_background_turn(&mut st.background_sessions), if has_bg_active => {
                if let Some((bg_id, turn_res)) = bg_done {
                    handle_background_turn_end(&env, &mut st, &bg_id, turn_res).await;
                    needs_redraw = true;
                }
            }

            maybe_remote = async {
                if let Some(ref mut rx) = st.remote_event_rx {
                    rx.recv().await
                } else {
                    std::future::pending().await
                }
            } => {
                if let Some(first_evt) = maybe_remote {
                    let mut force_redraw = !actions::is_streaming_delta_event(&first_evt);
                    actions::handle_remote_app_event(&mut env, &mut st, first_evt).await;
                    // Drain any already-queued WS events in one batch so bursty
                    // streaming deltas coalesce into a single redraw instead of
                    // stalling input/cancel behind one draw per token.
                    for _ in 1..MAX_REMOTE_EVENT_BATCH {
                        let next = st
                            .remote_event_rx
                            .as_mut()
                            .and_then(|rx| rx.try_recv().ok());
                        let Some(evt) = next else {
                            break;
                        };
                        if !actions::is_streaming_delta_event(&evt) {
                            force_redraw = true;
                        }
                        actions::handle_remote_app_event(&mut env, &mut st, evt).await;
                    }
                    if force_redraw
                        || last_draw_at.is_none_or(|t| t.elapsed() >= STREAM_COALESCE_INTERVAL)
                    {
                        needs_redraw = true;
                        pending_stream_redraw = false;
                    } else {
                        pending_stream_redraw = true;
                    }
                }
            }

            _ = async {
                if pending_stream_redraw && !needs_redraw {
                    let due = last_draw_at
                        .map(|t| t + STREAM_COALESCE_INTERVAL)
                        .unwrap_or_else(std::time::Instant::now);
                    tokio::time::sleep_until(tokio::time::Instant::from_std(due)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                pending_stream_redraw = false;
                needs_redraw = true;
            }

            maybe_picker = st.picker_rx.recv() => {
                if let Some(load) = maybe_picker {
                    let is_startup_chrome =
                        matches!(load, state::PickerLoad::StartupChrome { .. });
                    actions::apply_picker_load(&mut st, load);
                    // StartupChrome: `apply_picker_load` has no `Env`/`ui`, so
                    // the loop applies the deferred session name to the status
                    // line here, once per StartupChrome load.
                    if is_startup_chrome {
                        if let Some(name) = st.startup_session_name.clone() {
                            env.ui.set_session_name(&name);
                        }
                    }
                    needs_redraw = true;
                }
            }

            maybe_history = st.history_load_rx.recv() => {
                if let Some(file_entries) = maybe_history {
                    // The prompt-history seed prefix (first
                    // `startup_history_seed_len` entries of the composer's
                    // history) is the turn-derived seed; entries appended
                    // after startup stay at the tail inside the merge.
                    let seed_turns: Vec<String> = st
                        .composer
                        .prompt_history
                        .iter()
                        .take(st.startup_history_seed_len.min(
                            st.composer.prompt_history.len(),
                        ))
                        .cloned()
                        .collect();
                    let mut inserted_before_turns: usize = 0;
                    merge_prompt_history_file(
                        &mut st.composer.prompt_history,
                        &file_entries,
                        &seed_turns,
                        st.startup_history_seed_len,
                        |n| inserted_before_turns = n,
                    );
                    let old_cursor = st.composer.history_cursor;
                    st.composer.history_cursor = adjust_history_cursor(
                        old_cursor,
                        inserted_before_turns,
                        st.startup_history_seed_len,
                        st.composer.prompt_history.len(),
                    );
                    // If the cursor moved onto a different entry (the file
                    // half shifted the seed), refresh the composer text to
                    // the entry now under the cursor so Up/Down keeps showing
                    // the entry the user was on.
                    if st.composer.history_cursor != old_cursor {
                        if let Some(idx) = st.composer.history_cursor {
                            if let Some(entry) = st.composer.prompt_history.get(idx).cloned() {
                                st.composer.text = entry;
                                st.composer.cursor = st.composer.text.chars().count();
                            }
                        }
                    }
                    needs_redraw = true;
                }
            }

            maybe_tabs_refresh = st.tabs_refresh_rx.recv() => {
                if let Some(sessions) = maybe_tabs_refresh {
                    actions::apply_deferred_tabs_refresh(&env, &mut st, sessions).await;
                    needs_redraw = true;
                }
            }

            maybe_subagent_refresh = st.subagent_refresh_rx.recv() => {
                if let Some(snapshot) = maybe_subagent_refresh {
                    st.subagent_refresh_in_flight = false;
                    if actions::apply_subagent_refresh(&env, &mut st, snapshot) {
                        needs_redraw = true;
                    }
                    if st.subagent_refresh_queued {
                        st.subagent_refresh_queued = false;
                        actions::refresh_subagents_if_open(&env, &mut st);
                    }
                }
            }

            maybe_session_load = st.session_load_rx.recv() => {
                if let Some(load) = maybe_session_load {
                    actions::apply_session_load(&mut env, &mut st, load).await;
                    needs_redraw = true;
                }
            }

            maybe_voice_evt = st.voice_rx.recv() => {
                if let Some(evt) = maybe_voice_evt {
                    actions::handle_voice_event(&env, &mut st, evt).await;
                    needs_redraw = true;
                }
            }

            Some((req, reply_tx)) = cli_perm_rx.recv() => {
                if env.config.tools.approval == harness_core::ApprovalMode::Deny {
                    let _ = reply_tx.send(harness_providers::CliPermissionDecision::Deny);
                } else if env.approval_level() == harness_core::ApprovalLevel::Yolo {
                    let _ = reply_tx.send(harness_providers::CliPermissionDecision::AllowOnce);
                } else {
                    let (ap_tx, ap_rx) = tokio::sync::oneshot::channel();
                    let target = req
                        .arguments
                        .get("command")
                        .or_else(|| req.arguments.get("path"))
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .or_else(|| Some(req.title.clone()));
                    let approval_req = harness_core::ApprovalRequest {
                        tool: format!("{} · {}", req.driver.binary_name(), req.tool_name),
                        call_id: req.request_id.to_string(),
                        target,
                        diff: None,
                        arguments: req.arguments,
                        fallback_reason: None,
                        context: None,
                    };
                    st.pending_modals.push_back(state::PendingModal::Approval {
                        request_id: format!("cli-{}", uuid::Uuid::new_v4()),
                        req: approval_req,
                        resp_tx: ap_tx,
                    });
                    st.promote_pending_modal();
                    needs_redraw = true;
                    tokio::spawn(async move {
                        let decision = match ap_rx.await {
                            Ok(harness_core::ApprovalDecision::Run)
                            | Ok(harness_core::ApprovalDecision::RunWithArguments(_)) => {
                                harness_providers::CliPermissionDecision::AllowOnce
                            }
                            _ => harness_providers::CliPermissionDecision::Deny,
                        };
                        let _ = reply_tx.send(decision);
                    });
                }
            }

            maybe_update = update_rx.recv(), if update_rx_open => {
                update_rx_open = false;
                if let Some(status) = maybe_update {
                    st.update_status = Some(status.clone());
                    // Auto-check on open: offer the popup in place of the old
                    // landing/chrome notice line, but never over a live turn.
                    if st.modal_is_none() && !st.is_turn_active() && !st.remote_turn_active {
                        st.modal = ActiveModal::UpdateAvailable {
                            status,
                            expanded: false,
                            selected: 0,
                            scroll: 0,
                        };
                    }
                    needs_redraw = true;
                }
            }

            maybe_github = github_rx.recv(), if github_rx_open => {
                github_rx_open = false;
                if let Some(status) = maybe_github {
                    // Only ask when gh is installed but logged out, nothing else is
                    // on screen, and the user has not turned the prompt off.
                    if matches!(status, crate::commands::github::GhStatus::LoggedOut)
                        && env.config.github.login_prompt
                        && st.modal_is_none()
                        && !st.is_turn_active()
                        && !st.remote_turn_active
                    {
                        actions::open_github_login_popup(&mut st, true);
                        needs_redraw = true;
                    }
                }
            }

            github_login_event = async {
                match st.github_login.as_mut() {
                    Some(run) => run.events.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                actions::handle_github_login_event(&mut env, &mut st, github_login_event).await;
                needs_redraw = true;
            }

            _ = async {
                match st.voice_pending_autosend_at {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                actions::flush_voice_pending_autosend(&mut env, &mut st, &mut terminal).await?;
                needs_redraw = true;
            }

            maybe_approval_reply = st.approval_reply_rx.recv() => {
                if let Some(msg) = maybe_approval_reply {
                    if let ActiveModal::Approval {
                       request_id: _,
                        req,
                        asking,
                        reply,
                        reply_scroll,
                        error,
                        ..
                    } = &mut st.modal
                    {
                        if req.call_id == msg.call_id {
                            *asking = false;
                            match msg.result {
                                Ok(text) => {
                                    *reply = Some(text);
                                    *reply_scroll = 0;
                                    *error = None;
                                }
                                Err(err) => {
                                    *error = Some(err);
                                }
                            }
                            env.approval_activity.notify_one();
                            needs_redraw = true;
                        }
                    }
                }
            }

            _ = animation.tick(), if main_activity => {
                needs_redraw = true;
                // Bump snapshot_version directly (never `notify_tui()`, which would immediately
                // self-wake the `tui_notifier.notified()` branch and double-redraw) and throttle
                // elapsed-timer snapshots so spinner frames do not clone live text every tick.
                if last_elapsed_bump
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(ELAPSED_REFRESH_INTERVAL_MS))
                {
                    last_elapsed_bump = Some(std::time::Instant::now());
                    env.ui.bump_snapshot_version();
                }
                // Reduced motion: freeze spinner glyphs (elapsed readouts
                // still advance—they read wall-clock, not the tick).
                if !reduced_motion() {
                    st.spinner_tick = st.spinner_tick.wrapping_add(1);
                }
                if matches!(
                    st.modal,
                    ActiveModal::Approval {
                        editing_input: true,
                        ..
                    } | ActiveModal::Approval { asking: true, .. }
                ) {
                    env.approval_activity.notify_one();
                }
                if last_worker_sync
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(WORKER_SYNC_INTERVAL_MS))
                {
                    last_worker_sync = Some(std::time::Instant::now());
                    actions::sync_worker_turns(&env, &mut st).await;
                }
                let now = std::time::Instant::now();
                if last_subagent_refresh
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(SUBAGENT_REFRESH_INTERVAL_MS))
                {
                    last_subagent_refresh = Some(now);
                    actions::refresh_subagents_if_open(&env, &mut st);
                    if matches!(st.modal, ActiveModal::JobInspector { .. }) {
                        actions::refresh_job_inspector(&env, &mut st).await;
                    }
                }
                let bg_interval =
                    bg_jobs_poll_interval(snap.background_job_count > 0, st.is_turn_active());
                if last_bg_jobs_refresh.is_none_or(|t| t.elapsed() >= bg_interval) {
                    last_bg_jobs_refresh = Some(now);
                    actions::spawn_refresh_background_job_count(&env);
                }
                if env.ui.take_compaction_completed() {
                    actions::apply_compaction_completed(&env, &mut st).await;
                }
                actions::drain_active_queue(&env, &mut st);
                // Completion wake: a job/subagent that finished while this
                // session sat idle (or whose event was lost to a dead
                // socket) pends a reacting turn; start it now that the
                // composer is quiet.
                if actions::drain_pending_completion_turn(&env, &mut st) {
                    needs_redraw = true;
                }
                // Watchdog: poll daemon ground truth on the sweep cadence
                // so a completion missed by the event stream is still
                // detected (bounded reads make the stream itself recover
                // fast; this is the safety net).
                let sweep_due = st
                    .last_watchdog_sweep
                    .is_none_or(|t| t.elapsed() >= actions::WATCHDOG_SWEEP_INTERVAL);
                if sweep_due && env.web_bridge.is_some() {
                    actions::watchdog_sweep(&env, &mut st).await;
                    if actions::drain_pending_completion_turn(&env, &mut st) {
                        needs_redraw = true;
                    }
                }
            }

            _ = async {
                match idle_deadline {
                    Some(deadline) => {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline))
                            .await
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                // Deadline reached: handle only what is actually due, then loop
                // back to sleep. No unconditional redraw — an unchanged frame
                // must stay unchanged (that was the whole idle cost).
                let now = std::time::Instant::now();
                if st.quota_refreshed_at.elapsed() >= QUOTA_REFRESH_INTERVAL {
                    st.quota_refreshed_at = now;
                    tokio::spawn(refresh_provider_quota_owned(
                        env.ui.clone(),
                        env.current_provider.clone(),
                        env.current_model.clone(),
                        env.cred_manager.clone(),
                        Some(env.session_id.clone()),
                    ));
                }
                let bg_jobs_interval =
                    bg_jobs_poll_interval(snap.background_job_count > 0, st.is_turn_active());
                if last_bg_jobs_refresh.is_none_or(|t| t.elapsed() >= bg_jobs_interval) {
                    last_bg_jobs_refresh = Some(now);
                    actions::spawn_refresh_background_job_count(&env);
                }
                if maybe_wake_work(&env, &mut st) {
                    needs_redraw = true;
                }
                // Watchdog sweep at idle (see the deadline computation):
                // re-poll daemon ground truth and drain any completion
                // pend so a lost event never strands the session.
                let sweep_due = st
                    .last_watchdog_sweep
                    .is_none_or(|t| now.duration_since(t) >= actions::WATCHDOG_SWEEP_INTERVAL);
                if sweep_due && env.web_bridge.is_some() {
                    actions::watchdog_sweep(&env, &mut st).await;
                }
                if actions::drain_pending_completion_turn(&env, &mut st) {
                    needs_redraw = true;
                }
                let busy = st.active_turn.is_some()
                    || st.remote_turn_active
                    || env.compacting.load(Ordering::SeqCst)
                    || !st.queue.is_empty();
                if st.idle_pass.tick(
                    st.turns.len(),
                    busy,
                    env.config.memory.background_idle_secs,
                    now,
                ) {
                    if let Some(bridge) = &env.web_bridge {
                        let b = bridge.clone();
                        let sid = env.session_id.clone();
                        tokio::spawn(async move {
                            let _ = b.remember_session(&sid).await;
                        });
                    }
                }
                if matches!(
                    st.modal,
                    ActiveModal::Approval {
                        editing_input: true,
                        ..
                    } | ActiveModal::Approval { asking: true, .. }
                        | ActiveModal::Approval {
                            reply: Some(_),
                            ..
                        }
                ) {
                    env.approval_activity.notify_one();
                }
            }

            // Web-only: approval/sudo/clarify/job/delegate prompts arrive
            // as `AppEvent`s over the bridge WebSocket, not local channels.
        }
    }

    // Cancel any running turns cleanly so exit does not hang on a held agent mutex.
    st.current_cancel.cancel();

    // Web-only: lifecycle hooks run on the daemon session.
    // Clean up current active session if it was never used (no conversation).
    if st.turns.is_empty() && !st.is_turn_active() {
        if let Ok(record) = env.store.get(env.session_id).await {
            if record.message_count == 0 {
                let _ = env.store.delete_session(env.session_id).await;
            }
        }
    }
    // Also clean up any empty background sessions that were never used.
    for (bg_id, slot) in &st.background_sessions {
        if slot.turns.is_empty() && !slot.remote_turn_active {
            if let Ok(record) = env.store.get(bg_id).await {
                if record.message_count == 0 {
                    let _ = env.store.delete_session(bg_id).await;
                }
            }
        }
    }

    let session_record = env.store.get(env.session_id).await.ok();
    let session_id_copy = env.session_id.clone();
    drop(term_guard);
    runtime.ui.set_tui_mode(false);

    if let Some(record) = session_record {
        if record.message_count > 0 {
            if record.name.is_empty() {
                println!("Resume: luna --session {}", session_id_copy);
            } else {
                println!(
                    "Resume: luna --session {}    (name: {})",
                    session_id_copy, record.name
                );
            }
        }
    }
    Ok(())
}

async fn init_tui_state(
    env: &mut Env<'_>,
    open_team: Option<String>,
) -> Result<TuiState, HarnessError> {
    let replayed = env
        .store
        .replay_display(
            env.session_id.as_str(),
            env.config.session.resume_max_messages,
            None,
        )
        .await?;
    crate::startup_trace::mark("tui_replay_done");
    let turns = parse_turns_from_history(&replayed.history);
    let turn_meta: Vec<TurnMeta> = turns
        .iter()
        .map(|_| TurnMeta {
            mode: "Build".to_string(),
            model: env.current_model.clone(),
            output_tokens: None,
            stats: None,
        })
        .collect();

    let ctx_max = context_window(
        env.config,
        env.discovery.as_ref(),
        env.current_provider.as_str(),
        env.current_model.as_str(),
    );
    let (ctx_used, reasoning_effort, template_agent) = {
        let ag = env.agent.lock().await;
        // Score the gauge from the replay above instead of replaying the store a second
        // time through `estimate_session_tokens` — same measurement, one store read.
        let used = ag.estimate_tokens_for_history(&replayed.history).tokens;
        let effort = ag.reasoning_effort();
        let tmpl = ag.fork_for_session(
            ag.provider().clone(),
            SessionBinding {
                store: env.store.clone(),
                session_id: env.session_id.clone(),
                resume_max_messages: env.config.session.resume_max_messages,
            },
            Arc::new(|_| {}),
            effort,
            ag.config().context_window,
        );
        (used, effort, Arc::new(tmpl))
    };
    env.ui
        .set_status(env.current_model.as_str(), ctx_used, ctx_max);
    // Quota/status is a network fetch: spawn it like the picker/catalog
    // warm-ups instead of blocking the first frame on it. The readout pops
    // in via `notify_tui`; a missed first beat is invisible.
    {
        let ui = env.ui.clone();
        let provider = env.current_provider.clone();
        let model = env.current_model.clone();
        let creds = env.cred_manager.clone();
        let session_id = env.session_id.clone();
        tokio::spawn(async move {
            refresh_provider_status_if_needed(
                &ui,
                provider.as_str(),
                model.as_str(),
                &creds,
                Some(session_id.as_str()),
            )
            .await;
        });
    }

    // Deferred: the stored name/pinned land via `PickerLoad::StartupChrome`
    // (see `run`); the status line shows the session unnamed until then.
    todo::refresh_panel(&env.ui, &env.todo_scope);

    // Working mode and approvals are independent axes: derive each from its
    // own state (mode flags vs approval policy), never from the other.
    let mode = AgentMode::from(env.working_mode());
    env.ui
        .set_yolo(env.approval_level() == harness_core::ApprovalLevel::Yolo);
    env.ui.set_plan_mode(mode == AgentMode::Plan);
    env.ui.set_work_mode(mode == AgentMode::Work);

    let history_path = env
        .config
        .paths
        .sessions_db
        .parent()
        .map(|p| p.join("history.txt"));
    // Seed history from the replayed turns alone; the `history.txt` file half
    // is read on a blocking thread in `run` and merged in when it lands.
    let prompt_history = prompt_history_from_turns(&turns);
    let startup_history_seed_len = prompt_history.len();

    let cwd_label = shorten_cwd(&env.config.paths.workspace_root);

    let initial_turns_len = turns.len();
    let (picker_tx, picker_rx) = tokio::sync::mpsc::unbounded_channel();
    let (tabs_refresh_tx, tabs_refresh_rx) = tokio::sync::mpsc::unbounded_channel();
    let (subagent_refresh_tx, subagent_refresh_rx) = tokio::sync::mpsc::unbounded_channel();
    let (history_load_tx, history_load_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_load_tx, session_load_rx) = tokio::sync::mpsc::unbounded_channel();
    let (approval_reply_tx, approval_reply_rx) = tokio::sync::mpsc::unbounded_channel();
    let (voice_tx, voice_rx) = tokio::sync::mpsc::unbounded_channel();
    let voice_speech_queue = crate::commands::voice::VoiceSpeechQueue::new();
    let voice_is_playing = voice_speech_queue.is_playing();
    // Voice mode defaults as turned off on startup and is only activated when explicitly triggered by the user.
    let voice_active = false;
    let mut st = TuiState {
        turns,
        turn_meta,
        process_expanded: !env.config.display.auto_collapse,
        auto_hide_thinking: env.config.display.auto_hide_thinking,
        block_limit: env.config.display.block_limit,
        expanded_thinking: HashSet::new(),
        expanded_tools: HashSet::new(),
        expanded_turns: HashSet::new(),
        collapsed_turns: HashSet::new(),
        expanded_live_thinking: HashSet::new(),
        expanded_live_tools: HashSet::new(),
        live_thinking_view: LiveThinkingView::Tail,
        reasoning_effort,
        pending_model_choice: None,
        pending_subagent_choice: None,
        mode,
        composer: ComposerState {
            prompt_history,
            ..Default::default()
        },
        tabs: Vec::new(),
        total_sessions_count: 0,
        hit_boxes: Vec::new(),
        transcript_hit_boxes: Vec::new(),
        composer_hit_boxes: Vec::new(),
        hint_hit_boxes: Vec::new(),
        hover_hit_boxes: Vec::new(),
        settings_hit_boxes: Vec::new(),
        pointer: None,
        last_click: None,
        click_count: 0,
        modal_rect: None,
        composer_area: (0, 0, 0, 0),
        composer_input_area: (0, 0, 0, 0),
        composer_scroll_off: 0,
        composer_selection: None,
        transcript_area: (0, 0, 0, 0),
        transcript_start: 0,
        transcript_visible_text: Vec::new(),
        selection: None,
        pending_transcript_click: None,
        selection_notice: None,
        scroll_from_bottom: 0,
        scroll_anchor_top: None,
        max_scroll: 0,
        modal: ActiveModal::None,
        slash_popup: SlashPopupState::default(),
        queue: VecDeque::new(),
        decision_gate: None,
        deferred_commands: VecDeque::new(),
        settle_replay: None,
        current_cancel: CancellationToken::new(),
        active_turn: None,
        active_goal: None,
        active_work: None,
        work_wake_at: None,
        current_query: String::new(),
        turn_start: std::time::Instant::now(),
        quota_refreshed_at: std::time::Instant::now(),
        idle_pass: IdleMemoryPass::new(initial_turns_len),
        pending_job_turn: None,
        pending_delegate_turn: None,
        last_watchdog_sweep: None,
        watchdog_known_jobs: std::collections::HashSet::new(),
        watchdog_known_subs: std::collections::HashSet::new(),
        pending_images: Arc::new(Mutex::new(Vec::new())),
        history_path,
        ctrl_c_armed: None,
        esc_armed: None,
        spinner_tick: 0,
        cwd_label,
        // Deferred off-loop at startup (see `run`): `PickerLoad::StartupChrome`
        // fills these in when the store reads land, so neither sits between
        // the terminal opening and its first frame.
        session_pinned_skills: Vec::new(),
        startup_session_name: None,
        version: env!("CARGO_PKG_VERSION").to_string(),
        update_status: None,
        github_login: None,
        last_rendered_rect: (120, 34),
        // Filled in by a background task right after init (see `run`): the picker rows need
        // a credential-file re-read and a usage-ledger aggregation, neither of which should
        // sit between the terminal opening and its first frame. `apply_picker_load` folds
        // the result into the picker (open or not) when it lands.
        provider_items: Vec::new(),
        picker_loading: None,
        picker_tx: picker_tx.clone(),
        picker_rx,
        session_switching: None,
        session_load_tx,
        session_load_rx,
        approval_reply_tx,
        approval_reply_rx,
        voice_active,
        voice_cancel: None,
        voice_speech_queue,
        voice_is_playing,
        voice_speaking_detected: false,
        voice_transcribing: false,
        voice_audio_level: 0.0,
        voice_auto_send: env.config.voice.auto_send,
        voice_pending_autosend_at: None,
        voice_stream_offset: 0,
        voice_stream_in_code: false,
        voice_spoken_any: false,
        voice_ack_sent: false,
        voice_reply_cancel: None,
        voice_tx,
        voice_rx,
        settled_cache: state::SettledTranscriptCache::default(),
        subagent_inspector_cache: state::SubagentInspectorCache::default(),
        team_grid: None,
        subagent_inspector_revision: 0,
        live_content_cache: state::LiveContentCache::default(),
        live_reasoning_cache: state::LiveReasoningCache::default(),
        template_agent,
        background_sessions: HashMap::new(),
        pending_modals: VecDeque::new(),
        orphan_pending_modals: HashMap::new(),
        memory_project_filter: None,
        compacted_added: 0,
        compacted_deleted: 0,
        session_max_added: 0,
        session_max_deleted: 0,
        diff_anim_from_added: 0,
        diff_anim_from_deleted: 0,
        diff_anim_target_added: 0,
        diff_anim_target_deleted: 0,
        diff_anim_start: None,
        active_item_cache: Vec::new(),
        diff_cache_fingerprint: 0,
        diff_cache_added: 0,
        diff_cache_deleted: 0,
        diff_cache_valid: false,
        session_lock: None,
        web_bridge: None,
        remote_turn_active: false,
        tabs_refresh_tx,
        tabs_refresh_rx,
        subagent_refresh_tx,
        subagent_refresh_rx,
        subagent_refresh_in_flight: false,
        subagent_refresh_queued: false,
        history_load_tx,
        history_load_rx,
        startup_history_seed_len,
        remote_event_rx: None,
        todo_diff: state::TodoDiffState::default(),
    };
    if voice_active {
        actions::activate_voice(env, &mut st).await;
    }
    // Team launch (`luna team <name>`) or resuming a team member session:
    // seed the grid view so Ctrl+T / /team open work without a lookup, and
    // open the grid immediately on explicit team launch.
    {
        let binding = harness_core::team::team_binding_for_session(env.session_id.as_str());
        let launch_manifest = match (&open_team, &binding) {
            (Some(_), Some(b)) => Some(b.manifest.clone()),
            (Some(name), None) => harness_core::team::load_team(name).ok(),
            (None, Some(b)) => Some(b.manifest.clone()),
            (None, None) => None,
        };
        if let Some(manifest) = launch_manifest {
            let states = harness_core::team::read_all_member_states(&manifest);
            let selected = manifest
                .members
                .iter()
                .position(|m| {
                    harness_core::team::member_session_id(&manifest.name, &m.name)
                        == *env.session_id
                })
                .or_else(|| manifest.members.iter().position(|m| m.is_orchestrator))
                .unwrap_or(0)
                .min(states.len().saturating_sub(1));
            st.team_grid = Some(state::TeamGridView {
                manifest: manifest.clone(),
                states,
                selected: selected.min(manifest.members.len().saturating_sub(1)),
                input: String::new(),
                input_cursor: 0,
                show_board: false,
                board_scroll: 0,
                card_rects: Vec::new(),
            });
            if open_team.is_some() {
                st.modal = state::ActiveModal::TeamGrid;
            }
        }
    }
    // Tabs are deferred off-loop at startup (see `run`): the first frame
    // draws with an empty strip and `apply_deferred_tabs_refresh` pops the
    // real tabs in when the listing lands.
    crate::startup_trace::mark("tui_state_ready");
    Ok(st)
}

async fn poll_any_background_turn(
    _bg: &mut HashMap<String, BackgroundSession>,
) -> Option<(
    String,
    Result<Result<TurnOutcome, HarnessError>, tokio::task::JoinError>,
)> {
    // Web-only: background turns run on the daemon and never resolve here;
    // completion arrives via WS busy-badge updates and transcript resync on
    // reselection. Kept as a pending-forever poll so the select! arm exists.
    std::future::pending().await
}
