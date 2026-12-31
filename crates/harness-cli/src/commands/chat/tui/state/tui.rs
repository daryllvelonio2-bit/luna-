//! state::tui — The aggregate `TuiState` and its impl blocks (modal promotion, scrolling, diff labels).
//!
//! Moved verbatim from `state.rs`; re-exported by the `state` facade.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use harness_core::{HarnessError, ReasoningEffort, TurnOutcome};
use tokio_util::sync::CancellationToken;

use super::super::super::helpers::IdleMemoryPass;
use super::super::super::render::TurnRecord;
use super::super::super::ChatAgent;
use super::super::actions::orchestrator::Phase;

use super::composer::*;
use super::diff::*;
use super::modals::*;
use super::session::*;
use super::subagent::*;
use super::transcript::*;

pub struct TuiState {
    pub turns: Vec<TurnRecord>,
    pub turn_meta: Vec<TurnMeta>,
    pub process_expanded: bool,
    /// Collapse a thinking block as soon as the next tool call starts (mirrors
    /// `display.auto_hide_thinking`; the settings modal keeps it in sync).
    pub auto_hide_thinking: bool,
    /// Line limit for thinking blocks (`None` = uncapped, `Some(1..=10)`).
    pub block_limit: Option<usize>,
    pub expanded_thinking: HashSet<(usize, usize)>,
    pub expanded_tools: HashSet<(usize, usize)>,
    pub expanded_turns: HashSet<usize>,
    pub collapsed_turns: HashSet<usize>,
    pub expanded_live_thinking: HashSet<usize>,
    pub expanded_live_tools: HashSet<usize>,
    pub live_thinking_view: LiveThinkingView,
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Model choice waiting on the thinking-level picker that `/models` chains after it.
    pub pending_model_choice: Option<(ModelTarget, String, String)>,
    /// Provider/model picked for a `/subagent` slot, awaiting its thinking level.
    pub pending_subagent_choice: Option<(Option<usize>, String, String)>,
    pub mode: AgentMode,
    pub composer: ComposerState,
    pub tabs: Vec<SessionTab>,
    pub total_sessions_count: usize,
    pub hit_boxes: Vec<TabHitBox>,
    pub transcript_hit_boxes: Vec<TranscriptHitBox>,
    /// Close buttons on composer image previews, rebuilt each draw.
    pub composer_hit_boxes: Vec<ComposerHitBox>,
    /// Clickable spans in the hint row below the composer, rebuilt each draw.
    pub hint_hit_boxes: Vec<HintHitBox>,
    /// Hoverable transcript card runs for the visible window, rebuilt each draw.
    pub hover_hit_boxes: Vec<HoverHitBox>,
    /// Clickable targets inside the full-screen Settings screen, rebuilt each draw.
    pub settings_hit_boxes: Vec<crate::commands::chat::tui::settings_view::SettingsHitBox>,
    /// Latest pointer position in screen cells, used for hover-only controls.
    pub pointer: Option<(u16, u16)>,
    /// Last click timestamp and position for double/triple click detection.
    pub last_click: Option<(std::time::Instant, u16, u16)>,
    /// Sequential click counter (1 = single, 2 = double, 3 = triple).
    pub click_count: usize,
    /// Bounding rectangle of the open modal, if any.
    pub modal_rect: Option<ratatui::layout::Rect>,
    /// Bounding rectangle of the composer card `(x, y, width, height)`.
    pub composer_area: (u16, u16, u16, u16),
    /// Bounding rectangle of the composer text input area `(x, y, width, height)`.
    pub composer_input_area: (u16, u16, u16, u16),
    /// Vertical scroll offset of composer lines.
    pub composer_scroll_off: usize,
    /// Active drag selection inside the composer input, as byte offsets
    /// `(start, end)` into `composer.text`; `dragging` mirrors
    /// [`TextSelection`] (true while the button is held).
    pub composer_selection: Option<(usize, usize, bool)>,
    /// Viewport of the transcript as `(x, y, width, height)` in screen cells, refreshed each draw.
    pub transcript_area: (u16, u16, u16, u16),
    /// Absolute index of the first transcript line visible in the viewport.
    pub transcript_start: usize,
    /// Plain text of each visible transcript line, aligned with `transcript_start`.
    pub transcript_visible_text: Vec<String>,
    /// Active mouse text selection, if any.
    pub selection: Option<TextSelection>,
    /// Click target armed on mouse-down; fired on mouse-up only when no drag happened.
    pub pending_transcript_click: Option<TranscriptClickTarget>,
    /// Short confirmation shown in the chrome after a selection is copied.
    pub selection_notice: Option<(String, std::time::Instant)>,
    pub scroll_from_bottom: usize,
    pub scroll_anchor_top: Option<usize>,
    pub max_scroll: usize,
    pub modal: ActiveModal,
    /// The launch-check result, held so the settings row can morph
    /// Check → Download and so `/update dismiss` knows the offered tag.
    /// Replaced, never cleared, by later checks; cleared on install/dismiss.
    pub update_status: Option<crate::commands::update::UpdateStatus>,
    pub slash_popup: SlashPopupState,
    pub queue: VecDeque<String>,
    /// A message held by the `auto` setup gate: `auto` is on but no decision model (or no
    /// active priority instruction) exists, so sending would judge nothing. `None` = no gate.
    /// Cancel puts the text back in the composer; configuring sends it.
    pub decision_gate: Option<DecisionGate>,
    /// Slash commands deferred because a turn held the agent lock. Drained by the event loop the
    /// moment the lock is free, so a command never blocks the UI.
    pub deferred_commands: VecDeque<String>,
    pub current_cancel: CancellationToken,
    pub active_turn: Option<tokio::task::JoinHandle<Result<TurnOutcome, HarnessError>>>,
    pub active_goal: Option<harness_core::GoalRunState>,
    /// Armed Work run: the 24/7 loop state for the displayed session.
    pub active_work: Option<harness_core::WorkRunState>,
    /// When a Sleeping Work run wakes and relaunches itself. Interruptible:
    /// a queued user message or `/work off` pre-empts the timer.
    pub work_wake_at: Option<std::time::Instant>,
    pub current_query: String,
    pub turn_start: std::time::Instant,
    pub quota_refreshed_at: std::time::Instant,
    pub idle_pass: IdleMemoryPass,
    pub pending_job_turn: Option<(String, std::time::Instant)>,
    /// The delegate twin of `pending_job_turn`: a subagent finished while this session was
    /// busy (or parked in another tab), so its reacting turn waits for an idle moment here.
    pub pending_delegate_turn: Option<(String, std::time::Instant)>,
    /// Last watchdog sweep instant (job/delegate completion poll). `None`
    /// until the first sweep seeds the known-running sets.
    pub last_watchdog_sweep: Option<std::time::Instant>,
    /// Job ids seen running at the last sweep / event.
    pub watchdog_known_jobs: std::collections::HashSet<String>,
    /// Delegate ids seen running at the last sweep / event.
    pub watchdog_known_subs: std::collections::HashSet<String>,
    pub pending_images: Arc<Mutex<Vec<String>>>,
    pub history_path: Option<std::path::PathBuf>,
    pub ctrl_c_armed: Option<std::time::Instant>,
    /// First Esc while a turn runs; a second one within two seconds interrupts it.
    pub esc_armed: Option<std::time::Instant>,
    pub spinner_tick: usize,
    pub cwd_label: String,
    pub session_pinned_skills: Vec<String>,
    /// Stored session name read off-loop at startup (see `PickerLoad::StartupChrome`);
    /// applied to the status line by the loop once it lands. `None` until then.
    pub startup_session_name: Option<String>,
    pub version: String,
    pub last_rendered_rect: (u16, u16),
    /// Provider list shown by the first step of `/models`. Refreshed off-loop so the modal never
    /// waits on credential disk I/O.
    pub provider_items: Vec<ProviderPickerItem>,
    /// Provider whose model list is still being fetched, if a `ModelPicker` is open.
    pub picker_loading: Option<String>,
    /// Sender handed to picker background tasks.
    pub picker_tx: tokio::sync::mpsc::UnboundedSender<PickerLoad>,
    /// Receiver polled by the event loop to fill picker modals in place.
    pub picker_rx: tokio::sync::mpsc::UnboundedReceiver<PickerLoad>,
    /// In-flight session switch loading on a background task (`None` when idle).
    /// While `Some`, the loading screen replaces the conversation and input
    /// is blocked except quit; the spinner ticks because it is part of
    /// `main_activity` in the event loop.
    pub session_switching: Option<SessionSwitching>,
    /// Sender handed to the background cold-load task.
    pub session_load_tx: tokio::sync::mpsc::UnboundedSender<SessionLoad>,
    /// Receiver polled by the event loop to apply a prepared session.
    pub session_load_rx: tokio::sync::mpsc::UnboundedReceiver<SessionLoad>,
    /// Sender handed to background approval-assistant model calls.
    pub approval_reply_tx: tokio::sync::mpsc::UnboundedSender<ApprovalReply>,
    /// Receiver polled by the event loop to display approval-assistant answers in place.
    pub approval_reply_rx: tokio::sync::mpsc::UnboundedReceiver<ApprovalReply>,
    /// Whether hands-free voice mode is active.
    pub voice_active: bool,
    /// Cancellation token for background voice listening loop.
    pub voice_cancel: Option<CancellationToken>,
    /// Persistent streaming TTS playback queue for near-real-time speech synthesis.
    pub voice_speech_queue: crate::commands::voice::VoiceSpeechQueue,
    /// Shared flag indicating TTS audio is actively playing (used for echo/barge-in gating).
    pub voice_is_playing: Arc<AtomicBool>,
    /// Whether live microphone speech is currently detected (drives animated voice UI).
    pub voice_speaking_detected: bool,
    /// Whether captured voice audio is currently being transcribed.
    pub voice_transcribing: bool,
    /// Normalized microphone RMS level `[0.0, 1.0]` while speaking.
    pub voice_audio_level: f32,
    /// Whether transcribed voice auto-sends (`true`) or stays in composer to verify (`false`).
    pub voice_auto_send: bool,
    /// Deadline to auto-submit the voice-typed composer text (gives a brief visual beat).
    pub voice_pending_autosend_at: Option<tokio::time::Instant>,
    /// Byte offset into `env.ui.live_content_snapshot()` already dispatched to TTS during the current turn.
    pub voice_stream_offset: usize,
    /// Whether the streaming voice splitter is currently inside a fenced code block.
    pub voice_stream_in_code: bool,
    /// Whether at least one speech segment has been enqueued during the active turn.
    pub voice_spoken_any: bool,
    /// Whether an immediate pre-task spoken acknowledgment was already triggered for this turn.
    pub voice_ack_sent: bool,
    /// Cancellation token for async pre-task ack / separate voice summary tasks on the active turn.
    pub voice_reply_cancel: Option<CancellationToken>,
    /// Sender for voice events (transcripts, status notices, errors).
    pub voice_tx: tokio::sync::mpsc::UnboundedSender<crate::commands::voice::VoiceEvent>,
    /// Receiver polled by the event loop for voice events.
    pub voice_rx: tokio::sync::mpsc::UnboundedReceiver<crate::commands::voice::VoiceEvent>,
    pub settled_cache: SettledTranscriptCache,
    pub subagent_inspector_cache: SubagentInspectorCache,
    /// Open team grid context (`None` = not in a team launch/grid). Presence
    /// alone does not open the grid; `ActiveModal::TeamGrid` does.
    pub team_grid: Option<TeamGridView>,
    /// Bumped whenever the subagent entries in the active inspector/drawer are
    /// replaced or mutated, so the inspector cache can skip content checks on
    /// ordinary frames.
    pub subagent_inspector_revision: u64,
    pub live_content_cache: LiveContentCache,
    pub live_reasoning_cache: LiveReasoningCache,
    /// Per-item render cache for the active turn's completed steps, indexed by step.
    pub active_item_cache: Vec<ActiveTurnItemCache>,
    /// Memoized raw diff totals for `update_diff_counter`, keyed by a structural
    /// fingerprint of the turns/in-flight items they were summed from.
    pub diff_cache_fingerprint: u64,
    pub diff_cache_added: usize,
    pub diff_cache_deleted: usize,
    pub diff_cache_valid: bool,
    /// Unlocked clone-only agent template used to instantiate independent per-session agents
    /// without waiting on a running turn's `env.agent` lock.
    pub template_agent: Arc<ChatAgent>,
    /// Other sessions kept live in memory (including any running background turns).
    pub background_sessions: HashMap<String, BackgroundSession>,
    /// Deferred approval/clarify/sudo prompts queued for the active session.
    pub pending_modals: VecDeque<PendingModal>,
    /// Interactive prompts that arrived for sessions that are neither
    /// displayed nor parked yet (for example a locally running turn on
    /// another tab in the same terminal, or a cold session opened
    /// elsewhere). They are adopted when that session becomes active or
    /// is parked/restored, so a pending daemon decision is never dropped
    /// merely because its session was not the displayed one.
    pub orphan_pending_modals: HashMap<String, VecDeque<PendingModal>>,
    /// In-progress orchestrator editor draft while picking a provider/model.
    pub orchestrator_draft: Option<OrchestratorDraftState>,
    /// Counts for the preset editor, refreshed when the editor opens.
    pub model_runs: ModelRunCounts,
    /// Name of the active orchestrator preset in this session, if any.
    pub active_orchestrator: Option<String>,
    /// Which half of that preset holds the conversation right now: the planner until an
    /// `implement` hand-off moves control to the executor, and back again on `hand_back`.
    pub phase: Phase,
    /// Hand-offs chained inside the current user turn, capped so a planner/executor pair
    /// ping-ponging control ends with an error instead of looping forever.
    pub handoff_streak: u32,
    /// Active project filter for memories in this session (`None` = all memories passed).
    pub memory_project_filter: Option<String>,
    /// Preserved code changes from compacted turns
    pub compacted_added: usize,
    pub compacted_deleted: usize,
    /// High watermark of total additions in current session to prevent resets
    pub session_max_added: usize,
    /// High watermark of total deletions in current session to prevent resets
    pub session_max_deleted: usize,
    /// Animation state for additions/deletions counter in composer hint row
    pub diff_anim_from_added: usize,
    pub diff_anim_from_deleted: usize,
    pub diff_anim_target_added: usize,
    pub diff_anim_target_deleted: usize,
    pub diff_anim_start: Option<std::time::Instant>,
    /// Exclusive advisory OS lock for the currently active TUI session.
    pub(crate) session_lock: Option<crate::commands::chat::tui::session_lock::TuiSessionLock>,
    /// Live bridge to `luna web` for shared execution & `/api/ws` streaming.
    pub(crate) web_bridge: Option<crate::commands::chat::tui::web_bridge::WebBridge>,
    /// Whether a turn is currently executing on `luna web` for the displayed session.
    pub(crate) remote_turn_active: bool,
    /// Off-loop settle replay in flight (see [`SettleReplayPending`]); applied
    /// by the event loop as soon as the spawned replay task lands.
    pub(crate) settle_replay: Option<SettleReplayPending>,
    /// Sender handed to the spawned subagent refresh task.
    pub(crate) subagent_refresh_tx: tokio::sync::mpsc::UnboundedSender<SubagentRefreshSnapshot>,
    /// Receiver polled by the event loop for completed subagent refreshes.
    pub(crate) subagent_refresh_rx: tokio::sync::mpsc::UnboundedReceiver<SubagentRefreshSnapshot>,
    /// True while a background subagent refresh task is still running.
    pub(crate) subagent_refresh_in_flight: bool,
    /// A refresh was requested while one was already in flight; run one more
    /// as soon as the current snapshot lands so action-triggered updates are
    /// never lost to an older collection.
    pub(crate) subagent_refresh_queued: bool,
    /// Sender handed to the deferred settle-path tab refresh task. The task
    /// lists sessions off-loop and sends the records here; the event loop
    /// applies them via `apply_session_tabs`, so the settled-transcript frame
    /// never waits on the all-sessions listing.
    pub(crate) tabs_refresh_tx:
        tokio::sync::mpsc::UnboundedSender<Vec<harness_core::SessionRecord>>,
    /// Receiver polled by the event loop for deferred tab refreshes.
    pub(crate) tabs_refresh_rx:
        tokio::sync::mpsc::UnboundedReceiver<Vec<harness_core::SessionRecord>>,
    /// Sender handed to the startup prompt-history file read. The task reads
    /// `history.txt` on a blocking thread and sends the entries here; the loop
    /// merges them ahead of the turn-derived seed (see
    /// `merge_prompt_history_file`) so the first frame never waits on disk.
    pub(crate) history_load_tx: tokio::sync::mpsc::UnboundedSender<Vec<String>>,
    /// Receiver polled by the event loop for the deferred history read.
    pub(crate) history_load_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<String>>,
    /// Length of the turn-derived prompt-history seed at startup, so the
    /// deferred file merge can tell post-startup entries from seed entries
    /// and shift a live history cursor by the inserted file count.
    pub(crate) startup_history_seed_len: usize,
    /// Incoming `AppEvent`s from `luna web`'s `/api/ws` for the displayed session.
    pub(crate) remote_event_rx:
        Option<tokio::sync::mpsc::UnboundedReceiver<harness_app::events::AppEvent>>,
    /// Tracks the last seen todo snapshot per session so the live todo list
    /// can highlight newly added or updated items without false flashes on
    /// session switch or unrelated redraws.
    #[allow(dead_code)]
    pub todo_diff: TodoDiffState,
}

