//! State structures for the full-screen OpenCode-style TUI.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use harness_core::{HarnessError, ReasoningEffort, TurnOutcome};
use ratatui::style::Color;
use ratatui::text::Line;
use tokio_util::sync::CancellationToken;

use super::super::commands::CommandEntry;
use super::super::helpers::IdleMemoryPass;
use super::super::render::TurnRecord;
use super::super::ChatAgent;
use super::actions::orchestrator::Phase;

use super::theme::bg_surface;

/// Agent execution mode toggled by `Shift+Tab` (shown in coral/accent on composer footer).
/// Which model slot a provider → model picker is choosing for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ModelTarget {
    /// The live session model (`/model`).
    #[default]
    Session,
    /// The persisted default model (`/default_model`). `global` is the scope the caller already
    /// supplied; `None` means ask with a follow-up picker.
    Default { global: Option<bool> },
    /// The unified background model (`/bg-model`) used for compaction, background memory/notes
    /// saver, and `/instructions` prompt refinement.
    BgModel { global: Option<bool> },
    /// The model used to answer questions or suggestions inside the approval popup.
    Approval,
    /// The model asked to describe an image when the session model rejects one.
    ImageFallback,
    /// Main model inside the `/orchestrator` editor.
    OrchestratorMain,
    /// Subagent entry inside the `/orchestrator` editor (`None` = append new, `Some(i)` = replace).
    OrchestratorSubagent(Option<usize>),
    /// `/subagent` fallback slot (`None` = append new, `Some(i)` = replace that slot).
    SubagentSlot(Option<usize>),
}

/// Async result returned by the approval-model assistant query for an open approval modal.
#[derive(Debug, Clone)]
pub struct ApprovalReply {
    pub call_id: String,
    pub result: Result<String, String>,
}

/// A choice a generic TUI select modal hands back to the action layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectAction {
    SettingsMain,
    SettingsBlockLimit,
    SettingsTheme,
    SettingsThemeVariant,
    SettingsVoice,
    SettingsVoiceList,
    SettingsMemoryCards,
    DirScope {
        path: String,
    },
    ModelScope {
        target: ModelTarget,
        provider: String,
        model: String,
    },
    ConnectMenu,
    /// The `auto` setup gate popup: connect, pick the approval model, add an instruction, or
    /// cancel back to the composer.
    DecisionGate,
    ConnectAddProvider {
        ids: Vec<String>,
    },
    ConnectRemoveProvider {
        ids: Vec<String>,
    },
    ConnectRemoveCredential {
        provider: String,
        ids: Vec<String>,
    },
    ConnectPriorityProvider {
        ids: Vec<String>,
    },
    ConnectPriorityCredential {
        provider: String,
        ids: Vec<String>,
    },
    ConnectPriorityScope {
        provider: String,
        id: String,
        has_override: bool,
    },
    ConnectStrategyProvider {
        ids: Vec<String>,
    },
    ConnectStrategy {
        provider: String,
    },
    ConnectResetCooldowns {
        ids: Vec<String>,
    },
    ProfileDeleteConfirm {
        name: String,
    },
    SkillPinSelect {
        skills: Vec<String>,
    },
    SkillPinScope {
        skill: String,
    },
    ProfileCreateProviders {
        name: String,
        summary: String,
    },
    MemoryProject {
        projects: Vec<String>,
    },
    EditOrchestrator {
        names: Vec<String>,
    },
    UseOrchestrator {
        names: Vec<String>,
    },
    InstructionsList {
        ids: Vec<String>,
    },
    InstructionsAddMethod,
    InstructionItemMenu {
        id: String,
    },
    /// The `/subagent` list: choosing a slot opens its menu; the trailing rows add/clear.
    SubagentList,
    SubagentSlotMenu {
        index: usize,
    },
    SubagentMoveTarget {
        index: usize,
    },
    /// `/opencode-free-bypass` setup step 1: "Are you using mobile data?"
    /// (Yes → ADB device picker; No → data-required popup, abort).
    BypassUsesMobileData,
    /// Setup step 2: pick a connected device (serials in order; the trailing row is
    /// "type a different address…", which opens the manual input popup).
    BypassPickDevice {
        serials: Vec<String>,
    },
    /// Setup guide "Done": preceded by the USB-cable instructions; runs the
    /// USB→TCP/IP switch on the first connected device, then connect+verify.
    BypassGuideDone,
    /// Setup confirmation: shows the detected device's details; choice 0
    /// (Confirm) persists + connects + arms, anything else (Cancel) aborts
    /// without persisting or arming.
    BypassConfirmDevice {
        serial: String,
    },
    /// Quick menu opened by `/opencode-free-bypass` without re-running setup:
    /// toggle ON/OFF, set post-reset watch timeout, or re-run device setup.
    BypassMenu {
        armed: bool,
    },
    /// Timeout picker inside `/opencode-free-bypass` for `post_reset_timeout_secs`.
    BypassTimeoutPicker {
        options: Vec<u64>,
    },
    /// Right-click on a running tool call: ban its shell command pattern.
    BanToolCommand {
        command: String,
    },
    /// `/ban` list: selecting one removes that ban.
    BanListUnban {
        bans: Vec<String>,
    },
    /// Right-click on a held mid-turn message (or the queued hint row): the
    /// popup offers Interrupt / Edit. `HeldKey` names which message it acts
    /// on, so the choice still lands on the same message after other rows move.
    HeldMessageMenu {
        key: HeldMessageKey,
    },
    /// Edit tapped while the composer already holds a draft: replace the
    /// draft with the held text, or cancel and keep the draft.
    HeldMessageEditConfirm {
        key: HeldMessageKey,
    },
}

