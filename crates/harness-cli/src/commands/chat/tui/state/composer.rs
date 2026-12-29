//! state::composer — Composer slice: text buffer, attachments/image previews, hit boxes, and the slash popup.
//!
//! Moved verbatim from `state.rs`; re-exported by the `state` facade.

use ratatui::style::Color;

use super::super::super::commands::CommandEntry;

use super::super::theme::bg_surface;
use super::transcript::TranscriptClickTarget;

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
        _ => match super::super::theme::palette().bg_canvas {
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
pub(crate) const PREVIEW_MAX_COLS: u32 = 64;

pub(crate) const PREVIEW_MAX_ROWS: u32 = 12;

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

/// Autocomplete popup when typing `/` at the start of the composer.
#[derive(Debug, Clone, Default)]
pub struct SlashPopupState {
    pub dismissed: bool,
    pub selected: usize,
    pub matches: Vec<CommandEntry>,
}