impl TuiState {
    /// Whether no modal is currently owning the keyboard.
    pub fn modal_is_none(&self) -> bool {
        matches!(self.modal, ActiveModal::None)
    }

    /// Open the next queued modal for the active session when no modal is currently visible.
    pub fn promote_pending_modal(&mut self) -> bool {
        if !matches!(self.modal, ActiveModal::None) {
            return false;
        }
        while let Some(next) = self.pending_modals.pop_front() {
            if !next.is_closed() {
                self.modal = next.into_active_modal();
                return true;
            }
        }
        false
    }
}

impl TuiState {
    /// Reset diff counter & animation state when switching/starting a session, and immediately
    /// settle on the current session's `turns`.
    pub fn reset_diff_counter(&mut self) {
        self.compacted_added = 0;
        self.compacted_deleted = 0;
        self.diff_cache_valid = false;
        let (added, deleted) = self.total_code_changes(None);
        self.session_max_added = added;
        self.session_max_deleted = deleted;
        self.diff_anim_from_added = added;
        self.diff_anim_from_deleted = deleted;
        self.diff_anim_target_added = added;
        self.diff_anim_target_deleted = deleted;
        self.diff_anim_start = None;
    }

    /// Update the target code changes, rolling the counter forward when a count grows.
    ///
    /// The session watermark ensures additions and deletions never reset or drop back
    /// down during turn transitions, in-flight handoffs, or transcript compactions.
    /// Structural fingerprint of everything `total_code_changes` reads: turn/item counts,
    /// per-item diff-line counts and error flags, and the compacted totals. Item contents
    /// that feed a count (diff lines, patch/write arguments) are fixed when the item is
    /// created; the one later mutation, an error verdict, is in the fingerprint.
    fn diff_fingerprint(
        &self,
        in_flight: Option<&[crate::commands::chat::render::TurnProcessItem]>,
    ) -> u64 {
        use fnv_mix as mix;
        let mut h: u64 = FNV_SEED;
        mix(&mut h, self.turns.len() as u64);
        mix(&mut h, self.compacted_added as u64);
        mix(&mut h, self.compacted_deleted as u64);
        for turn in &self.turns {
            mix(&mut h, turn.tool_items.len() as u64);
            for item in &turn.tool_items {
                mix(&mut h, item.diff_lines.len() as u64);
                mix(&mut h, item.is_error as u64);
                mix(&mut h, item.arguments.is_some() as u64);
            }
        }
        match in_flight {
            Some(items) => {
                mix(&mut h, items.len() as u64);
                for item in items {
                    mix(&mut h, item.diff_lines.len() as u64);
                    mix(&mut h, item.is_error as u64);
                    mix(&mut h, item.arguments.is_some() as u64);
                    mix(&mut h, item.tool_name.len() as u64);
                }
            }
            None => mix(&mut h, u64::MAX),
        }
        h
    }

