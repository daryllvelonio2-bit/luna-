//! Full-screen `ratatui` renderer matching OpenCode's TUI layout and visual design.

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use harness_core::ReasoningEffort;

#[cfg(test)]
use super::super::render::SPINNER_FRAMES;
use super::super::render::{
    format_elapsed_secs, reply_for_display, shorten_path, shorten_paths_in_text, truncate_to_cells,
};
use super::super::ui::{
    TuiLiveSnapshot, TuiPtyPane, MAX_CHROME_ROWS, MAX_SAVER_CARD_ROWS,
};
use super::markdown::{
    clean_terminal_text, parse_terminal_line, render_markdown, render_markdown_with_code,
    render_verbatim, strip_ansi, wrap_plain_text, wrap_spans,
};
#[cfg(test)]
use crate::commands::chat::tui::state::TodoDiffState;
use crate::commands::chat::tui::state::{
    fnv_mix, fnv_str, ActiveModal, ComposerHitBox, HintHitBox, HoverHitBox, ImagePreview,
    LiveThinkingView, ModelPickerItem, PaletteAction, PaletteItem, ProviderPickerItem, SelectAction,
    SubagentUiEntry, TabHitBox, TabHitTarget, TranscriptClickTarget, TranscriptHitBox, TuiState,
    TurnMeta, FNV_SEED,
};
use crate::commands::chat::tui::theme::{
    accent_auto, accent_coral, accent_plan, bg_approval, bg_approval_selected, bg_canvas, bg_code,
    bg_elevated, bg_selected, bg_selection, bg_surface, border_subtle, cyan_link, diff_add_bg,
    diff_del_bg, friendly_model_name, friendly_provider_name, green_ok, humanize_tokens,
    job_accent, logo_gray, mode_accent, note_accent, picker_selected_bg, picker_selected_fg,
    picker_sweep_color, red_err, reply_accent, scanner_color, steer_accent, subagent_accent,
    text_dim, text_muted, text_primary, thinking_accent, todo_status_color, yellow_warn,
    LUNA_LOGO_LEFT, LUNA_LOGO_RIGHT,
};
#[cfg(test)]
use crate::commands::chat::tui::theme::{todo_active, todo_done, todo_pending};
use ratatui::style::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeatureLandingItem {
    pub enabled: bool,
    pub disabled_days_left: Option<u64>,
}

