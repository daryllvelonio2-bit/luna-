//! state::transcript — Transcript slice: live/settled caches, click/selection targets, thinking view, settle replay.
//!
//! Moved verbatim from `state.rs`; re-exported by the `state` facade.

use std::collections::HashSet;

use ratatui::style::Color;
use ratatui::text::Line;

use super::super::super::render::TurnRecord;

/// Display mode for the live streaming thinking block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LiveThinkingView {
    #[default]
    Tail,
    Expanded,
    Collapsed,
}

/// Cached rendered lines for settled turns in the transcript.
#[derive(Debug, Default, Clone)]
pub struct SettledTranscriptCache {
    pub session_id: String,
    pub width: usize,
    pub card_inner_w: usize,
    pub turns_len: usize,
    pub process_expanded: bool,
    pub auto_hide_thinking: bool,
    pub block_limit: Option<usize>,
    pub theme: harness_core::ThemeMode,
    pub theme_variant: harness_core::ThemeVariant,
    pub expanded_thinking: HashSet<(usize, usize)>,
    pub expanded_tools: HashSet<(usize, usize)>,
    pub expanded_turns: HashSet<usize>,
    pub collapsed_turns: HashSet<usize>,
    pub todo_collapsed: bool,
    pub lines: Vec<Line<'static>>,
    pub hit_targets: Vec<(usize, TranscriptClickTarget)>,
    /// Line index where each cached turn's rendering starts, one per turn in `turns_len`
    /// order. Lets a single turn's update (a subagent's elapsed-seconds text) invalidate
    /// only that turn onward instead of rebuilding the whole transcript.
    pub turn_starts: Vec<usize>,
    /// True when the cached settled transcript rendered at least one active
    /// backgrounded tool card; invalidated while that job keeps ticking.
    pub has_active_bg_jobs: bool,
}

impl SettledTranscriptCache {
    pub fn clear(&mut self) {
        self.session_id.clear();
        self.width = 0;
        self.card_inner_w = 0;
        self.turns_len = 0;
        self.lines.clear();
        self.hit_targets.clear();
        self.turn_starts.clear();
    }

    /// Drop the cached rendering of turn `turn_idx` and every turn after it, keeping the
    /// earlier turns' lines. The next `ensure_settled_transcript` re-renders from there.
    /// Falls back to a full `clear` when the cache does not line up with the turn count
    /// (not built yet, or built for a different session shape).
    pub fn invalidate_from_turn(&mut self, turn_idx: usize) {
        if turn_idx >= self.turns_len || self.turn_starts.len() != self.turns_len {
            self.clear();
            return;
        }
        let start = self.turn_starts[turn_idx];
        self.lines.truncate(start);
        self.hit_targets.retain(|(line_idx, _)| *line_idx < start);
        self.turn_starts.truncate(turn_idx);
        self.turns_len = turn_idx;
    }
}

/// One rendered in-flight turn item (thinking block, assistant text, completed tool card),
/// keyed by a content fingerprint so an unchanged item is replayed instead of re-parsed,
/// re-wrapped, and re-cleaned on every animation frame of a long-running turn.
#[derive(Debug, Default, Clone)]
pub struct ActiveTurnItemCache {
    pub fingerprint: Option<u64>,
    pub lines: Vec<Line<'static>>,
    /// Hit targets relative to this item's first line.
    pub hit_targets: Vec<(usize, TranscriptClickTarget)>,
    /// Spinner tick when a finished tool card first appeared, used to unfold
    /// the card smoothly over a few frames instead of popping in all at once.
    pub arrived_at_tick: Option<usize>,
    /// Number of leading rows (top padding + header) kept visible from frame 0
    /// of the unfold animation so the card title stays anchored.
    pub unfold_header_rows: usize,
    /// Number of trailing rows (bottom padding + canvas gap) kept pinned to
    /// the bottom of the unfolding card so the card frame stays closed.
    pub unfold_footer_rows: usize,
    /// Brief settlement accent color for the left rail on arrival
    /// (`green_ok` on success, `red_err` on error, `accent_plan` on todo).
    pub arrival_accent: Option<Color>,
}

/// Cached rendered markdown lines for active streaming reply text.
#[derive(Debug, Default, Clone)]
pub struct LiveContentCache {
    pub content: String,
    pub card_inner_w: usize,
    pub lines: Vec<Line<'static>>,
    /// Code-block regions of the cached render, so copy hit boxes survive cache hits.
    pub code_regions: Vec<crate::commands::chat::tui::markdown::CodeBlockRegion>,
    /// Last full-parse time; append-only growth inside the debounce window
    /// reuses `lines` instead of re-parsing (see `render_active_turn_process`).
    pub rendered_at: Option<std::time::Instant>,
}