/// Which held message a right-click menu acts on.
///
/// Mid-turn messages sent while a tool runs live in two places: the local
/// turn's `InterruptHandle` pending queue (matched by exact text), and —
/// for the `st.queue` fallback (compaction, busy agent, remote-undelivered)
/// — by index into `st.queue`. Remote mid-turn messages were already sent
/// to the daemon as a redirect, so they carry no client-side copy and are
/// never offered here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeldMessageKey {
    /// Local turn: `env.in_flight_tools` holds a user-message card with this
    /// exact text and the held status; the owning pending entry is found by
    /// text in `InterruptHandle` (see `actions::queued`).
    LocalPending(String),
    /// Fallback queue: index into `TuiState::queue` at menu-open time, plus a
    /// text snapshot so resolution survives shifts while the menu is open.
    Queued { index: usize, text: String },
}

/// Text a generic TUI input modal hands back to the action layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputAction {
    DirPath {
        /// `Some(true)` persists globally, `Some(false)` is session-only, and `None`
        /// asks for the scope in a follow-up picker.
        scope: Option<bool>,
    },
    ApiKeyLabel {
        provider: String,
    },
    ApiKeySecret {
        provider: String,
        label: String,
    },
    CustomProviderName,
    CustomProviderEndpoint {
        provider: String,
    },
    CustomProviderApiKey {
        provider: String,
        endpoint: String,
    },
    CreateOrchestrator,
    AutoCompactThreshold,
    AutoCompactPercent {
        threshold: usize,
    },
    ProfileCreateName,
    ProfileCreateSummary {
        name: String,
    },
    MemoryCustomProject,
    VoiceCustomName,
    InstructionCreate,
    InstructionEdit {
        id: String,
    },
    InstructionAskBgModel,
    DrawerSendSubagent {
        id: String,
        mode: String,
    },
    DrawerSendJob {
        id: String,
    },
    /// `/opencode-free-bypass` setup step 2: the ADB-over-TCP address to connect.
    BypassAdbAddress,
}

/// The three working principles (loop behaviour only — approvals are a
/// separate axis, see `harness_core::SessionApprovalPolicy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentMode {
    #[default]
    Default,
    Work,
    Plan,
}

impl AgentMode {
    pub fn label(self) -> &'static str {
        match self {
            AgentMode::Default => "Default",
            AgentMode::Work => "Work",
            AgentMode::Plan => "Plan",
        }
    }

    /// Tab order: Default -> Work -> Plan -> Default.
    pub fn cycle(self) -> Self {
        match self {
            AgentMode::Default => AgentMode::Work,
            AgentMode::Work => AgentMode::Plan,
            AgentMode::Plan => AgentMode::Default,
        }
    }
}

impl From<harness_core::WorkingMode> for AgentMode {
    fn from(mode: harness_core::WorkingMode) -> Self {
        match mode {
            harness_core::WorkingMode::Default => AgentMode::Default,
            harness_core::WorkingMode::Work => AgentMode::Work,
            harness_core::WorkingMode::Plan => AgentMode::Plan,
        }
    }
}