impl Default for FeatureLandingItem {
    fn default() -> Self {
        Self {
            enabled: true,
            disabled_days_left: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LandingFeaturesStatus {
    pub mcp: FeatureLandingItem,
    pub skills: FeatureLandingItem,
    pub memory: FeatureLandingItem,
    pub notes: FeatureLandingItem,
    pub memory_mode: harness_core::MemoryMode,
    pub pinned_skills: Vec<String>,
}

/// `opencode-free` bypass indicator state for the footer: arm flag plus the
/// persistent global reset total (successful data-toggle IP resets across all
/// sessions/restarts, from the usage ledger).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BypassIndicator {
    pub armed: bool,
    pub resets: u64,
    /// Last recovery stage reached (harness_core::quota_recovery STAGE_*):
    /// 1=toggled down, 2=back up/IP changed, 3=session stopped, 4=resumed.
    pub stage: u8,
}

pub struct FooterInfo<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Effective approval level for this session, read fresh from the Env
    /// every frame (never cached in `TuiState`, so Tab/`/approvals` changes
    /// show on the next frame).
    pub approval_level: harness_core::ApprovalLevel,
    /// `opencode-free` bypass state, shown beside the approval token ONLY
    /// when the active provider is `opencode-free` (`None` hides it entirely).
    pub bypass_armed: Option<BypassIndicator>,
    pub session_id: &'a str,
    pub in_flight_tools: &'a [crate::commands::chat::render::TurnProcessItem],
    pub features: LandingFeaturesStatus,
}

/// Minimum transcript size required before the live pty mirror is placed.
///
/// The pane is an overlay in the transcript's bottom-right corner, so it hides text rather than
/// shrinking the conversation. Below this size it would hide most of the visible lines, and the
/// small screen is not worth the cost.
const PTY_PANE_MIN_TRANSCRIPT_WIDTH: u16 = 56;
const PTY_PANE_MIN_TRANSCRIPT_HEIGHT: u16 = 16;
/// The pane stays a monitor, not a workspace: one third of the transcript, within these bounds.
const PTY_PANE_MIN_WIDTH: u16 = 30;
const PTY_PANE_MAX_WIDTH: u16 = 38;
/// Rows the pty pane occupies, borders included.
const PTY_PANE_ROWS: u16 = 12;

/// Where the live pty mirror sits: the bottom-right corner of the visible transcript.
///
/// `None` when the transcript is too small to spare the corner, which keeps a narrow window's
/// conversation readable instead of covering it with a terminal.
pub(crate) fn pty_pane_rect(transcript: Rect) -> Option<Rect> {
    if transcript.width < PTY_PANE_MIN_TRANSCRIPT_WIDTH
        || transcript.height < PTY_PANE_MIN_TRANSCRIPT_HEIGHT
    {
        return None;
    }
    let width = (transcript.width / 3)
        .clamp(PTY_PANE_MIN_WIDTH, PTY_PANE_MAX_WIDTH)
        .min(transcript.width.saturating_sub(2));
    let height = PTY_PANE_ROWS.min(transcript.height.saturating_sub(2));
    if width < 20 || height < 5 {
        return None;
    }
    Some(Rect {
        x: transcript.x + transcript.width - width,
        y: transcript.y + transcript.height - height,
        width,
        height,
    })
}

/// Centered "chilling Luna" loading screen shown while a session switch
/// loads in the background. Dimmed and empty on purpose: the old frame is
/// gone (it is about to be replaced), the spinner + elapsed prove the loop
/// is alive, and the target title says what is coming. At tiny sizes the
/// ASCII collapses to spinner + title so nothing wraps.
fn render_session_loading(
    frame: &mut Frame,
    area: Rect,
    st: &TuiState,
    switching: &crate::commands::chat::tui::state::SessionSwitching,
) {
    const ART: [&str; 5] = [
        "  ∧,,,∧",
        " (˶ᵔᵕᵔ˶)  ~ luna is chilling…",
        "  /づ♡━○○○",
        "    ししし",
        "  (˶ᵔᵕᵔ˶)",
    ];
    let spinner = crate::commands::chat::tui::appearance::spinner_frame(st.spinner_tick);
    let elapsed = switching.started.elapsed();
    let elapsed_text = {
        let secs = elapsed.as_secs_f64();
        if elapsed.as_secs() >= 60 {
            format_elapsed_secs(elapsed.as_secs())
        } else if secs < 10.0 {
            format!("{secs:.1}s")
        } else {
            format!("{}s", elapsed.as_secs())
        }
    };
    // Title budget accounts for the fixed prefix and the elapsed readout,
    // so the proof-of-life `(2.5s)` never clips off at narrow widths.
    let fixed = 2usize /* spinner + space */ + "Loading … ()".chars().count() + elapsed_text.chars().count();
    let title_budget = (area.width as usize).saturating_sub(fixed).max(4);
    let title = truncate_to_cells(&switching.title, title_budget);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let show_art = area.height >= 14 && area.width >= 40;
    if show_art {
        for row in ART {
            lines.push(Line::from(Span::styled(
                row.to_string(),
                Style::default().fg(text_dim()).bg(bg_canvas()),
            )));
        }
        lines.push(Line::default());
    }
    lines.push(Line::from(vec![
        Span::styled(
            format!("{spinner} "),
            Style::default().fg(accent_coral()).bg(bg_canvas()),
        ),
        Span::styled(
            format!("Loading {title}… ({elapsed_text})"),
            Style::default().fg(text_muted()).bg(bg_canvas()),
        ),
    ]));
    if show_art {
        lines.push(Line::from(Span::styled(
            "one moment — large sessions take a few seconds to replay".to_string(),
            Style::default().fg(text_dim()).bg(bg_canvas()),
        )));
    }

    let block_h = lines.len() as u16;
    let y = area.y + area.height.saturating_sub(block_h) / 2;
    let text_w = lines
        .iter()
        .map(|l| l.width())
        .max()
        .unwrap_or(0)
        .min(area.width as usize) as u16;
    let x = area.x + area.width.saturating_sub(text_w) / 2;
    let rect = Rect {
        x,
        y,
        width: text_w.max(1),
        height: block_h.max(1),
    };
    frame.render_widget(Paragraph::new(lines), rect);
}

/// Draw one complete TUI frame.
pub fn draw(frame: &mut Frame, st: &mut TuiState, snap: &TuiLiveSnapshot, info: &FooterInfo<'_>) {
    st.update_diff_counter(Some(info.in_flight_tools));
    let area = frame.area();
    st.last_rendered_rect = (area.width, area.height);

    // Reset every cell first. `Block` only applies a style, so without this a shorter line leaves
    // glyphs from the previous frame behind and the transcript looks like two frames are
    // overlaid (the classic "stable system" ghosting).
    frame.render_widget(Clear, area);
    // Paint the entire frame canvas with the active theme background.
    frame.render_widget(
        Block::default().style(Style::default().bg(bg_canvas())),
        area,
    );

    if area.width < 20 || area.height < 8 {
        // Tiny terminal: say so instead of painting a blank screen the
        // user cannot distinguish from a hang.
        let msg = "luna needs a bigger terminal — try widening the window";
        let x = area.x + area.width.saturating_sub(msg.chars().count() as u16) / 2;
        let y = area.y + area.height / 2;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                truncate_to_cells(msg, area.width.saturating_sub(2) as usize),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            ))),
            Rect {
                x,
                y,
                width: area.width,
                height: 1,
            },
        );
        return;
    }

    // Session switch in flight: the whole frame is the loading screen.
    // It replaces the conversation (which is about to be swapped anyway)
    // and stays responsive because the load runs on a background task —
    // resize, quit and the spinner tick all keep working. Input is
    // blocked in `input::keys` while this flag is set.
    if let Some(switching) = st.session_switching.clone() {
        render_session_loading(frame, area, st, &switching);
        return;
    }

    // Full-screen first-run onboarding: replaces all chrome and conversation.
    if matches!(st.modal, ActiveModal::Onboarding(_)) {
        st.transcript_hit_boxes.clear();
        st.transcript_area = (0, 0, 0, 0);
        st.transcript_start = 0;
        st.transcript_visible_text.clear();
        st.selection = None;
        st.pending_transcript_click = None;
        st.modal_rect = None;
        if let ActiveModal::Onboarding(ref onboarding) = st.modal {
            crate::commands::chat::tui::onboarding::render_onboarding_screen(
                frame, area, onboarding,
            );
        }
        return;
    }

    // Full-screen Settings screen: replaces row 0 tab bar and conversation entirely.
    if matches!(st.modal, ActiveModal::Settings(_)) {
        st.transcript_hit_boxes.clear();
        st.transcript_area = (0, 0, 0, 0);
        st.transcript_start = 0;
        st.transcript_visible_text.clear();
        st.selection = None;
        st.pending_transcript_click = None;
        st.modal_rect = None;
        if let ActiveModal::Settings(ref mut settings_state) = st.modal {
            crate::commands::chat::tui::settings_view::render_settings_screen(
                frame,
                area,
                settings_state,
                &mut st.settings_hit_boxes,
            );
        }
        return;
    }

    // Row 0: OpenCode-style top session tab bar.
    let tab_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: 1,
    };
    render_tab_bar(frame, tab_area, st, info.session_id);

    let body_area = Rect {
        x: area.x,
        y: area.y + 1,
        width: area.width,
        height: area.height.saturating_sub(1),
    };

    // Full-TUI team grid: cards over normal sessions; Enter switches session,
    // bottom input talks to the orchestrator session. No separate loop.
    if matches!(st.modal, ActiveModal::TeamGrid) {
        st.transcript_hit_boxes.clear();
        st.transcript_area = (0, 0, 0, 0);
        st.transcript_start = 0;
        st.transcript_visible_text.clear();
        st.selection = None;
        st.pending_transcript_click = None;
        // Live member states refresh on every frame while open (cheap file
        // reads; matches the old grid's 1s refresh without a timer task).
        if let Some(view) = st.team_grid.as_mut() {
            view.states = harness_core::team::read_all_member_states(&view.manifest);
            render_team_grid_full_tui(frame, body_area, view);
        }
        return;
    }

    // Full-TUI subagent view: no floating popup box; renders the subagent
    // transcript on the main canvas and replaces the bottom input box with the
    // subagent list drawer.
    if matches!(st.modal, ActiveModal::SubagentInspector { .. }) {
        st.transcript_hit_boxes.clear();
        st.transcript_area = (0, 0, 0, 0);
        st.transcript_start = 0;
        st.transcript_visible_text.clear();
        st.selection = None;
        st.pending_transcript_click = None;
        let spinner_tick = st.spinner_tick;
        if let ActiveModal::SubagentInspector {
            items,
            jobs,
            current_idx,
            scroll,
        } = &mut st.modal
        {
            let drawer_rect = render_subagent_inspector_full_tui(
                frame,
                body_area,
                items,
                jobs,
                *current_idx,
                scroll,
                spinner_tick,
                &mut st.subagent_inspector_cache,
                st.subagent_inspector_revision,
            );
            st.modal_rect = Some(drawer_rect);
        }
        return;
    }

    if matches!(st.modal, ActiveModal::JobInspector { .. }) {
        st.transcript_hit_boxes.clear();
        st.transcript_area = (0, 0, 0, 0);
        st.transcript_start = 0;
        st.transcript_visible_text.clear();
        st.selection = None;
        st.pending_transcript_click = None;
        if let ActiveModal::JobInspector {
            command,
            status,
            elapsed_secs,
            lines,
            scroll,
            follow,
            ..
        } = &mut st.modal
        {
            render_job_inspector(
                frame,
                body_area,
                JobInspectorView {
                    command,
                    status,
                    elapsed_secs: *elapsed_secs,
                    lines,
                },
                scroll,
                follow,
            );
        }
        return;
    }

    let turn_active = st.is_turn_active();

    let show_landing = st.turns.is_empty()
        && !turn_active
        && snap.compacting.is_none()
        && snap.transient_error.is_none();

    let pty_pane_open = snap.pty_pane.is_some();

    let composer_rect = if show_landing {
        st.transcript_hit_boxes.clear();
        st.transcript_area = (0, 0, 0, 0);
        st.transcript_start = 0;
        st.transcript_visible_text.clear();
        st.selection = None;
        st.pending_transcript_click = None;
        render_landing(frame, body_area, st, info, snap)
    } else {
        render_conversation(frame, body_area, st, snap, info, pty_pane_open)
    };

    if let Some(pane) = &snap.pty_pane {
        let transcript = Rect {
            x: st.transcript_area.0,
            y: st.transcript_area.1,
            width: st.transcript_area.2,
            height: st.transcript_area.3,
        };
        if let Some(rect) = pty_pane_rect(transcript) {
            // The pane covers this corner: a click there must not toggle the text underneath.
            st.transcript_hit_boxes
                .retain(|hit| hit.y < rect.y || hit.y >= rect.y + rect.height);
            render_pty_pane(frame, rect, pane);
        }
    }

    // Slash autocomplete popup sits directly above the composer when typing `/...`.
    if matches!(st.modal, ActiveModal::None)
        && !st.slash_popup.dismissed
        && !st.slash_popup.matches.is_empty()
        && st.composer.text.starts_with('/')
        && !st.composer.text.contains('\n')
        && !st.composer.text[1..].contains(' ')
    {
        render_slash_popup(frame, area, composer_rect, st);
    }

    // Active modal overlay renders on top of everything.
    render_modal(frame, area, st, info);

    // Safety net: Sanitize all buffer cells before crossterm renders them.
    // Any unexpanded tab or control character written to a terminal emulator
    // causes cursor jumps or unexpected line wrapping that desyncs the TUI viewport.
    let buf = frame.buffer_mut();
    for cell in buf.content.iter_mut() {
        if cell.symbol().contains('\t') || cell.symbol().chars().any(|c| c.is_control()) {
            cell.set_symbol(" ");
        }
    }
}

