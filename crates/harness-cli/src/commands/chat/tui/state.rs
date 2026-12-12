//! State structures for the full-screen OpenCode-style TUI.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use harness_core::{
    ApprovalDecision, ApprovalRequest, HarnessError, InterruptHandle, ReasoningEffort,
    SessionRecord, TurnOutcome,
};
use ratatui::style::Color;
use ratatui::text::Line;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::super::commands::CommandEntry;
use super::super::helpers::IdleMemoryPass;
use super::super::render::{TurnProcessItem, TurnRecord};
use super::super::turn::InterruptNotice;
use super::super::ui::ChatUi;
use super::super::ChatAgent;
use super::actions::orchestrator::Phase;
use crate::commands::clarify::{ClarifyRequest, ClarifyResponse};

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
    /// A named worker's model (`/worker <name>`).
    Worker(String),
    /// Main model inside the `/orchestrator` editor.
    OrchestratorMain,
    /// Subagent entry inside the `/orchestrator` editor (`None` = append new, `Some(i)` = replace).
    OrchestratorSubagent(Option<usize>),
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
    #[allow(dead_code)]
    TaskList {
        tasks: Vec<(String, String)>,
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

fn rgb_of(color: Color) -> (u32, u32, u32) {
    match color {
        Color::Rgb(r, g, b) => (r as u32, g as u32, b as u32),
        _ => (30, 30, 32),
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
#[derive(Debug, Clone)]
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
    #[allow(dead_code)]
    OpenSubagent(String),
    OpenCredentialPriority(String),
    /// Copy a fenced code block; the payload is the raw code text.
    CopyCodeBlock(String),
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
    pub expanded_thinking: HashSet<(usize, usize)>,
    pub expanded_tools: HashSet<(usize, usize)>,
    pub expanded_turns: HashSet<usize>,
    pub collapsed_turns: HashSet<usize>,
    pub lines: Vec<Line<'static>>,
    pub hit_targets: Vec<(usize, TranscriptClickTarget)>,
    /// Line index where each cached turn's rendering starts, one per turn in `turns_len`
    /// order. Lets a single turn's update (a subagent's elapsed-seconds text) invalidate
    /// only that turn onward instead of rebuilding the whole transcript.
    pub turn_starts: Vec<usize>,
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
}

/// Cached rendered markdown lines for active streaming reply text.
#[derive(Debug, Default, Clone)]
pub struct LiveContentCache {
    pub content: String,
    pub card_inner_w: usize,
    pub lines: Vec<Line<'static>>,
    /// Code-block regions of the cached render, so copy hit boxes survive cache hits.
    pub code_regions: Vec<crate::commands::chat::tui::markdown::CodeBlockRegion>,
}

/// Cached rendered markdown lines for active live reasoning.
#[derive(Debug, Default, Clone)]
pub struct LiveReasoningCache {
    pub reasoning: String,
    pub card_inner_w: usize,
    pub lines: Vec<Line<'static>>,
}

/// A deferred interactive prompt (approval, clarify, or sudo) belonging to a session that is
/// either parked in the background or waiting behind another open modal.
pub enum PendingModal {
    Approval {
        req: ApprovalRequest,
        resp_tx: oneshot::Sender<ApprovalDecision>,
    },
    Clarify {
        req: ClarifyRequest,
        resp_tx: oneshot::Sender<ClarifyResponse>,
    },
    Sudo {
        prompt: String,
        resp_tx: oneshot::Sender<Option<String>>,
    },
}

impl PendingModal {
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Approval { resp_tx, .. } => resp_tx.is_closed(),
            Self::Clarify { resp_tx, .. } => resp_tx.is_closed(),
            Self::Sudo { resp_tx, .. } => resp_tx.is_closed(),
        }
    }

    pub fn into_active_modal(self) -> ActiveModal {
        match self {
            Self::Approval { req, resp_tx } => ActiveModal::Approval {
                req,
                resp_tx,
                selected: 0,
                diff_scroll: 0,
                editing_input: false,
                input: String::new(),
                asking: false,
                reply: None,
                reply_scroll: 0,
                error: None,
            },
            Self::Clarify { req, resp_tx } => ActiveModal::Clarify {
                req,
                resp_tx,
                question_idx: 0,
                answers: Vec::new(),
                selected: 0,
                custom: String::new(),
                editing_custom: false,
                scroll: 0,
                follow_selection: true,
            },
            Self::Sudo { prompt, resp_tx } => ActiveModal::Sudo {
                prompt,
                resp_tx,
                input: String::new(),
            },
        }
    }
}