    pub fn update_diff_counter(
        &mut self,
        in_flight: Option<&[crate::commands::chat::render::TurnProcessItem]>,
    ) {
        // Re-summing every turn's diff lines (ANSI-stripping each) on every animation frame
        // is linear in the whole session; the totals only move when the structure does.
        let fingerprint = self.diff_fingerprint(in_flight);
        let (raw_added, raw_deleted) =
            if self.diff_cache_valid && self.diff_cache_fingerprint == fingerprint {
                (self.diff_cache_added, self.diff_cache_deleted)
            } else {
                let totals = self.total_code_changes(in_flight);
                self.diff_cache_fingerprint = fingerprint;
                self.diff_cache_added = totals.0;
                self.diff_cache_deleted = totals.1;
                self.diff_cache_valid = true;
                totals
            };
        let added = raw_added.max(self.session_max_added);
        let deleted = raw_deleted.max(self.session_max_deleted);
        self.session_max_added = added;
        self.session_max_deleted = deleted;

        let grew = added > self.diff_anim_target_added || deleted > self.diff_anim_target_deleted;
        if !grew {
            return;
        }

        let (shown_added, shown_deleted, _) = self.current_animated_diff();
        self.diff_anim_from_added = shown_added.min(added);
        self.diff_anim_from_deleted = shown_deleted.min(deleted);
        self.diff_anim_target_added = added;
        self.diff_anim_target_deleted = deleted;
        self.diff_anim_start = Some(std::time::Instant::now());
    }