/// Largest char boundary at or below `index` (clamped to `s.len()`).
///
/// Indent widths above are measured in *bytes* across lines, but a line indented with
/// fullwidth spaces (3 bytes each) shares a byte count with no char boundary at the cut
/// another line proposed — slicing there panics mid-char in the render path.
fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index > s.len() {
        index = s.len();
    }
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub(crate) fn strip_terminal_indent(lines: &[String]) -> Vec<String> {
    let non_empty: Vec<&str> = lines
        .iter()
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return lines.to_vec();
    }
    let mut indents: Vec<usize> = non_empty
        .iter()
        .map(|s| s.len().saturating_sub(s.trim_start().len()))
        .collect();
    let min_indent = indents.iter().copied().min().unwrap_or(0);
    if min_indent >= 2 {
        return lines
            .iter()
            .map(|s| {
                if s.len() >= min_indent {
                    s[floor_char_boundary(s, min_indent)..].to_string()
                } else {
                    s.trim_start().to_string()
                }
            })
            .collect();
    }
    indents.sort_unstable();
    let cutoff = indents[indents.len() / 3];
    if cutoff >= 4 {
        return lines
            .iter()
            .map(|s| {
                let lead = s.len().saturating_sub(s.trim_start().len());
                if lead >= cutoff {
                    s[floor_char_boundary(s, cutoff)..].to_string()
                } else {
                    s.clone()
                }
            })
            .collect();
    }
    lines.to_vec()
}