impl From<AgentMode> for harness_core::WorkingMode {
    fn from(mode: AgentMode) -> Self {
        match mode {
            AgentMode::Default => harness_core::WorkingMode::Default,
            AgentMode::Work => harness_core::WorkingMode::Work,
            AgentMode::Plan => harness_core::WorkingMode::Plan,
        }
    }
}

/// Payload backed by an inline placeholder token inside [`ComposerState::text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentKind {
    ImageDataUrl(String),
    PastedText(String),
}

/// A half-block thumbnail decoded from a pasted image.
///
/// Each cell carries the colour of the pixel above it and the pixel below it, so the renderer can
/// paint two image rows with one terminal row (`▀` with a foreground and background colour).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePreview {
    pub width: u16,
    pub height: u16,
    /// Row-major `(top, bottom)` colours, `width * height` entries.
    pub cells: Vec<(Color, Color)>,
}

impl ImagePreview {
    pub fn cell(&self, x: u16, y: u16) -> Option<(Color, Color)> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.cells
            .get(y as usize * self.width as usize + x as usize)
            .copied()
    }

    /// Average the stored cells covered by destination cell `(x, y)` of a `dest_w × dest_h`
    /// thumbnail.
    ///
    /// The preview is decoded once at its maximum size and painted at whatever width the composer
    /// has, so a narrow card downsamples instead of cropping the right-hand edge off the image.
    pub fn sampled_cell(&self, x: u16, y: u16, dest_w: u16, dest_h: u16) -> Option<(Color, Color)> {
        if dest_w == 0 || dest_h == 0 || x >= dest_w || y >= dest_h {
            return None;
        }
        if dest_w == self.width && dest_h == self.height {
            return self.cell(x, y);
        }
        let (src_w, src_h) = (self.width as u32, self.height as u32);
        let (dest_w, dest_h) = (dest_w as u32, dest_h as u32);
        let x0 = (x as u32 * src_w / dest_w).min(src_w.saturating_sub(1));
        let x1 = (((x as u32 + 1) * src_w / dest_w).max(x0 + 1)).min(src_w);
        let y0 = (y as u32 * src_h / dest_h).min(src_h.saturating_sub(1));
        let y1 = (((y as u32 + 1) * src_h / dest_h).max(y0 + 1)).min(src_h);

        let mut top_sum = (0u32, 0u32, 0u32);
        let mut bottom_sum = (0u32, 0u32, 0u32);
        let mut count = 0u32;
        for sy in y0..y1 {
            for sx in x0..x1 {
                let Some((top, bottom)) = self.cell(sx as u16, sy as u16) else {
                    continue;
                };
                let top = rgb_of(top);
                let bottom = rgb_of(bottom);
                top_sum = (top_sum.0 + top.0, top_sum.1 + top.1, top_sum.2 + top.2);
                bottom_sum = (
                    bottom_sum.0 + bottom.0,
                    bottom_sum.1 + bottom.1,
                    bottom_sum.2 + bottom.2,
                );
                count += 1;
            }
        }
        if count == 0 {
            return None;
        }
        let average = |sum: (u32, u32, u32)| {
            Color::Rgb(
                (sum.0 / count) as u8,
                (sum.1 / count) as u8,
                (sum.2 / count) as u8,
            )
        };
        Some((average(top_sum), average(bottom_sum)))
    }
}

/// Neutral dark used only when the active theme's canvas is not a truecolor value (e.g.
/// `Color::Reset` under `ThemeMode::Transparent`), where the terminal's real background is
/// unknowable from ratatui and the thumbnail average still needs a concrete RGB to blend over.
const NON_TRUECOLOR_FALLBACK_RGB: (u32, u32, u32) = (30, 30, 32);

fn rgb_of(color: Color) -> (u32, u32, u32) {
    match color {
        Color::Rgb(r, g, b) => (r as u32, g as u32, b as u32),
        // Resolve theme colors through the active palette instead of a fixed RGB.
        _ => match super::theme::palette().bg_canvas {
            Color::Rgb(r, g, b) => (r as u32, g as u32, b as u32),
            _ => NON_TRUECOLOR_FALLBACK_RGB,
        },
    }
}