    /// Roll progress in `0.0..1.0`, or `None` once the counter has settled.
    fn diff_roll_progress(&self) -> Option<f32> {
        let start = self.diff_anim_start?;
        let t = (start.elapsed().as_secs_f64() * 1000.0 / DIFF_ROLL_MS).clamp(0.0, 1.0) as f32;
        (t < 1.0).then_some(t)
    }

    /// The composer's `+N` / `-M` labels, mid-roll right after a count grew.
    ///
    /// A side that is zero returns `None`: no changes there means nothing to show, and a stale
    /// `+0` left over from a read-only turn is exactly the noise this counter must not add.
    pub fn animated_diff_labels(&self) -> (Option<String>, Option<String>) {
        let progress = self.diff_roll_progress();
        let side = |from: usize, to: usize, direction: i8| -> Option<String> {
            if to == 0 {
                return None;
            }
            Some(match progress {
                Some(t) => roll_number(from, to, t, direction),
                None => to.to_string(),
            })
        };
        (
            side(self.diff_anim_from_added, self.diff_anim_target_added, 1),
            side(
                self.diff_anim_from_deleted,
                self.diff_anim_target_deleted,
                -1,
            ),
        )
    }

    /// Return the currently interpolated (added, deleted, is_animating) values.
    pub fn current_animated_diff(&self) -> (usize, usize, bool) {
        let Some(t) = self.diff_roll_progress() else {
            return (
                self.diff_anim_target_added,
                self.diff_anim_target_deleted,
                false,
            );
        };
        // Ease-out cubic: fast launch, smooth deceleration into the final count.
        let eased = 1.0 - (1.0 - t).powi(3);
        let lerp = |from: usize, to: usize| {
            (from as f64 + to.saturating_sub(from) as f64 * eased as f64).round() as usize
        };
        (
            lerp(self.diff_anim_from_added, self.diff_anim_target_added),
            lerp(self.diff_anim_from_deleted, self.diff_anim_target_deleted),
            true,
        )
    }