/// The live pty mirror: the last screen the agent's pty session reported.
///
/// The session survives the call that opened it, so this pane is drawn from its own snapshot, not
/// from the running tool. Escape sequences and `\r` overwrites are already resolved by the pty
/// bridge, which is what makes a TUI read like a screen instead of raw control bytes.
pub(crate) fn render_pty_pane(frame: &mut Frame, rect: Rect, pane: &TuiPtyPane) {
    frame.render_widget(Clear, rect);

    let title = format!(
        " pty · {} ",
        truncate_to_cells(&pane.title, rect.width.saturating_sub(12) as usize)
    );
    let status = if pane.running {
        " running ".to_string()
    } else if pane.idle_secs >= 60 {
        format!(" idle {} ", format_elapsed_secs(pane.idle_secs))
    } else {
        " idle ".to_string()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_subtle()).bg(bg_surface()))
        .style(Style::default().bg(bg_surface()))
        .title(Span::styled(
            title,
            Style::default()
                .fg(accent_coral())
                .bg(bg_surface())
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(
            Line::from(Span::styled(
                status,
                Style::default().fg(text_dim()).bg(bg_surface()),
            ))
            .right_aligned(),
        );
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let width = inner.width as usize;
    let avail = inner.height as usize;
    if width == 0 || avail == 0 {
        return;
    }

    let lines = &pane.lines;
    let mut rows: Vec<Line<'static>> = Vec::with_capacity(avail);
    if lines.is_empty() {
        rows.push(parse_terminal_line(
            if pane.running {
                "waiting for screen…"
            } else {
                "no screen captured"
            },
            width,
        ));
    } else {
        let slice = if lines.len() > avail {
            let shown = avail.saturating_sub(1).max(1);
            let start = lines.len().saturating_sub(shown);
            rows.push(parse_terminal_line(
                &format!("… {start} earlier lines"),
                width,
            ));
            &lines[start..]
        } else {
            for _ in 0..avail.saturating_sub(lines.len()) {
                rows.push(parse_terminal_line("", width));
            }
            lines.as_slice()
        };
        for line in strip_terminal_indent(slice) {
            rows.push(parse_terminal_line(&line, width));
        }
    }

    frame.render_widget(
        Paragraph::new(rows).style(Style::default().bg(bg_surface())),
        inner,
    );
}

pub(crate) fn render_tab_bar(
    frame: &mut Frame,
    area: Rect,
    st: &mut TuiState,
    active_session_id: &str,
) {
    st.hit_boxes.clear();

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor_x = area.x;

    // `<N` session count indicator on far left.
    let count_label = format!(" <{} ", st.total_sessions_count.max(st.tabs.len()));
    let count_w = count_label.width() as u16;
    st.hit_boxes.push(TabHitBox {
        x_start: cursor_x,
        x_end: cursor_x + count_w,
        target: TabHitTarget::OverflowButton,
    });
    spans.push(Span::styled(
        count_label,
        Style::default().fg(text_muted()).bg(bg_canvas()),
    ));
    cursor_x += count_w;

    // Hover wash on the overflow count label when the pointer is over it.
    let hovered_overflow = matches!(st.modal, ActiveModal::None)
        && st
            .pointer
            .is_some_and(|(px, py)| py == area.y && px >= area.x && px < area.x + count_w);
    if hovered_overflow {
        if let Some(last) = spans.last_mut() {
            last.style = last.style.bg(bg_selected());
        }
    }

    // Leave 2 spaces before tabs.
    spans.push(Span::styled("  ", Style::default().bg(bg_canvas())));
    cursor_x += 2;

    // Determine how many trailing tabs fit within `area.width - 6`.
    let right_reserve: u16 = 4; // room for ` + `
    let max_tabs_x = area.x + area.width.saturating_sub(right_reserve);

    // Keep the active tab visible by taking a trailing window of tabs that includes it.
    let visible_tabs: Vec<(usize, &crate::commands::chat::tui::state::SessionTab)> =
        st.tabs.iter().enumerate().collect();
    let active_pos = visible_tabs
        .iter()
        .position(|(_, t)| t.id == active_session_id)
        .unwrap_or(visible_tabs.len().saturating_sub(1));

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TabIndicator {
        None,
        NeedsAttention,
        Busy,
        Done,
    }

    let active_turn_busy = st.is_turn_active();
    let modal = &st.modal;
    let pending_modals = &st.pending_modals;
    let background_sessions = &st.background_sessions;
    let web_bridge = &st.web_bridge;
    let tab_indicator = |tab_id: &str| -> TabIndicator {
        let remote_attention = web_bridge
            .as_ref()
            .is_some_and(|b| b.needs_attention(tab_id));
        let remote_busy = web_bridge
            .as_ref()
            .is_some_and(|b| b.is_session_busy(tab_id));
        let remote_done = web_bridge
            .as_ref()
            .is_some_and(|b| b.has_unread_done(tab_id));
        if tab_id == active_session_id {
            let active_popup = matches!(
                modal,
                ActiveModal::Approval { .. }
                    | ActiveModal::Clarify { .. }
                    | ActiveModal::Sudo { .. }
            ) || pending_modals.iter().any(|m| !m.is_closed());
            if active_popup {
                TabIndicator::NeedsAttention
            } else if active_turn_busy {
                TabIndicator::Busy
            } else {
                TabIndicator::None
            }
        } else if let Some(slot) = background_sessions.get(tab_id) {
            if slot.has_pending_popup() || remote_attention {
                TabIndicator::NeedsAttention
            } else if slot.remote_turn_active || remote_busy {
                TabIndicator::Busy
            } else if slot.has_unread_done || remote_done {
                TabIndicator::Done
            } else {
                TabIndicator::None
            }
        } else if remote_attention {
            TabIndicator::NeedsAttention
        } else if remote_busy {
            TabIndicator::Busy
        } else if remote_done {
            TabIndicator::Done
        } else {
            TabIndicator::None
        }
    };

    // Estimate widths and drop earliest tabs if overflowing.
    // Every tab carries a 2-cell `× ` delete affordance at its left edge
    // (the `×` glyph plus the space that separates it from the lead/indicator).
    const TAB_DELETE_WIDTH: usize = 2;
    let tab_display_width =
        |tab: &crate::commands::chat::tui::state::SessionTab, is_active: bool| -> u16 {
            let truncated = truncate_str(&tab.title, 18);
            let indicator_w = if tab_indicator(&tab.id) != TabIndicator::None {
                2
            } else {
                0
            };
            // `× ` delete cell, lead, indicator, title+2 trailing. The
            // 2-cell affordance is why the tests read the indicator dot at
            // `title_x - 4` for warned/done tabs (delete 2 + lead 1 + dot).
            if is_active {
                (truncated.width() + indicator_w + TAB_DELETE_WIDTH + 4) as u16
            } else {
                (truncated.width() + indicator_w + TAB_DELETE_WIDTH + 3) as u16
            }
        };

    let mut start_idx = 0usize;
    loop {
        let total_w: u16 = visible_tabs[start_idx..]
            .iter()
            .map(|(_, t)| tab_display_width(t, t.id == active_session_id))
            .sum();
        if cursor_x + total_w <= max_tabs_x || start_idx >= active_pos {
            break;
        }
        start_idx += 1;
    }

    let spinner = crate::commands::chat::tui::appearance::spinner_frame(st.spinner_tick);
    // Hidden-tab affordance: when earliest tabs were dropped to fit, say
    // how many and make the indicator itself open the picker (same target
    // as the `<N` count label). Without this, overflow is invisible.
    if start_idx > 0 {
        let hidden_label = format!(" ‹ +{} ", start_idx);
        let hw = hidden_label.width() as u16;
        if cursor_x + hw + 3 <= max_tabs_x {
            st.hit_boxes.push(TabHitBox {
                x_start: cursor_x,
                x_end: cursor_x + hw,
                target: TabHitTarget::OverflowButton,
            });
            spans.push(Span::styled(
                hidden_label,
                Style::default().fg(text_dim()).bg(bg_canvas()),
            ));
            cursor_x += hw;
        }
    }
    let slice = &visible_tabs[start_idx..];
    let slice_len = slice.len();
    for (rel_idx, (_, tab)) in slice.iter().enumerate() {
        let is_active = tab.id == active_session_id;
        let indicator = tab_indicator(&tab.id);
        let truncated = truncate_str(&tab.title, 18);
        let w = tab_display_width(tab, is_active);
        if cursor_x + w > max_tabs_x {
            break;
        }

        let mut style = if is_active {
            Style::default()
                .fg(text_primary())
                .bg(bg_surface())
                .add_modifier(Modifier::BOLD)
        } else if rel_idx == 0 && slice_len > 3 {
            Style::default().fg(text_dim()).bg(bg_canvas())
        } else {
            Style::default().fg(text_muted()).bg(bg_canvas())
        };
        if indicator == TabIndicator::NeedsAttention {
            style = style.fg(yellow_warn());
        }
        let bg = if is_active { bg_surface() } else { bg_canvas() };
        let hovered = !is_active
            && matches!(st.modal, ActiveModal::None)
            && st
                .pointer
                .is_some_and(|(px, py)| py == area.y && px >= cursor_x && px < cursor_x + w);
        if hovered {
            style = style.bg(bg_selected());
        }

        // The `×` delete cell owns the first 2 cells of the tab (glyph + gap);
        // the rest of the tab switches. Push the delete hit first, then the
        // session hit for the remainder, so a click on the glyph never
        // reaches the switch arm (mouse handling takes the first match).
        st.hit_boxes.push(TabHitBox {
            x_start: cursor_x,
            x_end: cursor_x + TAB_DELETE_WIDTH as u16,
            target: TabHitTarget::DeleteSession(tab.id.clone()),
        });
        st.hit_boxes.push(TabHitBox {
            x_start: cursor_x + TAB_DELETE_WIDTH as u16,
            x_end: cursor_x + w,
            target: TabHitTarget::Session(tab.id.clone()),
        });
        let delete_hovered = matches!(st.modal, ActiveModal::None)
            && st.pointer.is_some_and(|(px, py)| {
                py == area.y
                    && px >= cursor_x
                    && px < cursor_x + TAB_DELETE_WIDTH as u16
            });
        let delete_style = if delete_hovered {
            Style::default().fg(red_err()).bg(bg_selected())
        } else {
            Style::default().fg(text_dim()).bg(bg)
        };
        spans.push(Span::styled("× ", delete_style));
        let lead = if is_active { "  " } else { " " };
        spans.push(Span::styled(lead, style));
        let indicator_bg = if hovered { bg_selected() } else { bg };
        match indicator {
            TabIndicator::NeedsAttention => {
                spans.push(Span::styled(
                    "● ",
                    Style::default().fg(yellow_warn()).bg(indicator_bg),
                ));
            }
            TabIndicator::Busy => {
                spans.push(Span::styled(
                    format!("{spinner} "),
                    Style::default().fg(accent_coral()).bg(indicator_bg),
                ));
            }
            TabIndicator::Done => {
                spans.push(Span::styled(
                    "● ",
                    Style::default().fg(green_ok()).bg(indicator_bg),
                ));
            }
            TabIndicator::None => {}
        }
        spans.push(Span::styled(format!("{truncated}  "), style));
        cursor_x += w;
    }

    // `+` button right after the tabs (just like Screenshot 2).
    if cursor_x + 3 <= area.x + area.width {
        let plus_label = " + ";
        let pw = plus_label.width() as u16;
        st.hit_boxes.push(TabHitBox {
            x_start: cursor_x,
            x_end: cursor_x + pw,
            target: TabHitTarget::NewSession,
        });
        let plus_bg = if matches!(st.modal, ActiveModal::None)
            && st
                .pointer
                .is_some_and(|(px, py)| py == area.y && px >= cursor_x && px < cursor_x + pw)
        {
            bg_selected()
        } else {
            bg_canvas()
        };
        spans.push(Span::styled(
            plus_label,
            Style::default().fg(text_muted()).bg(plus_bg),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

pub(crate) fn render_landing(
    frame: &mut Frame,
    area: Rect,
    st: &mut TuiState,
    info: &FooterInfo<'_>,
    snap: &TuiLiveSnapshot,
) -> Rect {
    let box_width = area
        .width
        .saturating_sub(12)
        .clamp(40, 84)
        .min(area.width.saturating_sub(2));
    let box_x = area.x + (area.width.saturating_sub(box_width)) / 2;

    let inner_text_w = box_width.saturating_sub(5) as usize;
    let wrapped_input = wrap_composer_lines(&st.composer.text, st.composer.cursor, inner_text_w);
    let input_rows = wrapped_input.lines.len().clamp(1, 5) as u16;
    let preview_h = composer_preview_height(st, box_width.saturating_sub(3));
    // Card height: 1 top pad + preview strip + 1 gap + input_rows + 1 blank spacer + footer.
    let card_h = input_rows + 3 + preview_h + u16::from(preview_h > 0);

    // Optional chrome strips above composer. Capped for the same reason as in the conversation
    // layout: transient status must never be able to take the pane. The
    // background-saver card is a separate bounded strip (see below), so its
    // rows never compete with the queue/error rows for this cap.
    let chrome_lines = build_chrome_lines(st, snap, info.in_flight_tools, box_width as usize);
    let chrome_h = chrome_lines.len().min(MAX_CHROME_ROWS) as u16;
    let saver_lines = build_saver_card_lines(snap, box_width as usize);
    let saver_h = saver_lines.len() as u16;

    // Total vertical lockup: logo + gap (2) + chrome + saver card + card + hint (1) + gap (1) + status (2).
    // Short/narrow terminals collapse the 3-row block logo to a 1-row wordmark
    // (or nothing at all) so the composer card never gets pushed off-frame.
    let status_rows: u16 = if area.width < 58 { 3 } else { 2 };
    let logo_h: u16 = if area.height < 10 {
        0
    } else if area.height < 16 || area.width < 34 {
        1
    } else {
        3
    };
    let total_h = logo_h + 2 + chrome_h + saver_h + card_h + 1 + 1 + status_rows;
    let top_y = area.y + area.height.saturating_sub(total_h + 1) / 2;

    // 1. Centered `luna` block logo (or compact wordmark on short frames)
    if logo_h == 1 {
        let label = "☾ L U N A";
        let lw = label.width() as u16;
        let lx = area.x + area.width.saturating_sub(lw) / 2;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                label,
                Style::default().fg(text_primary()).bg(bg_canvas()),
            ))),
            Rect {
                x: lx,
                y: top_y,
                width: lw.min(area.width),
                height: 1,
            },
        );
    } else if logo_h == 3 {
        let logo_w = (LUNA_LOGO_LEFT[0].width() + LUNA_LOGO_RIGHT[0].width()) as u16;
        let logo_x = area.x + area.width.saturating_sub(logo_w) / 2;
        for (row_idx, (left, right)) in LUNA_LOGO_LEFT
            .iter()
            .zip(LUNA_LOGO_RIGHT.iter())
            .enumerate()
        {
            let y = top_y + row_idx as u16;
            if y >= area.y + area.height {
                break;
            }
            let line = Line::from(vec![
                Span::styled(*left, Style::default().fg(logo_gray()).bg(bg_canvas())),
                Span::styled(
                    *right,
                    Style::default()
                        .fg(text_primary())
                        .bg(bg_canvas())
                        .add_modifier(Modifier::BOLD),
                ),
            ]);
            frame.render_widget(
                Paragraph::new(line),
                Rect {
                    x: logo_x,
                    y,
                    width: logo_w.min(area.width.saturating_sub(logo_x - area.x)),
                    height: 1,
                },
            );
        }
    }

    let mut cur_y = top_y + logo_h;
    cur_y += 1;

    if chrome_h > 0 {
        let chrome_rect = Rect {
            x: box_x,
            y: cur_y,
            width: box_width,
            height: chrome_h,
        };
        let take_from = chrome_lines.len().saturating_sub(chrome_h as usize);
        let visible_chrome = &chrome_lines[take_from..];
        frame.render_widget(Paragraph::new(visible_chrome.to_vec()), chrome_rect);
        cur_y += chrome_h;
    }

    if saver_h > 0 {
        frame.render_widget(
            Paragraph::new(saver_lines),
            Rect {
                x: box_x,
                y: cur_y,
                width: box_width,
                height: saver_h,
            },
        );
        cur_y += saver_h;
    }

    // 3. Centered composer card
    let composer_rect = Rect {
        x: box_x,
        y: cur_y,
        width: box_width,
        height: card_h.min(area.y + area.height.saturating_sub(cur_y + 2)),
    };
    render_composer_card(frame, composer_rect, st, info, snap, &wrapped_input, true);

    // 4. Hint row right below composer card
    let hint_y = composer_rect.y + composer_rect.height;
    if hint_y < area.y + area.height {
        render_composer_hint_row(
            frame,
            Rect {
                x: box_x,
                y: hint_y,
                width: box_width,
                height: 1,
            },
            st,
            Some(snap),
            info.in_flight_tools,
            None,
            true,
        );
    }

    // 5. Feature & memory-saver status strip below hint row
    let ver_y = area.y + area.height.saturating_sub(1);
    let status_lines = build_landing_status_lines(&info.features, area.width as usize);
    for (idx, (line, line_w)) in status_lines.into_iter().enumerate() {
        let sy = hint_y + 2 + idx as u16;
        if sy >= ver_y {
            break;
        }
        let draw_w = (line_w as u16).min(area.width);
        let sx = area.x + area.width.saturating_sub(draw_w) / 2;
        frame.render_widget(
            Paragraph::new(line),
            Rect {
                x: sx,
                y: sy,
                width: draw_w,
                height: 1,
            },
        );
    }

    // 6. Bottom-right version tag (`0.1.8`)
    let ver_w = (st.version.width() + 2) as u16;
    if ver_y > hint_y && area.width > ver_w {
        let ver_x = area.x + area.width - ver_w;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("{} ", st.version),
                Style::default().fg(text_muted()).bg(bg_canvas()),
            ))),
            Rect {
                x: ver_x,
                y: ver_y,
                width: ver_w,
                height: 1,
            },
        );
    }

    composer_rect
}