/// Parked state for a session that is not currently displayed (and may still be running a turn).
pub struct BackgroundSession {
    pub session_id: String,
    pub agent: Arc<tokio::sync::Mutex<ChatAgent>>,
    pub ui: Arc<ChatUi>,
    pub in_flight_tools: Arc<Mutex<Vec<TurnProcessItem>>>,
    pub interruptions: Arc<Mutex<Vec<InterruptNotice>>>,
    pub steer_handle: Arc<Mutex<VecDeque<String>>>,
    pub interrupt_handle: Arc<InterruptHandle>,
    pub compacting: Arc<AtomicBool>,
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub mode: AgentMode,
    pub turns: Vec<TurnRecord>,
    pub turn_meta: Vec<TurnMeta>,
    pub settled_cache: SettledTranscriptCache,
    pub system_notices: Vec<SystemNotice>,
    pub expanded_thinking: HashSet<(usize, usize)>,
    pub expanded_tools: HashSet<(usize, usize)>,
    pub expanded_turns: HashSet<usize>,
    pub collapsed_turns: HashSet<usize>,
    pub expanded_live_thinking: HashSet<usize>,
    pub expanded_live_tools: HashSet<usize>,
    pub live_thinking_view: LiveThinkingView,
    pub process_expanded: bool,
    pub scroll_from_bottom: usize,
    pub scroll_anchor_top: Option<usize>,
    pub queue: VecDeque<String>,
    pub current_cancel: CancellationToken,
    pub active_turn: Option<tokio::task::JoinHandle<Result<TurnOutcome, HarnessError>>>,
    pub active_goal: Option<harness_core::GoalRunState>,
    /// Armed Work run for this parked session, if any.
    pub active_work: Option<harness_core::WorkRunState>,
    /// When a Sleeping Work run wakes once this session is reselected.
    pub work_wake_at: Option<std::time::Instant>,
    pub current_query: String,
    pub turn_start: std::time::Instant,
    pub idle_pass: IdleMemoryPass,
    pub pending_images: Arc<Mutex<Vec<String>>>,
    pub pending_job_turn: Option<(String, std::time::Instant)>,
    pub memory_project_filter: Option<String>,
    pub feature_toggles: (bool, bool, bool, bool),
    pub compacted_added: usize,
    pub compacted_deleted: usize,
    pub session_max_added: usize,
    pub session_max_deleted: usize,
    pub pending_modals: VecDeque<PendingModal>,
    pub has_unread_done: bool,
    pub active_orchestrator: Option<String>,
}

/// A transient notice in the TUI transcript (compaction reports, queue notices, goal updates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemNotice {
    pub text: String,
    pub created_at: std::time::Instant,
}

impl SystemNotice {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            created_at: std::time::Instant::now(),
        }
    }

    pub fn is_stale(&self, now: std::time::Instant, queue_empty: bool, turn_active: bool) -> bool {
        if super::actions::is_transient_queue_notice(&self.text) {
            queue_empty && !turn_active
        } else {
            now.duration_since(self.created_at).as_secs() >= 5
        }
    }
}

impl From<String> for SystemNotice {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for SystemNotice {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl std::ops::Deref for SystemNotice {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        &self.text
    }
}

impl BackgroundSession {
    pub fn has_pending_popup(&self) -> bool {
        self.pending_modals.iter().any(|m| !m.is_closed())
    }