    /// Returns `true` while the counter still needs animation frames.
    ///
    /// The window outlives the roll by one tick so the frame that lands on the settled digits
    /// is actually drawn; stopping exactly on the last roll frame leaves the counter frozen
    /// mid-digit because nothing schedules another redraw.
    pub fn is_diff_animating(&self) -> bool {
        self.diff_anim_start
            .map(|s| s.elapsed().as_secs_f64() * 1000.0 < DIFF_ROLL_MS + 120.0)
            .unwrap_or(false)
    }

    /// Calculate total added lines (+) and deleted lines (-) across all turns in all sessions
    /// (including current active session, active in-flight tools, and parked background sessions).
    /// Total `(added, deleted)` lines across the active session only (compacted turns + visible
    /// turns + in-flight tools). Parked background tabs are excluded so switching or keeping tabs
    /// open never inflates the current session's counter.
    pub fn total_code_changes(
        &self,
        in_flight: Option<&[crate::commands::chat::render::TurnProcessItem]>,
    ) -> (usize, usize) {
        use crate::commands::chat::render::{item_diff_counts, turn_diff_counts};

        let mut total_a = self.compacted_added;
        let mut total_d = self.compacted_deleted;

        // 1. Current active session's completed turns
        for turn in &self.turns {
            let (a, d) = turn_diff_counts(turn);
            total_a += a;
            total_d += d;
        }

        // 2. In-flight tools in active session's running turn
        if let Some(items) = in_flight {
            for item in items {
                let (a, d) = item_diff_counts(item);
                total_a += a;
                total_d += d;
            }
        }

        (total_a, total_d)
    }