pub(crate) fn feature_status_spans(
    name: &str,
    item: FeatureLandingItem,
) -> (Vec<Span<'static>>, usize) {
    if item.enabled {
        let text_len = 2 + name.width() + 3;
        (
            vec![
                Span::styled("● ", Style::default().fg(green_ok()).bg(bg_canvas())),
                Span::styled(
                    name.to_string(),
                    Style::default().fg(text_primary()).bg(bg_canvas()),
                ),
                Span::styled(" on", Style::default().fg(text_muted()).bg(bg_canvas())),
            ],
            text_len,
        )
    } else {
        let suffix = match item.disabled_days_left {
            Some(days) => format!(" off ({days}d)"),
            None => " off".to_string(),
        };
        let text_len = 2 + name.width() + suffix.width();
        (
            vec![
                Span::styled("○ ", Style::default().fg(text_dim()).bg(bg_canvas())),
                Span::styled(
                    name.to_string(),
                    Style::default().fg(text_dim()).bg(bg_canvas()),
                ),
                Span::styled(suffix, Style::default().fg(text_dim()).bg(bg_canvas())),
            ],
            text_len,
        )
    }
}

pub(crate) fn join_feature_spans(items: &[(&str, FeatureLandingItem)]) -> (Line<'static>, usize) {
    let mut spans = Vec::new();
    let mut width = 0usize;
    for (idx, (name, item)) in items.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(
                " · ",
                Style::default().fg(text_dim()).bg(bg_canvas()),
            ));
            width += 3;
        }
        let (part, part_w) = feature_status_spans(name, *item);
        spans.extend(part);
        width += part_w;
    }
    (Line::from(spans), width)
}