/// An attached image or collapsed multi-line paste represented by a compact token
/// (`[image: WxH]` or `[pasted ~N lines]`) in the composer input box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerAttachment {
    pub token: String,
    pub kind: AttachmentKind,
    /// Decoded thumbnail for image attachments, so the composer can show the image itself.
    pub preview: Option<ImagePreview>,
}

/// Thumbnail size cap, in terminal cells. Cells are roughly twice as tall as they are wide, so
/// twelve rows cover twenty-four image rows. The preview is decoded at this size and downsampled
/// when the composer is narrower, which keeps small pasted screenshots legible and sharp.
const PREVIEW_MAX_COLS: u32 = 64;
const PREVIEW_MAX_ROWS: u32 = 12;
/// Never blow a tiny image up more than this, so a 16×16 icon stays an icon.
const PREVIEW_MAX_UPSCALE: f64 = 4.0;

/// Decode a pasted image into a half-block thumbnail for the composer.
///
/// A missing or unsupported image is not an error: the attachment still carries its data URL and
/// the `[Image N]` token, it just renders as a token instead of a preview.
fn decode_image_preview(data_url: &str) -> Option<ImagePreview> {
    use base64::Engine;

    let (_, payload) = data_url.split_once(',')?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()?;
    let decoded = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let (image_w, image_h) = decoded.dimensions();
    if image_w == 0 || image_h == 0 {
        return None;
    }

    let max_w = PREVIEW_MAX_COLS;
    let max_h = PREVIEW_MAX_ROWS * 2;
    let scale = (max_w as f64 / image_w as f64)
        .min(max_h as f64 / image_h as f64)
        .min(PREVIEW_MAX_UPSCALE);
    let width = ((image_w as f64 * scale).round() as u32).clamp(1, max_w);
    let height = ((image_h as f64 * scale).round() as u32).clamp(1, max_h);
    let mut thumb = image::imageops::resize(
        &decoded,
        width,
        height,
        image::imageops::FilterType::Lanczos3,
    );
    image::imageops::colorops::contrast_in_place(&mut thumb, 10.0);

    let rows = height.div_ceil(2) as u16;
    let mut cells = Vec::with_capacity(width as usize * rows as usize);
    for row in 0..rows {
        let top_y = row as u32 * 2;
        let bottom_y = (top_y + 1).min(height - 1);
        for x in 0..width {
            let top = blend_over_surface(thumb.get_pixel(x, top_y).0);
            let bottom = blend_over_surface(thumb.get_pixel(x, bottom_y).0);
            cells.push((top, bottom));
        }
    }

    Some(ImagePreview {
        width: width as u16,
        height: rows,
        cells,
    })
}

/// Composite one RGBA pixel over the composer surface, which is what the cell background will be.
fn blend_over_surface(pixel: [u8; 4]) -> Color {
    let (bg_r, bg_g, bg_b) = match bg_surface() {
        Color::Rgb(r, g, b) => (r as u32, g as u32, b as u32),
        _ => (30, 30, 32),
    };
    let alpha = pixel[3] as u32;
    let mix = |channel: u8, background: u32| {
        ((channel as u32 * alpha + background * (255 - alpha)) / 255) as u8
    };
    Color::Rgb(
        mix(pixel[0], bg_r),
        mix(pixel[1], bg_g),
        mix(pixel[2], bg_b),
    )
}

/// Result of taking the composer contents for submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmittedComposer {
    /// Text as shown in the composer / transcript card (keeps `[image: ...]` and `[pasted ~N lines]`).
    pub display_text: String,
    /// Full prompt sent to the model (`[pasted ~N lines]` expanded to full pasted text).
    pub expanded_text: String,
    /// Image data URLs to attach to the turn in order of appearance.
    pub image_data_urls: Vec<String>,
}

/// Multi-line text composer state with cursor & history navigation.
#[derive(Debug, Clone, Default)]
pub struct ComposerState {
    pub text: String,
    /// Byte index inside `text` (always on a char boundary).
    pub cursor: usize,
    pub attachments: Vec<ComposerAttachment>,
    pub prompt_history: Vec<String>,
    pub history_cursor: Option<usize>,
    pub draft_backup: String,
    pub draft_attachments_backup: Vec<ComposerAttachment>,
}