/// Cached rendered markdown lines for active live reasoning.
#[derive(Debug, Default, Clone)]
pub struct LiveReasoningCache {
    pub reasoning: String,
    pub card_inner_w: usize,
    pub lines: Vec<Line<'static>>,
    /// Last full-parse time; append-only growth inside the debounce window
    /// reuses `lines` instead of re-parsing (see `render_active_turn_process`).
    pub rendered_at: Option<std::time::Instant>,
}

/// Clickable target inside the rendered transcript viewport.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum TranscriptClickTarget {
    ToggleTurnThinking(usize, usize),
    ToggleTurnTools(usize, usize),
    ToggleTurnProcess(usize),
    ToggleLiveThinkingStep(usize),
    ToggleLiveToolStep(usize),
    ToggleLiveThinking,
    JumpToLatest,
    OpenSubagents,
    OpenSubagent(String),
    OpenCredentialPriority(String),
    /// Copy a fenced code block; the payload is the raw code text.
    CopyCodeBlock(String),
    /// Right-click on a held mid-turn user card: open its Interrupt/Edit menu.
    /// Left-click keeps the existing toggle behaviour.
    OpenHeldMessageMenu(String),
    /// Right-click on the queued-count hint badge: menu for the first queued
    /// message (`Queued(0)`).
    OpenHeldQueueMenu,
}

#[derive(Debug, Clone)]
pub struct TranscriptHitBox {
    pub y: u16,
    pub x_start: u16,
    pub x_end: u16,
    pub target: TranscriptClickTarget,
}

/// A text selection in the transcript.
///
/// Positions are absolute transcript coordinates: `line` is the index into the full transcript
/// (settled turns + notices + active turn), `column` is a terminal cell offset from the left edge
/// of the transcript viewport. Absolute line indices keep the highlight attached to the text when
/// new output arrives and the viewport shifts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSelection {
    pub anchor: (usize, usize),
    pub cursor: (usize, usize),
    /// True while the primary button is held and the pointer is being dragged.
    pub dragging: bool,
}

impl TextSelection {
    /// Anchor/cursor ordered top-to-bottom, left-to-right.
    pub fn bounds(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }

    /// True when the pointer moved far enough to be a drag rather than a click.
    pub fn is_range(&self) -> bool {
        self.anchor != self.cursor
    }
}

/// Hoverable card region in the transcript. `y_start..y_end` is the same
/// contiguous run of rows that shares one `TranscriptClickTarget`; the
/// render loop paints it with the hover background when the pointer is over it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverHitBox {
    pub y_start: u16,
    pub x_start: u16,
    pub x_end: u16,
    pub y_end: u16,
}

/// A daemon turn settled, but its transcript replay is still running off-loop.
/// The settle handler used to `await` the full replay (up to
/// `resume_max_messages` parses) inline in the event loop, freezing input for
/// seconds on long sessions — most visibly right after Esc, when the user
/// immediately reaches for the composer. The replay now runs on a spawned
/// task; the loop applies it via `apply_settle_replay` when it lands, keeping
/// `remote_turn_active` up as the settle gate in the meantime.
pub struct SettleReplayPending {
    pub rx: tokio::sync::oneshot::Receiver<Result<Vec<TurnRecord>, String>>,
    pub pending_stats: Option<crate::commands::chat::render::TurnStats>,
    pub previous_turns_len: usize,
    pub handoff: Option<harness_core::TurnHandoff>,
    /// The settle raced a local Esc (`cancel_pending` at settle time): a
    /// steer the daemon already stored was delivered into a turn that died
    /// before acting on it, so the settle must resume it instead of dropping
    /// the queued copy as a duplicate.
    pub settle_after_cancel: bool,
    /// A `TurnStarted` the daemon emitted for the *next* turn while this
    /// settle's replay was still out (the daemon relaunches a preserved
    /// steer/queue prompt immediately after the settle). The handler's
    /// `!remote_turn_active` guard drops it because the settle gate keeps
    /// the flag up; stashing the query here lets `apply_settle_replay`
    /// re-adopt the relaunched turn instead of dropping the gate and
    /// showing the session ended while it is progressing.
    pub relaunched_query: Option<String>,
}