    pub fn prune_stale_notices(&mut self) {
        let now = std::time::Instant::now();
        let queue_empty = self.queue.is_empty();
        let turn_active = self.active_turn.is_some();
        self.system_notices
            .retain(|n| !n.is_stale(now, queue_empty, turn_active));
        if self.system_notices.len() > 20 {
            let excess = self.system_notices.len() - 20;
            self.system_notices.drain(..excess);
        }
    }
}

/// Per-turn metadata stored alongside `TurnRecord` for rendering OpenCode-style footers
/// (`Build · Model · 2.2s · 5.6 tok/s`).
#[derive(Debug, Clone)]
pub struct TurnMeta {
    pub mode: String,
    pub model: String,
    pub output_tokens: Option<u32>,
}

/// Actions offered inside the `ctrl+p` Command Palette.
#[derive(Debug, Clone)]
pub struct PaletteItem {
    pub title: String,
    pub shortcut: String,
    pub category: String,
    pub action: PaletteAction,
}

#[derive(Debug, Clone)]
pub enum PaletteAction {
    NewSession,
    SwitchSession,
    SwitchModel,
    CycleAgentMode,
    SelectThinking,
    ToggleProcessDetails,
    ToggleTodoPanel,
    CompactContext,
    ShowDiff,
    ShowUsage,
    ShowBackgroundJobs,
    ShowHelp,
    SlashCommand(String),
    Quit,
}

/// Synthetic provider id used in `/model` when at least one orchestrator preset exists.
pub const ORCHESTRATORS_PROVIDER_ID: &str = "__orchestrators__";

/// In-progress orchestrator builder state preserved while jumping into Provider/Model pickers.
#[derive(Debug, Clone)]
pub struct OrchestratorDraftState {
    pub name: String,
    pub config: harness_core::OrchestratorConfig,
    pub selected: usize,
    pub return_to_list: bool,
}

/// How often each model has run, read from `usage.db`: the main model's own turns and the subagent
/// pool's child runs, keyed by lowercased provider and exact model.
///
/// Kept as a snapshot on the TUI state (the render loop cannot await a query) and refilled whenever
/// the preset editor is opened.
#[derive(Debug, Clone, Default)]
pub struct ModelRunCounts {
    pub chat: std::collections::HashMap<(String, String), u64>,
    pub delegate: std::collections::HashMap<(String, String), u64>,
}

impl ModelRunCounts {
    /// Turns this model answered itself, in every session.
    pub fn chat_turns(&self, provider: &str, model: &str) -> u64 {
        self.chat
            .get(&(provider.to_lowercase(), model.to_string()))
            .copied()
            .unwrap_or(0)
    }

    /// Child runs dispatched to this model.
    pub fn delegate_runs(&self, provider: &str, model: &str) -> u64 {
        self.delegate
            .get(&(provider.to_lowercase(), model.to_string()))
            .copied()
            .unwrap_or(0)
    }
}

/// Provider entry shown in the first step of `/models` / `/model`.
#[derive(Debug, Clone)]
pub struct ProviderPickerItem {
    pub id: String,
    pub display_name: String,
    pub tag: String,
    pub is_current: bool,
}

/// Data a picker modal asked for on a background task and is waiting to receive.
///
/// The modals open instantly with whatever is cached and the event loop fills them in when one of
/// these lands, so `/model` never stalls the loop on a credential file read or a `/models` HTTP
/// call.
#[derive(Debug, Clone)]
pub enum PickerLoad {
    Providers(Vec<ProviderPickerItem>),
    Models {
        provider: String,
        items: Vec<ModelPickerItem>,
    },
}

/// Model entry shown in the Model Picker modal.
#[derive(Debug, Clone)]
pub struct ModelPickerItem {
    pub provider: String,
    pub model: String,
    pub display_name: String,
    pub is_current: bool,
}

/// Number of choices in the approval popup; bounds `selected` for arrow-key wrapping.
pub(crate) const APPROVAL_CHOICE_COUNT: usize = 5;
/// `[q] Ask a question` — Enter runs the in-popup approval Q&A model.
pub(crate) const APPROVAL_ASK_INDEX: usize = 3;
/// `[s] Suggest an alternative` — Enter denies the call and feeds the suggestion back to the model.
pub(crate) const APPROVAL_SUGGEST_INDEX: usize = 4;

/// Which route the approval popup's text input serves. Derived from the selected choice index,
/// which survives `editing_input`, so the modal needs no extra field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalInputMode {
    Ask,
    Suggest,
}