pub(crate) fn build_landing_status_lines(
    features: &LandingFeaturesStatus,
    avail_width: usize,
) -> Vec<(Line<'static>, usize)> {
    let entries = [
        ("mcp", features.mcp),
        ("skills", features.skills),
        ("memory", features.memory),
        ("notes", features.notes),
    ];
    let mut lines = Vec::new();
    if avail_width < 58 {
        lines.push(join_feature_spans(&entries[..2]));
        lines.push(join_feature_spans(&entries[2..]));
    } else {
        lines.push(join_feature_spans(&entries));
    }

    let (saver_label, saver_color) = match features.memory_mode {
        harness_core::MemoryMode::Session => ("session", text_primary()),
        harness_core::MemoryMode::Background => ("background saver", cyan_link()),
    };
    let saver_w = "saver: ".width() + saver_label.width();
    lines.push((
        Line::from(vec![
            Span::styled("saver: ", Style::default().fg(text_muted()).bg(bg_canvas())),
            Span::styled(
                saver_label,
                Style::default().fg(saver_color).bg(bg_canvas()),
            ),
        ]),
        saver_w,
    ));

    if !features.pinned_skills.is_empty() {
        let text = format!("pinned: {}", features.pinned_skills.join(", "));
        let w = text.width();
        lines.push((
            Line::from(vec![
                Span::styled(
                    "pinned: ",
                    Style::default().fg(text_muted()).bg(bg_canvas()),
                ),
                Span::styled(
                    features.pinned_skills.join(", "),
                    Style::default().fg(accent_coral()).bg(bg_canvas()),
                ),
            ]),
            w,
        ));
    }
    lines
}