    /// Return to following the latest (bottom) transcript lines.
    pub fn jump_to_latest(&mut self) {
        self.scroll_from_bottom = 0;
        self.scroll_anchor_top = None;
    }

    /// Scroll upward by `lines`, pinning the top visible line so bottom updates stay stable.
    pub fn scroll_transcript_up(&mut self, lines: usize) {
        if let Some(top) = self.scroll_anchor_top {
            let new_top = top.saturating_sub(lines);
            self.scroll_anchor_top = Some(new_top);
            self.scroll_from_bottom = self.max_scroll.saturating_sub(new_top).max(1);
        } else if self.max_scroll > 0 {
            let new_top = self.transcript_start.saturating_sub(lines);
            self.scroll_anchor_top = Some(new_top);
            self.scroll_from_bottom = (self.scroll_from_bottom + lines)
                .min(self.max_scroll)
                .max(1);
        }
    }

    /// Scroll downward by `lines`, snapping back to bottom-follow once the latest lines are reached.
    pub fn scroll_transcript_down(&mut self, lines: usize) {
        let Some(top) = self.scroll_anchor_top else {
            self.scroll_from_bottom = 0;
            return;
        };
        let new_top = top.saturating_add(lines);
        if new_top >= self.max_scroll {
            self.jump_to_latest();
        } else {
            self.scroll_anchor_top = Some(new_top);
            self.scroll_from_bottom = self.max_scroll.saturating_sub(new_top);
        }
    }