impl ApprovalInputMode {
    pub(crate) fn from_selected(selected: usize) -> Self {
        if selected == APPROVAL_SUGGEST_INDEX {
            Self::Suggest
        } else {
            Self::Ask
        }
    }
}

/// Modal overlay currently owning keyboard input.
pub enum ActiveModal {
    None,
    CommandPalette {
        query: String,
        selected: usize,
    },
    SessionPicker {
        query: String,
        sessions: Vec<SessionRecord>,
        selected: usize,
    },
    ProviderPicker {
        target: ModelTarget,
        query: String,
        items: Vec<ProviderPickerItem>,
        selected: usize,
    },
    ModelPicker {
        target: ModelTarget,
        provider: String,
        provider_display: String,
        query: String,
        items: Vec<ModelPickerItem>,
        selected: usize,
    },
    SelectModal {
        title: String,
        items: Vec<String>,
        selected: usize,
        action: SelectAction,
    },
    InputModal {
        title: String,
        prompt: String,
        value: String,
        secret: bool,
        action: InputAction,
    },
    TextModal {
        title: String,
        lines: Vec<String>,
        scroll: usize,
    },
    ThinkingPicker {
        current: Option<ReasoningEffort>,
        selected: usize,
    },
    OrchestratorEditor {
        name: String,
        draft: harness_core::OrchestratorConfig,
        selected: usize,
        return_to_list: bool,
    },
    Approval {
        req: ApprovalRequest,
        resp_tx: oneshot::Sender<ApprovalDecision>,
        selected: usize,
        diff_scroll: usize,
        editing_input: bool,
        input: String,
        asking: bool,
        reply: Option<String>,
        reply_scroll: usize,
        error: Option<String>,
    },
    Clarify {
        req: ClarifyRequest,
        resp_tx: oneshot::Sender<ClarifyResponse>,
        question_idx: usize,
        answers: Vec<crate::commands::clarify::ClarifyAnswer>,
        selected: usize,
        custom: String,
        editing_custom: bool,
        scroll: usize,
        follow_selection: bool,
    },
    Sudo {
        prompt: String,
        resp_tx: oneshot::Sender<Option<String>>,
        input: String,
    },
    Help {
        scroll: usize,
    },
    SubagentsModal {
        items: Vec<SubagentUiEntry>,
        selected: usize,
        active_only: bool,
    },
    SubagentInspector {
        items: Vec<SubagentUiEntry>,
        current_idx: usize,
        scroll: usize,
    },
    /// The `/mcp` popup: one row per configured server, space cycles its enablement.
    McpList {
        entries: Vec<McpListEntry>,
        selected: usize,
    },
    /// The `/skills` popup: one row per installed skill, space cycles its pinning.
    SkillsList {
        entries: Vec<SkillListEntry>,
        selected: usize,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubagentUiEntry {
    pub id: String,
    pub agent: String,
    pub title: String,
    pub status: String,
    pub activity: String,
    pub elapsed_secs: u64,
    pub turns: Vec<TurnRecord>,
    pub log_tail: Vec<String>,
}

/// One MCP server as the `/mcp` list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct McpListEntry {
    pub name: String,
    /// The config default (`mcp.servers[].enabled`).
    pub global: bool,
    /// Turned on for this session only.
    pub session: bool,
}

impl McpListEntry {
    /// The label shown after the name, exactly as the three states read.
    pub fn status_label(&self) -> &'static str {
        if self.session {
            "enabled for this session"
        } else if self.global {
            "enabled globally"
        } else {
            "disabled"
        }
    }

