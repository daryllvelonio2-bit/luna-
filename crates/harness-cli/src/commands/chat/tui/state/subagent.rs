//! state::subagent — Subagent/team inspector snapshots consumed by the event loop.
//!
//! Moved verbatim from `state.rs`; re-exported by the `state` facade.

use ratatui::text::Line;

use super::modals::SubagentUiEntry;

/// Identity of one rendered subagent inspector transcript. The inspector
/// renderer builds a key from the selected entry id + revision + a cheap shape
/// fingerprint + the layout/theme inputs, and rebuilds its cached lines only
/// when that key differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentInspectorCacheKey {
    pub item_id: String,
    pub revision: u64,
    pub fingerprint: u64,
    pub width: usize,
    pub card_inner_w: usize,
    pub theme: harness_core::ThemeMode,
    pub theme_variant: harness_core::ThemeVariant,
}

/// Cached rendered transcript lines for the full-screen subagent inspector.
/// Opening a subagent used to re-parse markdown and re-wrap every line on each
/// animation frame; this keeps the `Vec<Line<'static>>` until the selected
/// entry, width, or theme actually changes.
#[derive(Debug, Default, Clone)]
pub struct SubagentInspectorCache {
    pub key: Option<SubagentInspectorCacheKey>,
    pub lines: Vec<Line<'static>>,
}

impl SubagentInspectorCache {
    pub fn matches(&self, key: &SubagentInspectorCacheKey) -> bool {
        self.key.as_ref() == Some(key)
    }

    pub fn store(&mut self, key: SubagentInspectorCacheKey, lines: Vec<Line<'static>>) {
        self.key = Some(key);
        self.lines = lines;
    }
}

/// Full-screen team grid state (inside the main TUI loop). The grid is a
/// *view over normal sessions*: selecting a card switches sessions with the
/// existing `switch_to_session`; the orchestrator input sends through the
/// existing composer/submit path. No team loop, no local runtimes.
#[derive(Debug, Clone)]
pub struct TeamGridView {
    pub manifest: harness_core::team::TeamManifest,
    /// Live member states (`read_all_member_states`), refreshed on open and
    /// on each draw tick while the grid is open.
    pub states: Vec<harness_core::team::TeamMemberState>,
    pub selected: usize,
    /// Orchestrator composer text (sent to the orchestrator session only).
    pub input: String,
    pub input_cursor: usize,
    pub show_board: bool,
    pub board_scroll: u16,
    /// Card rects from the last draw, for click handling.
    pub card_rects: Vec<(ratatui::layout::Rect, usize)>,
}

impl TeamGridView {
    pub fn orchestrator_index(&self) -> usize {
        self.manifest
            .members
            .iter()
            .position(|m| m.is_orchestrator)
            .unwrap_or(0)
    }
}

/// Result of an off-loop subagent drawer/inspector refresh, applied to `TuiState`
/// by the event loop once the background collection task lands.
pub struct SubagentRefreshSnapshot {
    pub session_id: String,
    pub items: Vec<SubagentUiEntry>,
    pub jobs: Vec<harness_core::tasks::JobSummary>,
}

pub use modals::*;