impl ComposerState {
    pub fn insert_char(&mut self, ch: char) {
        self.text.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
        self.history_cursor = None;
    }

    pub fn insert_str(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
        self.history_cursor = None;
    }

    /// Insert an inline image token `[image: WxH]` at the cursor and track its data URL.
    pub fn attach_image(&mut self, _width: usize, _height: usize, data_url: String) {
        let image_num = self.image_count() + 1;
        let base = format!("[Image {image_num}]");
        let token = self.unique_token(&base);
        self.insert_token_with_spacing(&token);
        let preview = decode_image_preview(&data_url);
        self.attachments.push(ComposerAttachment {
            token,
            kind: AttachmentKind::ImageDataUrl(data_url),
            preview,
        });
    }

    /// Drop one attachment by token: the close button on an image preview calls this.
    pub fn remove_attachment(&mut self, token: &str) {
        let Some(start) = self.text.find(token) else {
            self.attachments.retain(|att| att.token != token);
            return;
        };
        let mut end = start + token.len();
        // The token is inserted with surrounding spaces; take one with it so removing a chip does
        // not leave a double space behind.
        if end < self.text.len() && self.text.as_bytes().get(end) == Some(&b' ') {
            end += 1;
        } else if start > 0 && self.text.as_bytes().get(start - 1) == Some(&b' ') {
            // `start - 1` is ASCII whitespace, so it is a char boundary.
            self.text.remove(start - 1);
            end -= 1;
        }
        self.text.replace_range(start..end, "");
        self.cursor = if self.cursor >= end {
            self.cursor - (end - start)
        } else if self.cursor > start {
            start
        } else {
            self.cursor
        };
        self.attachments.retain(|att| att.token != token);
    }

    /// Paste text into the composer, collapsing multi-line or large copied blocks into
    /// `[pasted ~N lines]` while keeping short single-line pastes inline.
    pub fn paste_text(&mut self, raw: &str) {
        let cleaned = raw.replace("\r\n", "\n").replace('\r', "\n");
        let trimmed_nl = cleaned.trim_end_matches('\n');
        let newline_count = trimmed_nl.matches('\n').count();
        let is_block = newline_count >= 1 || cleaned.len() > 200;
        if !is_block {
            self.insert_str(&cleaned);
            return;
        }
        let line_count = (newline_count + 1).max(cleaned.len().div_ceil(100));
        let base = format!("[pasted ~{line_count} lines]");
        let token = self.unique_token(&base);
        self.insert_token_with_spacing(&token);
        self.attachments.push(ComposerAttachment {
            token,
            kind: AttachmentKind::PastedText(cleaned),
            preview: None,
        });
    }

    pub fn image_count(&self) -> usize {
        self.attachments
            .iter()
            .filter(|a| matches!(a.kind, AttachmentKind::ImageDataUrl(_)))
            .count()
    }

    fn unique_token(&self, base: &str) -> String {
        if !self.text.contains(base) && !self.attachments.iter().any(|a| a.token == base) {
            return base.to_string();
        }
        let stem = base.strip_suffix(']').unwrap_or(base);
        let mut n = 2usize;
        loop {
            let cand = format!("{stem} #{n}]");
            if !self.text.contains(&cand) && !self.attachments.iter().any(|a| a.token == cand) {
                return cand;
            }
            n += 1;
        }
    }