    pub(crate) fn is_turn_active(&self) -> bool {
        self.active_turn.is_some() || self.remote_turn_active
    }
}

/// Render an odometer roll from `from` to `to` at `progress`.
///
/// Digits that change cycle through the values between them: `300 → 305` steps the trailing
/// `0` up through `1, 2, 3, 4` before landing on `5`, and `direction = -1` rolls a deletion
/// counter downward. The result is right-aligned to the target's width, so the row keeps its
/// footprint while the number grows instead of shifting sideways.
#[cfg(test)]
mod roll_tests {
    use super::super::diff::roll_number;
    use super::super::modals::{McpListEntry, SkillListEntry};

    #[test]
    fn rolls_the_changed_digit_upward() {
        assert_eq!(roll_number(300, 305, 0.0, 1), "300");
        assert_eq!(roll_number(300, 305, 0.5, 1), "302");
        assert_eq!(roll_number(300, 305, 1.0, 1), "305");
    }

    #[test]
    fn rolls_a_deletion_counter_downward() {
        assert_eq!(roll_number(2, 7, 0.0, -1), "2");
        assert_eq!(roll_number(2, 7, 0.5, -1), "0");
        assert_eq!(roll_number(2, 7, 1.0, -1), "7");
    }

    #[test]
    fn keeps_a_constant_width_while_the_number_grows() {
        for step in 0..=10 {
            let t = step as f32 / 10.0;
            assert_eq!(roll_number(9, 15, t, 1).len(), 2, "t={t}");
        }
    }

    #[test]
    fn an_unchanged_number_never_moves() {
        assert_eq!(roll_number(42, 42, 0.3, 1), "42");
    }

    #[test]
    fn mcp_entry_cycle_reaches_every_state_and_wraps() {
        let mut entry = McpListEntry {
            name: "blender".to_string(),
            global: false,
            session: false,
        };
        assert_eq!(entry.status_label(), "disabled");

        entry.cycle();
        assert_eq!(entry.status_label(), "enabled for this session");

        entry.cycle();
        assert_eq!(entry.status_label(), "enabled globally");

        entry.cycle();
        assert_eq!(entry.status_label(), "disabled");

        // A server enabled in the config reads as global until the session overrides it.
        let configured = McpListEntry {
            name: "terminal-pty".to_string(),
            global: true,
            session: false,
        };
        assert_eq!(configured.status_label(), "enabled globally");
    }

    #[test]
    fn skill_entry_cycle_reaches_every_state_and_wraps() {
        let mut entry = SkillListEntry {
            name: "ponytail".to_string(),
            global: false,
            session: false,
        };
        assert_eq!(entry.status_label(), "not pinned");
        entry.cycle();
        assert!(entry.session && !entry.global);
        entry.cycle();
        assert!(entry.global && !entry.session);
        entry.cycle();
        assert!(!entry.global && !entry.session, "third press wraps to off");
    }
}