    /// Space cycles disabled -> session -> global -> disabled, so one key reaches every state.
    pub fn cycle(&mut self) {
        if self.session {
            self.session = false;
            self.global = true;
        } else if self.global {
            self.global = false;
        } else {
            self.session = true;
        }
    }
}

/// One installed skill in the `/skills` popup. A skill is either pinned globally (config), pinned
/// for this session (store), or not pinned — the same three states, reached the same way.
#[derive(Clone, Debug, PartialEq)]
pub struct SkillListEntry {
    pub name: String,
    pub global: bool,
    pub session: bool,
}

impl SkillListEntry {
    pub fn status_label(&self) -> &'static str {
        if self.session {
            "pinned for this session"
        } else if self.global {
            "pinned globally"
        } else {
            "not pinned"
        }
    }

    /// Space cycles not pinned -> session -> global -> not pinned.
    pub fn cycle(&mut self) {
        if self.session {
            self.session = false;
            self.global = true;
        } else if self.global {
            self.global = false;
        } else {
            self.session = true;
        }
    }
}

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
pub struct TuiState {
    pub turns: Vec<TurnRecord>,
    pub turn_meta: Vec<TurnMeta>,
    pub system_notices: Vec<SystemNotice>,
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
    pub mode: AgentMode,
    pub composer: ComposerState,
    pub tabs: Vec<SessionTab>,
    pub total_sessions_count: usize,
    pub hit_boxes: Vec<TabHitBox>,
    pub transcript_hit_boxes: Vec<TranscriptHitBox>,
    /// Close buttons on composer image previews, rebuilt each draw.
    pub composer_hit_boxes: Vec<ComposerHitBox>,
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
    pub slash_popup: SlashPopupState,
    pub queue: VecDeque<String>,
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
    pub pending_images: Arc<Mutex<Vec<String>>>,
    pub history_path: Option<std::path::PathBuf>,
    pub ctrl_c_armed: Option<std::time::Instant>,
    /// First Esc while a turn runs; a second one within two seconds interrupts it.
    pub esc_armed: Option<std::time::Instant>,
    pub spinner_tick: usize,
    pub cwd_label: String,
    pub session_pinned_skills: Vec<String>,
    pub version: String,
    pub update_notice: Option<String>,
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
    /// In-progress orchestrator editor draft while picking a provider/model.
    pub orchestrator_draft: Option<OrchestratorDraftState>,
    /// Counts for the preset editor, refreshed when the editor opens.
    pub model_runs: ModelRunCounts,
    /// Name of the active orchestrator preset in this session, if any.
    pub active_orchestrator: Option<String>,
    /// Which half of that preset holds the conversation right now: the planner until an
    /// `implement` hand-off moves control to the executor, and back again on `hand_back`.
    pub phase: Phase,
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
}

/// How long a changed digit takes to roll to its new value.
const DIFF_ROLL_MS: f64 = 640.0;

impl TuiState {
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
        fn mix(h: &mut u64, v: u64) {
            *h ^= v.wrapping_add(0x9e37_79b9_7f4a_7c15);
            *h = h.wrapping_mul(0x100_0000_01b3);
        }
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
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

    pub fn prune_stale_notices(&mut self) {
        let now = std::time::Instant::now();
        let queue_empty = self.queue.is_empty();
        let turn_active = self.active_turn.is_some();
        self.system_notices
            .retain(|n| !n.is_stale(now, queue_empty, turn_active));
        if self.system_notices.len() > 20 {
            let excess = self.system_notices.len() - 20;
            self.system_notices.drain(..excess);
        }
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