    fn insert_token_with_spacing(&mut self, token: &str) {
        let need_leading_space = self.cursor > 0
            && self.text[..self.cursor]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace());
        let need_trailing_space = self.cursor == self.text.len()
            || self.text[self.cursor..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace());
        let mut snippet = String::with_capacity(token.len() + 2);
        if need_leading_space {
            snippet.push(' ');
        }
        snippet.push_str(token);
        if need_trailing_space {
            snippet.push(' ');
        }
        self.insert_str(&snippet);
    }

    fn attachment_range_for_backspace(&self) -> Option<(usize, usize)> {
        if self.cursor == 0 {
            return None;
        }
        for att in &self.attachments {
            if let Some(start) = self.text.find(&att.token) {
                let end = start + att.token.len();
                if self.cursor > start && self.cursor <= end {
                    return Some((start, end));
                }
            }
        }
        None
    }

    fn attachment_range_for_delete(&self) -> Option<(usize, usize)> {
        for att in &self.attachments {
            if let Some(start) = self.text.find(&att.token) {
                let end = start + att.token.len();
                if self.cursor >= start && self.cursor < end {
                    return Some((start, end));
                }
            }
        }
        None
    }

    fn prune_missing_attachments(&mut self) {
        self.attachments
            .retain(|att| self.text.contains(&att.token));
    }

    /// Take and expand the composer for submission, clearing the input state.
    pub fn take_for_submit(&mut self) -> SubmittedComposer {
        let raw = std::mem::take(&mut self.text);
        let attachments = std::mem::take(&mut self.attachments);
        self.clear();

        let display_text = raw.trim().to_string();
        let mut spans: Vec<(usize, usize, &ComposerAttachment)> = attachments
            .iter()
            .filter_map(|att| raw.find(&att.token).map(|s| (s, s + att.token.len(), att)))
            .collect();
        spans.sort_by_key(|(s, _, _)| *s);

        let mut expanded = String::with_capacity(raw.len());
        let mut image_data_urls = Vec::new();
        let mut pos = 0usize;
        for (start, end, att) in spans {
            if start < pos {
                continue;
            }
            expanded.push_str(&raw[pos..start]);
            match &att.kind {
                AttachmentKind::PastedText(full) => {
                    expanded.push_str(full);
                }
                AttachmentKind::ImageDataUrl(url) => {
                    expanded.push_str(&raw[start..end]);
                    image_data_urls.push(url.clone());
                }
            }
            pos = end;
        }
        expanded.push_str(&raw[pos..]);

        SubmittedComposer {
            display_text,
            expanded_text: expanded.trim().to_string(),
            image_data_urls,
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        if let Some((start, end)) = self.attachment_range_for_backspace() {
            self.text.drain(start..end);
            self.cursor = start;
            self.history_cursor = None;
            self.prune_missing_attachments();
            return;
        }
        let prev = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        self.text.drain(prev..self.cursor);
        self.cursor = prev;
        self.history_cursor = None;
        self.prune_missing_attachments();
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        if let Some((start, end)) = self.attachment_range_for_delete() {
            self.text.drain(start..end);
            self.cursor = start;
            self.history_cursor = None;
            self.prune_missing_attachments();
            return;
        }
        let next = self.text[self.cursor..]
            .char_indices()
            .nth(1)
            .map(|(off, _)| self.cursor + off)
            .unwrap_or(self.text.len());
        self.text.drain(self.cursor..next);
        self.history_cursor = None;
        self.prune_missing_attachments();
    }

    pub fn delete_word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }
        if let Some((start, end)) = self.attachment_range_for_backspace() {
            self.text.drain(start..end);
            self.cursor = start;
            self.history_cursor = None;
            self.prune_missing_attachments();
            return;
        }
        let before = &self.text[..self.cursor];
        let trimmed_len = before.trim_end().len();
        let cut = before[..trimmed_len]
            .rfind(char::is_whitespace)
            .map(|i| i + 1)
            .unwrap_or(0);
        self.text.drain(cut..self.cursor);
        self.cursor = cut;
        self.history_cursor = None;
        self.prune_missing_attachments();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.attachments.clear();
        self.history_cursor = None;
    }

    pub fn set_text(&mut self, s: impl Into<String>) {
        self.text = s.into();
        self.cursor = self.text.len();
        self.prune_missing_attachments();
    }

    pub fn move_left(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.cursor = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(idx, _)| idx)
            .unwrap_or(0);
    }

    pub fn move_right(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        self.cursor = self.text[self.cursor..]
            .char_indices()
            .nth(1)
            .map(|(off, _)| self.cursor + off)
            .unwrap_or(self.text.len());
    }

    pub fn move_home(&mut self) {
        let line_start = self.text[..self.cursor]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        self.cursor = line_start;
    }

    pub fn move_end(&mut self) {
        let line_end = self.text[self.cursor..]
            .find('\n')
            .map(|off| self.cursor + off)
            .unwrap_or(self.text.len());
        self.cursor = line_end;
    }

    pub fn is_on_first_line(&self) -> bool {
        !self.text[..self.cursor].contains('\n')
    }

    pub fn is_on_last_line(&self) -> bool {
        !self.text[self.cursor..].contains('\n')
    }

    pub fn history_prev(&mut self) {
        if self.prompt_history.is_empty() {
            return;
        }
        match self.history_cursor {
            None => {
                self.draft_backup = self.text.clone();
                self.draft_attachments_backup = std::mem::take(&mut self.attachments);
                let idx = self.prompt_history.len() - 1;
                self.history_cursor = Some(idx);
                self.text = self.prompt_history[idx].clone();
                self.cursor = self.text.len();
            }
            Some(idx) if idx > 0 => {
                let next = idx - 1;
                self.history_cursor = Some(next);
                self.attachments.clear();
                self.text = self.prompt_history[next].clone();
                self.cursor = self.text.len();
            }
            _ => {}
        }
    }

    pub fn history_next(&mut self) {
        let Some(idx) = self.history_cursor else {
            return;
        };
        if idx + 1 < self.prompt_history.len() {
            let next = idx + 1;
            self.history_cursor = Some(next);
            self.attachments.clear();
            self.text = self.prompt_history[next].clone();
            self.cursor = self.text.len();
        } else {
            self.history_cursor = None;
            self.text = std::mem::take(&mut self.draft_backup);
            self.attachments = std::mem::take(&mut self.draft_attachments_backup);
            self.cursor = self.text.len();
        }
    }

    pub fn move_up_line(&mut self) -> bool {
        let before = &self.text[..self.cursor];
        let Some(cur_line_start) = before.rfind('\n').map(|i| i + 1) else {
            return false;
        };
        let col = before[cur_line_start..].chars().count();
        let prev_end = cur_line_start - 1;
        let prev_start = self.text[..prev_end]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let target_byte = self.text[prev_start..prev_end]
            .char_indices()
            .nth(col)
            .map(|(off, _)| prev_start + off)
            .unwrap_or(prev_end);
        self.cursor = target_byte;
        true
    }

    pub fn move_down_line(&mut self) -> bool {
        let Some(next_nl_off) = self.text[self.cursor..].find('\n') else {
            return false;
        };
        let cur_line_start = self.text[..self.cursor]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let col = self.text[cur_line_start..self.cursor].chars().count();
        let next_start = self.cursor + next_nl_off + 1;
        let next_end = self.text[next_start..]
            .find('\n')
            .map(|off| next_start + off)
            .unwrap_or(self.text.len());
        let target_byte = self.text[next_start..next_end]
            .char_indices()
            .nth(col)
            .map(|(off, _)| next_start + off)
            .unwrap_or(next_end);
        self.cursor = target_byte;
        true
    }
}