pub(crate) fn render_conversation(
    frame: &mut Frame,
    area: Rect,
    st: &mut TuiState,
    snap: &TuiLiveSnapshot,
    info: &FooterInfo<'_>,
    pty_pane_open: bool,
) -> Rect {
    let margin = if area.width >= 48 { 2 } else { 1 };
    let content_x = area.x + margin;
    let content_w = area.width.saturating_sub(margin * 2).max(16);

    // Compute composer height
    let inner_text_w = content_w.saturating_sub(5) as usize;
    let wrapped_input = wrap_composer_lines(&st.composer.text, st.composer.cursor, inner_text_w);
    let input_rows = wrapped_input.lines.len().clamp(1, 6) as u16;
    let preview_h = composer_preview_height(st, content_w.saturating_sub(3));
    let card_h = input_rows + 3 + preview_h + u16::from(preview_h > 0);

    // Optional chrome strips above composer (delegate, memory notices, queue, compaction, error).
    // Todos render inline inside the conversation as clean cards (never sticky above the composer).
    // Capped: an uncapped chrome grows with whatever is running and leaves the transcript at its
    // floor, which reads as the transcript having been swallowed. The child's own call rows are not
    // chrome — they are drawn in the transcript — so they are no longer counted into this cap.
    let chrome_lines = build_chrome_lines(st, snap, info.in_flight_tools, content_w as usize);
    let chrome_h = chrome_lines.len().min(MAX_CHROME_ROWS) as u16;
    // The background-saver card hangs between the chrome strip and the
    // composer as its own bounded strip (MAX_SAVER_CARD_ROWS incl. header),
    // so the actual saved memories/notes stay readable until the user sends
    // the next message — and are never tail-sliced away behind other chrome.
    let saver_lines = build_saver_card_lines(snap, content_w as usize);
    let saver_h = saver_lines.len() as u16;

    let bottom_total = chrome_h + saver_h + card_h + 1; // +1 for bottom status hint row
    let transcript_h = area.height.saturating_sub(bottom_total + 1).max(3);

    let transcript_rect = Rect {
        x: content_x,
        y: area.y + 1,
        width: content_w,
        height: transcript_h,
    };

    let card_inner_w = (content_w as usize).saturating_sub(4).max(12);

    // Build/update settled transcript cache and active turn lines
    let (notice_lines, active_lines, active_hit_targets) = build_active_and_notice_lines(
        st,
        snap,
        info,
        content_w as usize,
        card_inner_w,
        pty_pane_open,
    );
    // Full-rebuild remap: the anchor is an absolute line index into the settled
    // cache, but a rebuild rewraps every turn. Any cache-validity dimension in
    // `ensure_settled_transcript` (width, card width, process/thinking/tool
    // expansion, auto-hide, block limit, theme) forces that rebuild, so capture
    // (turn, offset) from the OLD cache whenever any of them changed, then
    // re-derive the absolute anchor from the NEW cache so the same text stays
    // on top. (Append-only and `invalidate_from_turn` paths keep earlier turns'
    // line indices intact, so no remap is needed there.)
    let anchor_turn_pos: Option<(usize, usize)> = match st.scroll_anchor_top {
        Some(top)
            if st.settled_cache.session_id != info.session_id
                || st.settled_cache.width != content_w as usize
                || st.settled_cache.card_inner_w != card_inner_w
                || st.settled_cache.process_expanded != st.process_expanded
                || st.settled_cache.auto_hide_thinking != st.auto_hide_thinking
                || st.settled_cache.block_limit != st.block_limit
                || st.settled_cache.theme != crate::commands::chat::tui::theme::active_theme()
                || st.settled_cache.theme_variant
                    != crate::commands::chat::tui::theme::active_variant()
                || st.settled_cache.expanded_thinking != st.expanded_thinking
                || st.settled_cache.expanded_tools != st.expanded_tools
                || st.settled_cache.expanded_turns != st.expanded_turns
                || st.settled_cache.collapsed_turns != st.collapsed_turns
                || st.settled_cache.todo_collapsed != snap.todo_collapsed =>
        {
            let starts = &st.settled_cache.turn_starts;
            match starts.partition_point(|&s| s <= top) {
                0 => None,
                n => Some((n - 1, top - starts[n - 1])),
            }
        }
        _ => None,
    };
    ensure_settled_transcript_with_jobs_and_todo(
        st,
        info,
        content_w as usize,
        card_inner_w,
        &snap.active_background_jobs,
        st.spinner_tick,
        snap.todo_collapsed,
    );
    if let Some((turn_idx, offset_in_turn)) = anchor_turn_pos {
        if let Some(&new_start) = st.settled_cache.turn_starts.get(turn_idx) {
            st.scroll_anchor_top = Some(new_start + offset_in_turn);
        }
    }

    let settled_len = st.settled_cache.lines.len();
    let notice_len = notice_lines.len();
    let active_len = active_lines.len();
    let total_lines = settled_len + notice_len + active_len;

    // While scrolled up, pin the top visible transcript line (`scroll_anchor_top`) so streaming
    // output, tool updates, chrome height changes, or turn completion at the bottom never push
    // what the user is reading out of view.
    let full_view_h = transcript_rect.height as usize;
    let badge_room = full_view_h > 1 && transcript_rect.width > 18;
    let bottom_max_scroll = total_lines.saturating_sub(full_view_h);
    let badge_view_h = if badge_room {
        full_view_h - 1
    } else {
        full_view_h
    };
    let badge_max_scroll = total_lines.saturating_sub(badge_view_h);

    if st.scroll_anchor_top.is_none() && st.scroll_from_bottom > 0 {
        st.scroll_anchor_top = Some(badge_max_scroll.saturating_sub(st.scroll_from_bottom));
    }

    let (view_h, start, show_badge) = if let Some(anchor_top) = st.scroll_anchor_top {
        if bottom_max_scroll == 0 || anchor_top >= bottom_max_scroll {
            st.jump_to_latest();
            st.max_scroll = bottom_max_scroll;
            (full_view_h, bottom_max_scroll, false)
        } else {
            let start = anchor_top.min(badge_max_scroll);
            st.scroll_anchor_top = Some(start);
            st.max_scroll = badge_max_scroll;
            st.scroll_from_bottom = badge_max_scroll.saturating_sub(start).max(1);
            (badge_view_h, start, badge_room)
        }
    } else {
        st.max_scroll = bottom_max_scroll;
        st.scroll_from_bottom = 0;
        (full_view_h, bottom_max_scroll, false)
    };
    let end = (start + view_h).min(total_lines);

    // Bottom-anchor when following the latest lines: a short conversation
    // hugs the composer instead of floating at the top with a void under it.
    // A scrolled-up (anchored) view keeps top alignment so the pinned line
    // stays put.
    let row_offset = if st.scroll_anchor_top.is_none() {
        view_h.saturating_sub(end - start) as u16
    } else {
        0
    };

    st.transcript_area = (
        transcript_rect.x,
        transcript_rect.y + row_offset,
        transcript_rect.width,
        (end - start) as u16,
    );
    st.transcript_start = start;

    st.transcript_hit_boxes.clear();
    // Hit targets are appended in line order, so the visible window is a slice, not a
    // scan of the whole transcript's targets on every frame.
    let hit_from = st
        .settled_cache
        .hit_targets
        .partition_point(|(line_idx, _)| *line_idx < start);
    for (line_idx, target) in &st.settled_cache.hit_targets[hit_from..] {
        if *line_idx >= end {
            break;
        }
        let screen_y = transcript_rect.y + row_offset + (*line_idx - start) as u16;
        st.transcript_hit_boxes.push(TranscriptHitBox {
            y: screen_y,
            x_start: transcript_rect.x,
            x_end: transcript_rect.x + transcript_rect.width,
            target: target.clone(),
        });
    }
    let active_base = settled_len + notice_len;
    for (rel_idx, target) in active_hit_targets {
        let line_idx = active_base + rel_idx;
        if line_idx >= start && line_idx < end {
            let screen_y = transcript_rect.y + row_offset + (line_idx - start) as u16;
            st.transcript_hit_boxes.push(TranscriptHitBox {
                y: screen_y,
                x_start: transcript_rect.x,
                x_end: transcript_rect.x + transcript_rect.width,
                target,
            });
        }
    }

    // Hover runs: merge contiguous rows that share one click target into a
    // single card region (cards push one hit target per rendered line).
    st.hover_hit_boxes.clear();
    {
        let mut iter = st.transcript_hit_boxes.iter().peekable();
        while let Some(hit) = iter.next() {
            let mut y_end = hit.y;
            while let Some(next_hit) = iter.peek() {
                if next_hit.y == y_end + 1 && next_hit.target == hit.target {
                    y_end = next_hit.y;
                    iter.next();
                } else {
                    break;
                }
            }
            st.hover_hit_boxes.push(HoverHitBox {
                y_start: hit.y,
                x_start: hit.x_start,
                x_end: hit.x_end,
                y_end,
            });
        }
    }
    let hovered_row: Option<u16> = if matches!(st.modal, ActiveModal::None)
        && st.selection.is_none()
    {
        st.pointer.and_then(|(px, py)| {
            st.hover_hit_boxes
                .iter()
                .find(|hb| py >= hb.y_start && py <= hb.y_end && px >= hb.x_start && px < hb.x_end)
                .map(|_hb| py)
        })
    } else {
        None
    };

    let selection_bounds = st.selection.map(|sel| sel.bounds());
    let selected = |line: usize, col: usize| {
        selection_bounds.is_some_and(|(start, end)| (line, col) >= start && (line, col) <= end)
    };
    let hovered_box: Option<&HoverHitBox> = hovered_row.and_then(|py| {
        st.hover_hit_boxes
            .iter()
            .find(|hb| py >= hb.y_start && py <= hb.y_end)
    });
    let mut visible_slice: Vec<Line<'static>> = Vec::with_capacity(end.saturating_sub(start));
    let mut visible_text: Vec<String> = Vec::with_capacity(end.saturating_sub(start));
    for i in start..end {
        let source = if i < settled_len {
            &st.settled_cache.lines[i]
        } else if i < settled_len + notice_len {
            &notice_lines[i - settled_len]
        } else {
            &active_lines[i - settled_len - notice_len]
        };
        visible_text.push(line_plain_text(source));
        let mut line = source.clone();
        if let Some(((sel_start_line, sel_start_col), (sel_end_line, sel_end_col))) =
            selection_bounds
        {
            if i >= sel_start_line && i <= sel_end_line {
                let from = if i == sel_start_line {
                    sel_start_col
                } else {
                    0
                };
                let to = if i == sel_end_line {
                    sel_end_col.saturating_add(1)
                } else {
                    usize::MAX
                };
                line = highlight_line_selection(line, from, to);
            }
        }
        // Hover wash over the whole card run: every cell of the row takes the
        // selected background, except diff add/del tint spans, which keep their
        // green/red tint so the change kind stays readable under the pointer.
        // Hover is suppressed above while a selection exists, so this never
        // fights `bg_selection`.
        if let Some(hb) = hovered_box {
            let screen_y = transcript_rect.y + row_offset + (i - start) as u16;
            if screen_y >= hb.y_start && screen_y <= hb.y_end {
                line.spans = line
                    .spans
                    .into_iter()
                    .map(|span| {
                        let bg = span.style.bg;
                        if bg == Some(diff_add_bg()) || bg == Some(diff_del_bg()) {
                            Span::styled(span.content, span.style)
                        } else {
                            Span::styled(span.content, span.style.bg(bg_selected()))
                        }
                    })
                    .collect();
            }
        }
        visible_slice.push(line);
    }
    st.transcript_visible_text = visible_text;

    // Fill the blank cells after a selected line so a block drag visibly reaches the pointer's
    // row instead of highlighting only the text up to that line's right margin.
    if selection_bounds.is_some() {
        for i in start..end {
            let row = transcript_rect.y + row_offset + (i - start) as u16;
            let line_w = visible_slice[i - start]
                .spans
                .iter()
                .map(|s| s.content.width())
                .sum::<usize>()
                .min(transcript_rect.width as usize);
            if !selected(i, line_w) {
                continue;
            }
            for col in line_w..transcript_rect.width as usize {
                if !selected(i, col) {
                    break;
                }
                let Some(cell) = frame
                    .buffer_mut()
                    .cell_mut((transcript_rect.x + col as u16, row))
                else {
                    continue;
                };
                cell.set_style(Style::default().bg(bg_selection()));
            }
        }
    }

    let visible_rect = if end > start {
        Rect {
            y: transcript_rect.y + row_offset,
            height: (end - start) as u16,
            ..transcript_rect
        }
    } else {
        transcript_rect
    };
    frame.render_widget(Paragraph::new(visible_slice), visible_rect);

    // Scroll-to-latest badge, on its own row just below the transcript when scrolled up.
    if show_badge {
        // Compact 1-line "Last message" jump pill at the top-right when scrolled up
        // (same height as "Jump to latest ↓"; hidden automatically at the bottom).
        let last_preview = st.turns.last().and_then(|t| {
            let reply = t.reply.trim();
            let src = if !reply.is_empty() {
                reply
            } else {
                t.user_query.trim()
            };
            let first_line = src.lines().find(|l| !l.trim().is_empty())?.trim();
            Some(first_line.to_string())
        });
        if let Some(preview) = last_preview {
            let max_preview = (transcript_rect.width as usize / 2).clamp(12, 48);
            let short = truncate_str(&preview, max_preview);
            let top_badge = format!(" Last: {short} ↓ ");
            let tw = top_badge.width() as u16;
            if transcript_rect.width > tw && transcript_rect.height > 1 {
                let top_x = transcript_rect.x + transcript_rect.width - tw;
                let top_y = transcript_rect.y;
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        top_badge,
                        Style::default().fg(text_primary()).bg(bg_canvas()),
                    ))),
                    Rect {
                        x: top_x,
                        y: top_y,
                        width: tw,
                        height: 1,
                    },
                );
                st.transcript_hit_boxes.push(TranscriptHitBox {
                    y: top_y,
                    x_start: top_x,
                    x_end: top_x + tw,
                    target: TranscriptClickTarget::JumpToLatest,
                });
            }
        }
        let badge = " Jump to latest ↓ ";
        let bw = badge.width() as u16;
        if transcript_rect.width > bw {
            let badge_x = transcript_rect.x + transcript_rect.width - bw;
            let badge_y = transcript_rect.y + view_h as u16;
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    badge,
                    Style::default().fg(text_primary()).bg(bg_canvas()),
                ))),
                Rect {
                    x: badge_x,
                    y: badge_y,
                    width: bw,
                    height: 1,
                },
            );
            st.transcript_hit_boxes.push(TranscriptHitBox {
                y: badge_y,
                x_start: badge_x,
                x_end: badge_x + bw,
                target: TranscriptClickTarget::JumpToLatest,
            });
        }
    }

    let mut cur_y = transcript_rect.y + transcript_rect.height;

    if chrome_h > 0 {
        let take_from = chrome_lines.len().saturating_sub(chrome_h as usize);
        let visible_chrome = &chrome_lines[take_from..];
        frame.render_widget(
            Paragraph::new(visible_chrome.to_vec()),
            Rect {
                x: content_x,
                y: cur_y,
                width: content_w,
                height: chrome_h,
            },
        );
        cur_y += chrome_h;
    }

    if saver_h > 0 {
        frame.render_widget(
            Paragraph::new(saver_lines),
            Rect {
                x: content_x,
                y: cur_y,
                width: content_w,
                height: saver_h,
            },
        );
        cur_y += saver_h;
    }

    let composer_rect = Rect {
        x: content_x,
        y: cur_y,
        width: content_w,
        height: card_h.min(area.y + area.height.saturating_sub(cur_y + 1)),
    };
    render_composer_card(frame, composer_rect, st, info, snap, &wrapped_input, false);

    let hint_y = composer_rect.y + composer_rect.height;
    if hint_y < area.y + area.height {
        let ctx_pct = if snap.context_max > 0 {
            ((snap.context_used as f64 / snap.context_max as f64) * 100.0).round() as u32
        } else {
            0
        };
        let ctx_label = format!("{} ({ctx_pct}%)", humanize_tokens(snap.context_used));
        render_composer_hint_row(
            frame,
            Rect {
                x: content_x,
                y: hint_y,
                width: content_w,
                height: 1,
            },
            st,
            Some(snap),
            info.in_flight_tools,
            Some(&ctx_label),
            false,
        );
    }

    composer_rect
}

pub mod cards;
pub mod composer;
pub mod modals;
pub mod palette;
pub mod subagents;
pub mod team_grid;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) use cards::*;
pub(crate) use composer::*;
pub(crate) use modals::*;
pub use palette::*;
pub(crate) use subagents::*;
pub(crate) use team_grid::*;