/// One tab shown in the top session bar.
#[derive(Debug, Clone)]
pub struct SessionTab {
    pub id: String,
    pub title: String,
}

/// Hit-test region for mouse clicks in the top bar.
#[derive(Debug, Clone)]
pub enum TabHitTarget {
    OverflowButton,
    Session(String),
    NewSession,
}

#[derive(Debug, Clone)]
pub struct TabHitBox {
    pub x_start: u16,
    pub x_end: u16,
    pub target: TabHitTarget,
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

/// Clickable control inside the composer card (currently the close button on an image preview).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerHitBox {
    pub y: u16,
    pub x_start: u16,
    pub x_end: u16,
    /// Token of the attachment this control removes.
    pub token: String,
}

/// Clickable span in the composer hint row (currently the subagent badge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintHitBox {
    pub y: u16,
    pub x_start: u16,
    pub x_end: u16,
    pub target: TranscriptClickTarget,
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

mod modals;

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;

/// Autocomplete popup when typing `/` at the start of the composer.
#[derive(Debug, Clone, Default)]
pub struct SlashPopupState {
    pub dismissed: bool,
    pub selected: usize,
    pub matches: Vec<CommandEntry>,
}

/// All UI & session loop state for the TUI.
/// A message parked by the `auto` setup gate, plus what is still missing before it can send.
#[derive(Debug, Clone, Default)]
pub struct DecisionGate {
    /// What the user submitted, restored verbatim on cancel.
    pub query: String,
    /// Attached images submitted with it.
    pub images: Vec<String>,
    /// No explicit decision model configured.
    pub needs_model: bool,
    /// No active priority instruction to enforce.
    pub needs_instructions: bool,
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
    #[cfg_attr(not(test), allow(dead_code))]
    pub todo_diff: TodoDiffState,
}

/// Diff tracker comparing successive `TodoSnapshot` values for one session.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Default)]
pub struct TodoDiffState {
    pub session_id: String,
    pub last_snapshot: Option<harness_core::tools::todo::TodoSnapshot>,
    /// IDs added or modified (status or text changed) in the most recent update.
    pub changed_ids: HashSet<u64>,
    /// Previous status for items whose status changed in the most recent update.
    pub previous_statuses: HashMap<u64, harness_core::tools::todo::TodoStatus>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl TodoDiffState {
    /// Fold the latest snapshot for `session_id` into the diff state.
    pub fn update(
        &mut self,
        session_id: &str,
        snapshot: Option<&harness_core::tools::todo::TodoSnapshot>,
    ) {
        if self.session_id != session_id {
            self.session_id = session_id.to_string();
            self.last_snapshot = snapshot.cloned();
            self.changed_ids.clear();
            self.previous_statuses.clear();
            return;
        }
        let Some(curr) = snapshot else {
            self.last_snapshot = None;
            self.changed_ids.clear();
            self.previous_statuses.clear();
            return;
        };
        if self.last_snapshot.as_ref() == Some(curr) {
            return;
        }
        let mut next_changed = HashSet::new();
        let mut next_prev_statuses = HashMap::new();
        let prev_by_id: HashMap<u64, &harness_core::tools::todo::TodoItem> = self
            .last_snapshot
            .as_ref()
            .map(|prev| prev.items.iter().map(|it| (it.id, it)).collect())
            .unwrap_or_default();
        for item in &curr.items {
            match prev_by_id.get(&item.id) {
                None => {
                    next_changed.insert(item.id);
                }
                Some(prev) => {
                    let status_changed = prev.status != item.status;
                    let text_changed = prev.text != item.text;
                    if status_changed || text_changed {
                        next_changed.insert(item.id);
                        if status_changed {
                            next_prev_statuses.insert(item.id, prev.status);
                        }
                    }
                }
            }
        }
        self.changed_ids = next_changed;
        self.previous_statuses = next_prev_statuses;
        self.last_snapshot = Some(curr.clone());
    }
}

/// How long a changed digit takes to roll to its new value.
const DIFF_ROLL_MS: f64 = 640.0;

/// FNV-1a offset basis shared by the render-cache fingerprints below.
pub(crate) const FNV_SEED: u64 = 0xcbf2_9ce4_8422_2325;

/// Mix one word into an FNV-style fingerprint hash (shared by the settled
/// diff counter here and the active-item cache in `render::cards`).
pub(crate) fn fnv_mix(h: &mut u64, v: u64) {
    *h ^= v.wrapping_add(0x9e37_79b9_7f4a_7c15);
    *h = h.wrapping_mul(0x100_0000_01b3);
}

/// Mix a string's bytes (plus a separator word) into a fingerprint hash.
pub(crate) fn fnv_str(h: &mut u64, s: &str) {
    for b in s.as_bytes() {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x100_0000_01b3);
    }
    fnv_mix(h, 0xff);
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
fn roll_number(from: usize, to: usize, progress: f32, direction: i8) -> String {
    let start = from.to_string();
    let target = to.to_string();
    let width = start.len().max(target.len());
    let t = progress.clamp(0.0, 1.0);
    let left = format!("{start:>width$}");
    let right = format!("{target:>width$}");
    let mut out = String::with_capacity(width);
    for (a, b) in left.chars().zip(right.chars()) {
        if a == b {
            out.push(b);
            continue;
        }
        let (Some(a_digit), Some(b_digit)) = (a.to_digit(10), b.to_digit(10)) else {
            // The number got longer: the new leading digit rides in with the carry.
            out.push(if t > 0.0 { b } else { a });
            continue;
        };
        let (distance, step_dir) = if direction < 0 {
            ((a_digit + 10 - b_digit) % 10, -1i32)
        } else {
            ((b_digit + 10 - a_digit) % 10, 1i32)
        };
        if distance == 0 {
            out.push(b);
            continue;
        }
        let step = ((t * distance as f32).floor() as i32).min(distance as i32);
        let digit = (a_digit as i32 + step_dir * step).rem_euclid(10) as u32;
        out.push(char::from_digit(digit, 10).unwrap_or(b));
    }
    out
}

#[cfg(test)]
mod roll_tests {
    use super::roll_number;
    use super::McpListEntry;
    use super::SkillListEntry;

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
