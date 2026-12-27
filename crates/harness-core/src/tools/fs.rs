use async_trait::async_trait;
use base64::Engine;
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use super::sandbox::Sandbox;
use crate::approval::{unified_diff, ToolPreview};
use crate::error::HarnessError;
use crate::traits::Tool;
use crate::types::ToolResult;

/// Session-scoped cache of read file contents to enforce read-before-write safety.
static FS_WALK_SEMAPHORE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// The cache only ever answers "was this path read this session", so it stores paths, not
/// contents. Storing every file's full text retained a whole session's reads in memory
/// forever — the stored content was never read back by the check.
#[derive(Debug, Clone, Default)]
pub struct ReadCache {
    cached: Arc<RwLock<HashSet<PathBuf>>>,
}

impl ReadCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn record_read(&self, path: &Path, _content: &str) {
        let mut map = self.cached.write().await;
        map.insert(path.to_path_buf());
    }

    pub async fn verify_and_update(
        &self,
        path: &Path,
        _current_content: &str,
        _new_content: &str,
    ) -> Result<(), String> {
        let mut map = self.cached.write().await;
        if !map.contains(path) {
            return Err(format!(
                "Stale write refused for '{}': file was not read in this session prior to write or patch. Call read_file on this path first.",
                path.display()
            ));
        }
        map.insert(path.to_path_buf());
        Ok(())
    }

    /// Updates the session cache after a successful patch.
    pub async fn verify_and_update_patch(
        &self,
        path: &Path,
        _current_content: &str,
        _new_content: &str,
    ) -> Result<(), String> {
        let mut map = self.cached.write().await;
        map.insert(path.to_path_buf());
        Ok(())
    }

    pub async fn record_new_file(&self, path: &Path, _content: &str) {
        let mut map = self.cached.write().await;
        map.insert(path.to_path_buf());
    }
}

/// Files above this size are refused rather than loaded whole: `read_to_string` would
/// allocate the entire file (a 2 GB log or core dump in the workspace OOM-kills the
/// harness) even though `max_chars` keeps only a slice for the answer. The same refusal
/// shape as `view_image`'s cap; the terminal tool can still inspect slices of the file.
const MAX_READ_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Resolves a user-supplied path relative to `workspace_root` and refuses anything outside it.
///
/// Kept as a free function because the GUI and the shell tool resolve paths outside any tool
/// struct; the policy itself lives in [`Sandbox`].
pub fn resolve_path(workspace_root: &Path, user_path: &str) -> Result<PathBuf, String> {
    Sandbox::workspace(workspace_root.to_path_buf()).resolve(user_path)
}

/// Look for an exact unique match of `old_str` in `content` ignoring trailing whitespace on each line.
/// Returns byte range `(start, end)` in `content` if and only if exactly one match is found.
fn find_unique_line_trimmed_match(content: &str, old_str: &str) -> Option<(usize, usize)> {
    let old_lines: Vec<&str> = old_str.lines().map(str::trim_end).collect();
    if old_lines.is_empty() {
        return None;
    }

    let mut matches = Vec::new();
    let mut content_lines: Vec<(usize, usize, &str)> = Vec::new();
    let mut offset = 0;
    for line in content.split('\n') {
        let start = offset;
        let end = offset + line.len();
        let trimmed = line.trim_end_matches('\r').trim_end();
        content_lines.push((start, end, trimmed));
        offset = end + 1;
    }

    if content_lines.len() < old_lines.len() {
        return None;
    }

    for i in 0..=content_lines.len() - old_lines.len() {
        let mut matched = true;
        for j in 0..old_lines.len() {
            if content_lines[i + j].2 != old_lines[j] {
                matched = false;
                break;
            }
        }
        if matched {
            let byte_start = content_lines[i].0;
            let mut byte_end = content_lines[i + old_lines.len() - 1].1;
            if old_str.ends_with('\n') {
                if byte_end < content.len() && content.as_bytes()[byte_end] == b'\n' {
                    byte_end += 1;
                } else if byte_end + 1 < content.len()
                    && content.as_bytes()[byte_end] == b'\r'
                    && content.as_bytes()[byte_end + 1] == b'\n'
                {
                    byte_end += 2;
                }
            }
            matches.push((byte_start, byte_end));
        }
    }

    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

/// The first `max_chars` bytes of `s`, never splitting a UTF-8 character.
///
/// `String::truncate` panics when `max_chars` lands in the middle of a multi-byte character,
/// so it must never be used to bound model-facing output: one CJK or emoji file would turn a
/// routine read into a panic. This walks back to the nearest char boundary instead.
pub fn char_safe_cut(s: &str, max_chars: usize) -> &str {
    if s.len() <= max_chars {
        return s;
    }
    let mut end = max_chars;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The head and tail of `s` within `max_chars` bytes, with `marker` standing in for the middle.
///
/// A plain head cut keeps the beginning of a tool result and throws away the end, which is often
/// the part that matters: an error's last line, a test run's summary, a diff's closing hunk. This
/// keeps both ends and drops the middle, which is where the repetitive bulk usually sits. Returns
/// the input unchanged when it already fits, and never splits a UTF-8 character at either cut.
pub fn clip_middle(s: &str, max_chars: usize, marker: &str) -> String {
    if s.len() <= max_chars {
        return s.to_string();
    }
    let budget = max_chars.saturating_sub(marker.len());
    let head_budget = budget / 2;
    let head = char_safe_cut(s, head_budget);
    let mut tail_start = s.len().saturating_sub(budget - head.len());
    while tail_start < s.len() && !s.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!("{head}{marker}{}", &s[tail_start..])
}

/// Opt-in extra reach for every filesystem tool: `paths.extra_roots`.
///
/// The default is the workspace and nothing else. An operator who wants `/tmp` (or a scratch
/// volume) to be reachable says so in config; a model cannot widen this by asking nicely.
macro_rules! sandboxed_tool {
    ($tool:ty) => {
        impl $tool {
            pub fn with_extra_roots(mut self, extra_roots: Vec<PathBuf>) -> Self {
                self.extra_roots = extra_roots;
                self
            }

            fn sandbox(&self) -> Sandbox {
                Sandbox::with_extra_roots(self.workspace_root.clone(), self.extra_roots.clone())
            }
        }
    };
}

pub struct ReadFileTool {
    workspace_root: PathBuf,
    /// Additional roots the operator allowed (`paths.extra_roots`).
    extra_roots: Vec<PathBuf>,
    max_chars: usize,
    read_cache: ReadCache,
}

impl ReadFileTool {
    pub fn new(workspace_root: PathBuf, max_chars: usize, read_cache: ReadCache) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
            max_chars,
            read_cache,
        }
    }
}

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read a text file with line numbers and optional pagination. Required before patching or overwriting existing files."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the file to read" },
                "offset": { "type": "integer", "description": "1-indexed starting line number", "default": 1 },
                "limit": { "type": "integer", "description": "Maximum number of lines to read" }
            },
            "required": ["path"]
        })
    }

    fn is_mutating(&self) -> bool {
        false
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let path_str = match args.get("path").and_then(|p| p.as_str()) {
            Some(p) => p,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'path'",
                ))
            }
        };

        let resolved = match self.sandbox().resolve(path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult::error(call_id, e)),
        };

        if !resolved.exists() {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "File not found: '{}' (relative to workspace root '{}')",
                    path_str,
                    self.workspace_root.display()
                ),
            ));
        }

        // An image is bytes, not lines. Saying so here points the model at `view_image` instead
        // of leaving it with a UTF-8 decode error — or, worse, a terminal preview it mistakes
        // for having seen the image.
        if let Some(mime) = image_mime_for_extension(&resolved) {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "'{}' is an image ({mime}), not text. Call view_image with this path to see its pixels.",
                    resolved.display()
                ),
            ));
        }

        // Refuse (do not load) a file past the size cap: reading it whole would allocate
        // the full bytes for an answer that `max_chars` clips to a slice regardless.
        match tokio::fs::metadata(&resolved).await {
            Ok(meta) if meta.len() > MAX_READ_FILE_BYTES => {
                return Ok(ToolResult::error(
                    call_id,
                    format!(
                        "File '{}' is too large to read whole ({} bytes; limit is {} bytes). Inspect a slice with the terminal tool (head/tail/sed -n) instead.",
                        path_str,
                        meta.len(),
                        MAX_READ_FILE_BYTES
                    ),
                ));
            }
            Ok(_) => {}
            Err(e) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Failed to read file: {}", e),
                ))
            }
        }

        let content = match tokio::fs::read_to_string(&resolved).await {
            Ok(c) => c,
            Err(e) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Failed to read file: {}", e),
                ))
            }
        };

        // Cache content for read-before-write verification
        self.read_cache.record_read(&resolved, &content).await;

        let offset = args.get("offset").and_then(|o| o.as_u64()).unwrap_or(1) as usize;
        let limit = args
            .get("limit")
            .and_then(|l| l.as_u64())
            .map(|l| l as usize);

        let lines: Vec<&str> = content.lines().collect();
        let start = if offset > 0 { offset - 1 } else { 0 };

        let selected_lines = if start >= lines.len() {
            Vec::new()
        } else {
            let slice = &lines[start..];
            match limit {
                Some(lim) => slice.iter().take(lim).copied().collect(),
                None => slice.to_vec(),
            }
        };

        let total = selected_lines.len();
        let mut output = String::new();
        let mut shown = 0usize;
        // Whether the tail of the last emitted *line* was cut (as opposed to whole lines being
        // omitted). Both are reported, because a cut line cannot be recovered by an offset.
        let mut cut_line_tail = false;

        for (idx, line) in selected_lines.iter().enumerate() {
            let rendered = format!("{}|{}\n", start + idx + 1, line);
            if shown == 0 && rendered.len() > self.max_chars {
                // One line longer than the whole budget: cut it rather than return nothing,
                // which is the worse failure. `char_safe_cut` keeps the cut on a UTF-8
                // boundary — `String::truncate` panics on a mid-character boundary, so a
                // CJK/emoji file used to crash the tool instead of truncating.
                output.push_str(char_safe_cut(&rendered, self.max_chars));
                output.push_str("…\n");
                shown = 1;
                cut_line_tail = true;
                break;
            }
            // Emit whole lines only: a cut mid-line would leave the caller a partial line
            // with no way to tell where it ends, and the budget is respected by stopping
            // before the line that would overflow it.
            if shown > 0 && output.len() + rendered.len() > self.max_chars {
                break;
            }
            output.push_str(&rendered);
            shown += 1;
        }

        if shown < total || cut_line_tail {
            output.push_str(&format!(
                "[truncated at {} chars: showing {shown} of {total} lines; resume with offset={}]",
                self.max_chars,
                start + shown + 1
            ));
        }

        Ok(ToolResult::success(call_id, output))
    }
}

/// Show a local image to the model as pixels.
///
/// The model cannot read an image with `read_file`: that tool decodes text, and an image is
/// bytes. Without this tool a vision model asked to match a reference image is reduced to
/// running `chafa` in a terminal and squinting at block art, which is exactly the failure this
/// exists to prevent. The tool returns the image as a data URL on [`ToolResult::images`]; the
/// agent moves it into a user attachment, which every provider route already knows how to send.
pub struct ViewImageTool {
    workspace_root: PathBuf,
    /// Additional roots the operator allowed (`paths.extra_roots`).
    extra_roots: Vec<PathBuf>,
}

impl ViewImageTool {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
        }
    }
}

sandboxed_tool!(ViewImageTool);

/// The MIME type an image extension names, or `None` for a file that is not an image.
fn image_mime_for_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" | "jfif" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

/// Whether the bytes actually look like the format the extension claims.
///
/// A renamed text file must not be sent as pixels: the provider rejects the whole request, so a
/// typed error from here is the difference between a useful correction and a failed turn.
fn bytes_match_image_mime(bytes: &[u8], mime: &str) -> bool {
    match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        "image/bmp" => bytes.starts_with(b"BM"),
        _ => false,
    }
}

/// Files above this are refused rather than silently dropped. The same budget as the CLI's
/// prompt inliner: a screenshot or generated reference fits, a 20 MB scan does not dominate a turn.
const MAX_VIEW_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

#[async_trait]
impl Tool for ViewImageTool {
    fn name(&self) -> &str {
        "view_image"
    }

    fn description(&self) -> &str {
        "Display a local image (PNG, JPEG, WebP, GIF or BMP) to you as pixels. Use this whenever \
         the task depends on what an image looks like — reference art, screenshots, diagrams, \
         photos. Do not use terminal image previewers or OCR as a substitute: this tool gives you \
         the actual image."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the image file" }
            },
            "required": ["path"]
        })
    }

    fn is_mutating(&self) -> bool {
        false
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let path_str = match args.get("path").and_then(|p| p.as_str()) {
            Some(p) => p,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'path'",
                ))
            }
        };

        let resolved = match self.sandbox().resolve(path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult::error(call_id, e)),
        };

        let meta = match tokio::fs::metadata(&resolved).await {
            Ok(meta) => meta,
            Err(_) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!(
                        "Image not found: '{}' (relative to workspace root '{}')",
                        path_str,
                        self.workspace_root.display()
                    ),
                ))
            }
        };
        if !meta.is_file() {
            return Ok(ToolResult::error(
                call_id,
                format!("Not a file: '{}'", resolved.display()),
            ));
        }
        if meta.len() > MAX_VIEW_IMAGE_BYTES {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "Image is too large to attach ({} bytes; limit is {} bytes). Resize or crop it first.",
                    meta.len(),
                    MAX_VIEW_IMAGE_BYTES
                ),
            ));
        }

        let Some(mime) = image_mime_for_extension(&resolved) else {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "Unsupported image type for '{}'. Supported: png, jpg/jpeg, webp, gif, bmp.",
                    resolved.display()
                ),
            ));
        };

        let bytes = match tokio::fs::read(&resolved).await {
            Ok(bytes) => bytes,
            Err(e) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Failed to read image: {}", e),
                ))
            }
        };
        if !bytes_match_image_mime(&bytes, mime) {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "'{}' does not contain valid {} data (the extension and the file's bytes disagree).",
                    resolved.display(),
                    mime
                ),
            ));
        }

        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let data_url = format!("data:{};base64,{}", mime, encoded);
        let name = resolved
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| resolved.display().to_string());

        Ok(ToolResult::success_with_images(
            call_id,
            format!(
                "Attached '{name}' ({mime}, {} bytes) to the conversation as an image. The pixels \
                 follow in the next user message.",
                bytes.len()
            ),
            vec![data_url],
        ))
    }
}

/// Error returned when a single find-and-replace patch cannot be applied unambiguously.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SinglePatchError {
    NotFound,
    Ambiguous(usize),
}

/// Apply one find-and-replace edit with CRLF/LF normalization and unique line-trimmed fallback.
/// Returns `(patched_content, replacement_count)`.
pub(super) fn apply_single_patch(
    current: &str,
    old_str: &str,
    new_str: &str,
    replace_all: bool,
) -> Result<(String, usize), SinglePatchError> {
    let mut target_old = old_str.to_string();
    let mut target_new = new_str.to_string();
    let mut count = current.matches(&target_old).count();

    if count == 0 {
        if current.contains("\r\n") && !target_old.contains("\r\n") {
            let crlf_old = target_old.replace('\n', "\r\n");
            let crlf_count = current.matches(&crlf_old).count();
            if crlf_count > 0 {
                target_old = crlf_old;
                target_new = target_new.replace('\n', "\r\n");
                count = crlf_count;
            }
        } else if !current.contains("\r\n") && target_old.contains("\r\n") {
            let lf_old = target_old.replace("\r\n", "\n");
            let lf_count = current.matches(&lf_old).count();
            if lf_count > 0 {
                target_old = lf_old;
                target_new = target_new.replace("\r\n", "\n");
                count = lf_count;
            }
        }
    }

    let line_match_range = if count == 0 {
        find_unique_line_trimmed_match(current, &target_old)
    } else {
        None
    };

    if count == 0 && line_match_range.is_none() {
        return Err(SinglePatchError::NotFound);
    }
    if !replace_all && count > 1 {
        return Err(SinglePatchError::Ambiguous(count));
    }

    if let Some((start, end)) = line_match_range {
        let mut s = String::with_capacity(current.len() + target_new.len());
        s.push_str(&current[..start]);
        s.push_str(&target_new);
        s.push_str(&current[end..]);
        Ok((s, 1))
    } else if replace_all {
        Ok((current.replace(&target_old, &target_new), count))
    } else {
        Ok((current.replacen(&target_old, &target_new, 1), 1))
    }
}

/// Write bytes via a sibling temp file and atomic replace so partial writes never corrupt files.
pub(super) async fn write_file_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp_path = parent.join(format!(".{file_name}.{}.luna-tmp", uuid::Uuid::new_v4()));
    tokio::fs::write(&tmp_path, bytes).await?;
    match crate::fsutil::replace_file(&tmp_path, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            Err(err)
        }
    }
}

pub struct WriteFileTool {
    workspace_root: PathBuf,
    /// Additional roots the operator allowed (`paths.extra_roots`).
    extra_roots: Vec<PathBuf>,
    read_cache: ReadCache,
    lsp: Option<Arc<super::lsp::LspManager>>,
}

/// Build the refusal returned when a write or patch argument embeds a replay placeholder.
pub(super) fn replay_marker_refusal(arg: &str, marker: &str) -> String {
    format!(
        "Refused: '{arg}' contains a conversation-history placeholder ({}), not file text. \
         Earlier tool calls and results are abbreviated when the conversation is replayed; \
         the edits those calls made were applied in full. Re-read the file with read_file \
         and send the complete text.",
        marker.trim()
    )
}

impl WriteFileTool {
    pub fn new(workspace_root: PathBuf, read_cache: ReadCache) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
            read_cache,
            lsp: None,
        }
    }

    pub fn with_lsp(mut self, lsp: Arc<super::lsp::LspManager>) -> Self {
        self.lsp = Some(lsp);
        self
    }
}

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "Write content to a file, completely replacing existing content. Overwriting an existing file requires reading it first with read_file in this session."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Target file path" },
                "content": { "type": "string", "description": "Complete content to write" }
            },
            "required": ["path", "content"]
        })
    }

    fn is_mutating(&self) -> bool {
        true
    }

    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        let path = args.get("path").and_then(|p| p.as_str())?;
        let content = args.get("content").and_then(|c| c.as_str());
        let diff = content.map(|new_content| {
            let existing = self
                .sandbox()
                .resolve(path)
                .ok()
                .and_then(|resolved| std::fs::read_to_string(&resolved).ok())
                .unwrap_or_default();
            let udiff = unified_diff(&existing, new_content, path);
            if udiff.trim().is_empty() {
                format!("(no changes to {path})")
            } else {
                udiff
            }
        });
        Some(ToolPreview {
            target: Some(path.to_string()),
            diff,
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let path_str = match args.get("path").and_then(|p| p.as_str()) {
            Some(p) => p,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'path'",
                ))
            }
        };
        let content = match args.get("content").and_then(|c| c.as_str()) {
            Some(c) => c,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'content'",
                ))
            }
        };
        if let Some(marker) = crate::session::find_replay_marker(content) {
            return Ok(ToolResult::error(
                call_id,
                replay_marker_refusal("content", marker),
            ));
        }

        let resolved = match self.sandbox().resolve(path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult::error(call_id, e)),
        };

        // Check read-before-write if file exists
        if resolved.exists() {
            let current = match tokio::fs::read_to_string(&resolved).await {
                Ok(c) => c,
                Err(e) => {
                    return Ok(ToolResult::error(
                        call_id,
                        format!("Failed to read existing file: {}", e),
                    ))
                }
            };
            if let Err(refusal) = self
                .read_cache
                .verify_and_update(&resolved, &current, content)
                .await
            {
                return Ok(ToolResult::error(call_id, refusal));
            }
        } else {
            self.read_cache.record_new_file(&resolved, content).await;
        }

        if let Some(parent) = resolved.parent() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Failed to create directories for '{}': {}", path_str, e),
                ));
            }
        }

        if let Err(e) = write_file_atomic(&resolved, content.as_bytes()).await {
            return Ok(ToolResult::error(
                call_id,
                format!("Failed to write file '{}': {}", path_str, e),
            ));
        }

        let mut message = format!("Successfully wrote {} bytes to {}", content.len(), path_str);
        if let Some(lsp) = &self.lsp {
            if let Some(diag_block) = lsp.diagnostics_after_edit(&resolved, cancel_token).await {
                message.push_str(&diag_block);
            }
        }

        Ok(ToolResult::success(call_id, message))
    }
}

pub struct PatchTool {
    workspace_root: PathBuf,
    /// Additional roots the operator allowed (`paths.extra_roots`).
    extra_roots: Vec<PathBuf>,
    read_cache: ReadCache,
    lsp: Option<Arc<super::lsp::LspManager>>,
}

impl PatchTool {
    pub fn new(workspace_root: PathBuf, read_cache: ReadCache) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
            read_cache,
            lsp: None,
        }
    }

    pub fn with_lsp(mut self, lsp: Arc<super::lsp::LspManager>) -> Self {
        self.lsp = Some(lsp);
        self
    }
}

#[async_trait]
impl Tool for PatchTool {
    fn name(&self) -> &str {
        "patch"
    }

    fn description(&self) -> &str {
        "Targeted find-and-replace edit in a file. Requires reading the file in the session first with read_file, and an exact unique string match."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to file to patch" },
                "old_string": { "type": "string", "description": "Exact text to find and replace. Include 2-4 lines of unique surrounding context to guarantee an unambiguous match." },
                "new_string": { "type": "string", "description": "Changed replacement text" },
                "replace_all": { "type": "boolean", "description": "Replace all occurrences (default: false)" }
            },
            "required": ["path", "old_string", "new_string"]
        })
    }

    fn is_mutating(&self) -> bool {
        true
    }

    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        let path = args.get("path").and_then(|p| p.as_str())?;
        let old_str = args.get("old_string").and_then(|s| s.as_str())?;
        let new_str = args.get("new_string").and_then(|s| s.as_str())?;
        let replace_all = args
            .get("replace_all")
            .and_then(|r| r.as_bool())
            .unwrap_or(false);

        let resolved = self.sandbox().resolve(path).ok()?;
        let current = std::fs::read_to_string(&resolved).ok()?;

        let (patched, _) = apply_single_patch(&current, old_str, new_str, replace_all).ok()?;

        let diff = unified_diff(&current, &patched, path);
        Some(ToolPreview {
            target: Some(path.to_string()),
            diff: Some(diff),
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let path_str = match args.get("path").and_then(|p| p.as_str()) {
            Some(p) => p,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'path'",
                ))
            }
        };
        let old_str = match args.get("old_string").and_then(|s| s.as_str()) {
            Some(s) => s,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'old_string'",
                ))
            }
        };
        let new_str = match args.get("new_string").and_then(|s| s.as_str()) {
            Some(s) => s,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'new_string'",
                ))
            }
        };
        if let Some(marker) = crate::session::find_replay_marker(new_str) {
            return Ok(ToolResult::error(
                call_id,
                replay_marker_refusal("new_string", marker),
            ));
        }
        if let Some(marker) = crate::session::find_replay_marker(old_str) {
            return Ok(ToolResult::error(
                call_id,
                replay_marker_refusal("old_string", marker),
            ));
        }
        let replace_all = args
            .get("replace_all")
            .and_then(|r| r.as_bool())
            .unwrap_or(false);

        let resolved = match self.sandbox().resolve(path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult::error(call_id, e)),
        };

        if !resolved.exists() {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "File not found: '{}' (relative to workspace root '{}')",
                    path_str,
                    self.workspace_root.display()
                ),
            ));
        }

        let current = match tokio::fs::read_to_string(&resolved).await {
            Ok(c) => c,
            Err(e) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Failed to read file: {}", e),
                ))
            }
        };

        let (patched, _) = match apply_single_patch(&current, old_str, new_str, replace_all) {
            Ok(res) => res,
            Err(SinglePatchError::NotFound) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("old_string not found in '{}'", path_str),
                ));
            }
            Err(SinglePatchError::Ambiguous(count)) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!(
                        "old_string matched {} times in '{}'; include more context or set replace_all: true",
                        count, path_str
                    ),
                ));
            }
        };

        if let Err(refusal) = self
            .read_cache
            .verify_and_update_patch(&resolved, &current, &patched)
            .await
        {
            return Ok(ToolResult::error(call_id, refusal));
        }

        if let Err(e) = write_file_atomic(&resolved, patched.as_bytes()).await {
            return Ok(ToolResult::error(
                call_id,
                format!("Failed to write patched file '{}': {}", path_str, e),
            ));
        }

        let mut message = format!("Successfully patched '{}'", path_str);
        if let Some(lsp) = &self.lsp {
            if let Some(diag_block) = lsp.diagnostics_after_edit(&resolved, cancel_token).await {
                message.push_str(&diag_block);
            }
        }

        Ok(ToolResult::success(call_id, message))
    }
}

pub struct SearchFilesTool {
    workspace_root: PathBuf,
    /// Additional roots the operator allowed (`paths.extra_roots`).
    extra_roots: Vec<PathBuf>,
}

impl SearchFilesTool {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
        }
    }
}

/// Files above this size are skipped rather than scanned. A search reads whole files into
/// memory to match them, so a multi-gigabyte binary (archive, blend, disk image) inside the
/// tree would stall the scan for minutes and blow up memory.
const MAX_SCANNED_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Hard ceiling on files visited by one search. The workspace root is often the user's home
/// directory, and an unbounded walk there never terminates in usable time — the agent loop
/// sits waiting and the CLI looks hung.
const MAX_SCANNED_FILES: usize = 20_000;

/// How many files are visited between cancellation checks, so a cancelled search stops
/// promptly without paying for an atomic load on every file.
const CANCEL_CHECK_INTERVAL: usize = 256;

/// Matching lines reported in 'content' mode before searching stops early.
const MAX_MATCHING_LINES: usize = 200;
/// Files reported in 'files_only' mode, and per-file rows in 'count' mode, before searching
/// stops early. Both modes report far fewer items than 'content' emits lines, so they get a
/// larger ceiling rather than sharing the line budget.
const MAX_MATCHING_FILES: usize = 500;

/// Maximum characters of a single matching line emitted in 'content' mode before it is truncated.
const MAX_MATCHING_LINE_CHARS: usize = 500;

/// Total characters of matching content across all lines before a search stops early.
const MAX_MATCHING_OUTPUT_CHARS: usize = 100_000;

/// Noise directories that search_files and list_files skip by default.
pub(crate) fn is_noise_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "node_modules" | "checkpoints" | ".checkpoints" | ".cache"
    )
}

/// Truncate a single line to `MAX_MATCHING_LINE_CHARS`, keeping a centered window around `pattern`.
fn truncate_matching_line(line: &str, pattern: &str) -> String {
    if line.len() <= MAX_MATCHING_LINE_CHARS {
        return line.to_string();
    }
    let match_byte = line.find(pattern).unwrap_or(0);
    let half_budget = MAX_MATCHING_LINE_CHARS / 2;
    let raw_start = match_byte.saturating_sub(half_budget);
    let mut start = raw_start;
    while start > 0 && !line.is_char_boundary(start) {
        start = start.saturating_sub(1);
    }
    let raw_end = (start + MAX_MATCHING_LINE_CHARS).min(line.len());
    let mut end = raw_end;
    while end < line.len() && !line.is_char_boundary(end) {
        end += 1;
    }
    let prefix = if start > 0 { "..." } else { "" };
    let suffix = if end < line.len() {
        "... [line truncated]"
    } else {
        ""
    };
    format!("{}{}{}", prefix, &line[start..end], suffix)
}

/// Which ceiling a scan hit. `None` means the walk finished exhaustively.
#[allow(clippy::enum_variant_names)]
enum ScanLimit {
    FileCeiling,
    LineCeiling,
    FileListCeiling,
    OutputCeiling,
}

/// Result of one blocking scan: matching lines, matching files, per-file counts, and which
/// limit stopped the walk early (if any).
struct ScanOutcome {
    matching_lines: Vec<String>,
    matching_files: Vec<String>,
    file_counts: Vec<(String, usize)>,
    total_output_chars: usize,
    /// The ceiling that stopped the walk early, or `None` when it was exhaustive.
    limit: Option<ScanLimit>,
}

impl ScanOutcome {
    /// The one-line notice appended to output when the walk stopped early. Each mode names its
    /// own ceiling and says how to narrow it, so a capped result is never mistaken for a
    /// complete one.
    fn truncation_notice(&self) -> Option<String> {
        let (ceiling, hint) = match self.limit.as_ref()? {
            ScanLimit::FileCeiling => (
                format!("{MAX_SCANNED_FILES} files"),
                "narrow 'path' or add 'file_glob'".to_string(),
            ),
            ScanLimit::LineCeiling => (
                format!("{MAX_MATCHING_LINES} matching lines"),
                "use output_mode 'files_only' or 'count', or narrow 'path'/'file_glob'".to_string(),
            ),
            ScanLimit::FileListCeiling => (
                format!("{MAX_MATCHING_FILES} files"),
                "narrow 'path' or 'file_glob'".to_string(),
            ),
            ScanLimit::OutputCeiling => (
                format!("{MAX_MATCHING_OUTPUT_CHARS} characters of matches"),
                "use output_mode 'files_only' or 'count', or narrow 'path'/'file_glob'".to_string(),
            ),
        };
        Some(format!("[search stopped after {ceiling}; {hint}]"))
    }
}

#[async_trait]
impl Tool for SearchFilesTool {
    fn name(&self) -> &str {
        "search_files"
    }

    fn description(&self) -> &str {
        "Search file contents inside the workspace for a literal text pattern and report the \
         matching lines ('content'), the matching file paths ('files_only'), or per-file match \
         counts ('count'). The pattern is a literal substring — this is not a regex engine, so \
         shell metacharacters such as '|', '(' and '$' match themselves. Files above 2 MB are \
         skipped, the walk stops after 20,000 files, and results are capped (see file_glob); \
         every limit that truncates a result says so in the output."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Literal text to search for (not a regex)" },
                "path": { "type": "string", "description": "Subdirectory to search in (default: workspace root)" },
                "file_glob": {
                    "type": "string",
                    "description": "Filter to matching files. Real glob semantics: '*' and '?'. \
                     A bare pattern ('*.rs', '*_test.rs') matches the file name; a pattern with a \
                     slash ('src/*.rs') matches the workspace-relative path."
                },
                "output_mode": {
                    "type": "string",
                    "enum": ["content", "files_only", "count"],
                    "description": "Output format mode (default: 'content')"
                }
            },
            "required": ["pattern"]
        })
    }

    fn is_mutating(&self) -> bool {
        false
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let pattern = match args.get("pattern").and_then(|p| p.as_str()) {
            Some(p) => p,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'pattern'",
                ))
            }
        };
        // A blank path means the workspace root, same as `list_files`: the parameter documents a
        // default, and a model sending `""` is asking for that default.
        let search_path_str = match args.get("path").and_then(|p| p.as_str()) {
            Some(path) if !path.trim().is_empty() => path,
            _ => ".",
        };
        let file_glob = args.get("file_glob").and_then(|g| g.as_str());
        let output_mode = args
            .get("output_mode")
            .and_then(|m| m.as_str())
            .unwrap_or("content");

        let resolved = match self.sandbox().resolve(search_path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult::error(call_id, e)),
        };

        if !resolved.exists() {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "Path not found: '{}' (relative to workspace root '{}')",
                    search_path_str,
                    self.workspace_root.display()
                ),
            ));
        }

        // The walk and the file reads are blocking syscalls. Running them on the async
        // executor parks a worker thread for the whole scan, which is what froze the
        // interactive loop on large trees — so the scan owns a blocking thread instead.
        let root = self.workspace_root.clone();
        let pattern = pattern.to_string();
        let file_glob = file_glob.map(|g| g.to_string());
        let scan_mode = output_mode.to_string();
        let cancel = cancel_token.clone();

        let _permit = FS_WALK_SEMAPHORE
            .acquire()
            .await
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        let scan = tokio::task::spawn_blocking(move || {
            scan_files(
                &root,
                &resolved,
                &pattern,
                file_glob.as_deref(),
                &scan_mode,
                &cancel,
            )
        })
        .await
        .map_err(|e| HarnessError::Io(format!("search task failed: {}", e)))??;

        let mut output = match output_mode {
            "files_only" => scan.matching_files.join("\n"),
            "count" => {
                let mut out = String::new();
                for (file, count) in &scan.file_counts {
                    out.push_str(&format!("{}: {} matches\n", file, count));
                }
                out
            }
            _ => scan.matching_lines.join("\n"),
        };

        if let Some(notice) = scan.truncation_notice() {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str(&notice);
        }

        Ok(ToolResult::success(call_id, output))
    }
}

/// Whether a file passes the caller's `file_glob`.
///
/// The glob is matched against the file name for bare patterns (`*.rs`, `*_test.rs`) and against
/// the workspace-relative path for patterns that contain a separator (`src/*.rs`), which is what
/// a user writing a path-shaped pattern means. Matching is real glob semantics: `*` spans any
/// run of characters (path separators included), `?` matches exactly one. A pattern that is a
/// literal with no wildcard must equal the file name or path exactly — `rs` no longer matches
/// `cars`, and `cars` no longer matches `*.rs`.
fn glob_matches(glob: &str, fname: &str, path: &Path, workspace_root: &Path) -> bool {
    if glob.contains('/') {
        return glob_match(glob, &workspace_relative(path, workspace_root));
    }
    glob_match(glob, fname)
}

/// A path relative to the workspace root, `/`-separated, which is the form every glob, listing
/// line and ignore rule is written in.
///
/// The root and the walked entry can disagree on the Windows verbatim prefix (`\\?\C:\…` from a
/// canonicalized root versus the plain form the walker yields), so both sides are normalized
/// before the strip; without that, `strip_prefix` fails and every path-shaped glob stops matching.
fn workspace_relative(path: &Path, workspace_root: &Path) -> String {
    // Canonicalizing both sides closes every way they can differ on Windows: the `\\?\` prefix a
    // canonicalized root carries, a `.` the walker kept, and case-only spelling of the drive.
    // A path that cannot be canonicalized (already relative) is used as given.
    let canonical = |p: &Path| {
        crate::fsutil::canonicalize(p)
            .unwrap_or_else(|_| crate::fsutil::strip_verbatim(p.to_path_buf()))
    };
    let path = canonical(path);
    let root = canonical(workspace_root);
    let rel = path.strip_prefix(&root).unwrap_or(&path);
    rel.components()
        .filter(|part| !matches!(part, std::path::Component::CurDir))
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Iterative wildcard matcher: `*` (any run, including separators) and `?` (exactly one). No
/// recursion, so a pattern of many stars cannot blow the stack. ASCII input — tool names, rule
/// arguments, paths — matches over bytes with no allocation; only non-ASCII falls back to a
/// char vector.
fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        glob_match_slice(pattern.as_bytes(), text.as_bytes(), b'*', b'?')
    } else {
        glob_match_slice(
            &pattern.chars().collect::<Vec<_>>(),
            &text.chars().collect::<Vec<_>>(),
            '*',
            '?',
        )
    }
}

/// Two-pointer matcher with a single backtrack anchor for the last `*`, generic over the item
/// type so the ASCII path works on bytes without allocating.
fn glob_match_slice<T: PartialEq + Copy>(pattern: &[T], text: &[T], star: T, any: T) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    // Backtrack anchors: where a failed `*` resumes in the pattern, and in the text.
    let (mut star_p, mut star_t): (Option<usize>, usize) = (None, 0);

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == any || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == star {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            // Mismatch after a star: the star absorbs one more text char and we retry.
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    // Remaining pattern must be all stars.
    pattern[pi..].iter().all(|c| *c == star)
}

/// Walk `resolved` and match `pattern` against every text file, bailing out on cancellation,
/// on oversized files, and on the visited-file ceiling.
fn scan_files(
    workspace_root: &Path,
    resolved: &Path,
    pattern: &str,
    file_glob: Option<&str>,
    output_mode: &str,
    cancel: &CancellationToken,
) -> Result<ScanOutcome, HarnessError> {
    let mut outcome = ScanOutcome {
        matching_lines: Vec::new(),
        matching_files: Vec::new(),
        file_counts: Vec::new(),
        total_output_chars: 0,
        limit: None,
    };
    // Per-file counts are only rendered in 'count' mode; 'content' and 'files_only' never
    // read them, so the map stays empty there.
    let needs_counts = output_mode == "count";
    // The ceiling that applies to the results this mode actually renders. 'content' is bounded
    // by lines; the two list modes by files. Each mode checks its own ceiling and records which
    // one stopped the walk, so the notice names the limit the caller hit.
    let file_list_mode = output_mode != "content";

    for (visited, entry) in walkdir::WalkDir::new(resolved)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !is_noise_dir(&e.file_name().to_string_lossy()))
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .enumerate()
    {
        if visited % CANCEL_CHECK_INTERVAL == 0 && cancel.is_cancelled() {
            return Err(HarnessError::Cancelled);
        }
        if visited >= MAX_SCANNED_FILES {
            outcome.limit = Some(ScanLimit::FileCeiling);
            break;
        }
        let reached_cap = if file_list_mode {
            outcome.matching_files.len() >= MAX_MATCHING_FILES
        } else {
            outcome.matching_lines.len() >= MAX_MATCHING_LINES
        };
        if reached_cap {
            outcome.limit = Some(if file_list_mode {
                ScanLimit::FileListCeiling
            } else {
                ScanLimit::LineCeiling
            });
            break;
        }

        let path = entry.path();

        if let Some(glob) = file_glob {
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !glob_matches(glob, fname, path, workspace_root) {
                continue;
            }
        }

        // A file whose metadata cannot be read is treated as off-limits, not as zero bytes:
        // failing closed keeps an unreadable huge file from being slurped into memory.
        let size = match entry.metadata() {
            Ok(meta) => meta.len(),
            Err(_) => continue,
        };
        if size > MAX_SCANNED_FILE_BYTES {
            continue;
        }

        let rel_path = workspace_relative(path, workspace_root);

        // Non-UTF-8 files are binary for our purposes; skipping them is the intent.
        if let Ok(content) = std::fs::read_to_string(path) {
            let mut matches_in_file = 0;
            for (idx, line) in content.lines().enumerate() {
                if line.contains(pattern) {
                    matches_in_file += 1;
                    if !file_list_mode {
                        if outcome.matching_lines.len() >= MAX_MATCHING_LINES {
                            outcome.limit = Some(ScanLimit::LineCeiling);
                            break;
                        }
                        let formatted = format!(
                            "{}:{}: {}",
                            rel_path,
                            idx + 1,
                            truncate_matching_line(line, pattern)
                        );
                        outcome.total_output_chars += formatted.len() + 1;
                        outcome.matching_lines.push(formatted);
                        if outcome.total_output_chars >= MAX_MATCHING_OUTPUT_CHARS {
                            outcome.limit = Some(ScanLimit::OutputCeiling);
                            break;
                        }
                    }
                }
            }

            if matches_in_file > 0 {
                outcome.matching_files.push(rel_path.clone());
                if needs_counts {
                    outcome.file_counts.push((rel_path, matches_in_file));
                }
            }

            if outcome.limit.is_some() {
                break;
            }
        }
    }

    Ok(outcome)
}

/// How many entries one `list_files` call reports before it stops and says so. A listing is
/// read by a model rather than a pager, so an unbounded one floods the transcript.
const MAX_LISTED_ENTRIES: usize = 1_000;

/// Character budget for a listing, independent of the entry count.
///
/// A thousand entries is not a bound on bytes: nested paths, wide trees and generated files turned
/// one `list_files` call into 9 MB of transcript in a real session. The entry cap still decides
/// which entries are shown; this cap decides how much text one answer may carry.
const MAX_LISTED_OUTPUT_CHARS: usize = 40_000;

/// Default depth of a `list_files` walk. The root is depth 0, so this lists eight levels below it.
///
/// The normal source tree fits comfortably; generated output and vendored trees are what grow past
/// it, and the byte cap only ever ran after the walk had already produced the listing. Bounding
/// the walk keeps the tool from doing work whose answer would be clipped away.
const DEFAULT_LIST_DEPTH: usize = 8;

/// The deepest walk a caller may request explicitly.
const MAX_LIST_DEPTH: usize = 64;

/// How many entries the walk collects before it stops, independent of `MAX_LISTED_ENTRIES`.
/// The display cap is applied *after* sorting, so the walk has to see enough of the tree to
/// guarantee the alphabetically-first entries are found, while a pathological tree still
/// cannot grow the buffer without bound.
const MAX_COLLECTED_ENTRIES: usize = 50_000;

pub struct ListFilesTool {
    workspace_root: PathBuf,
    /// Additional roots the operator allowed (`paths.extra_roots`).
    extra_roots: Vec<PathBuf>,
}

impl ListFilesTool {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
        }
    }
}

#[async_trait]
impl Tool for ListFilesTool {
    fn name(&self) -> &str {
        "list_files"
    }

    fn description(&self) -> &str {
        "List directory contents inside the workspace as workspace-relative paths, one per line, \
         with directories carrying a trailing slash. Recursive to 'depth' levels (default 8); use \
         'path' to bound it, or 'glob' to find files by name. 'glob' matches exactly as in \
         search_files: a bare pattern ('*.rs', '*_test.rs') matches the entry name, a pattern with \
         a slash ('src/*.rs') matches the workspace-relative path. .git, target and node_modules \
         are skipped, and results are capped (every cap announces itself in the output)."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Directory to list (default: workspace root)" },
                "glob": { "type": "string", "description": "Filter entries by glob: bare patterns match the entry name, slash patterns match the workspace-relative path" },
                "depth": { "type": "integer", "description": "Maximum directory depth to walk below 'path' (default: 8, maximum: 64); 1 lists only direct children" }
            },
            "required": []
        })
    }

    fn is_mutating(&self) -> bool {
        false
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        // A blank path means the workspace root: the parameter documents a default, and a model
        // that sends `""` is asking for that default, not making a mistake worth a failed call.
        let path_str = match args.get("path").and_then(|p| p.as_str()) {
            Some(path) if !path.trim().is_empty() => path,
            _ => ".",
        };
        let glob = args.get("glob").and_then(|g| g.as_str());
        let depth = args
            .get("depth")
            .and_then(|d| d.as_u64())
            .map(|depth| (depth as usize).clamp(1, MAX_LIST_DEPTH))
            .unwrap_or(DEFAULT_LIST_DEPTH);

        let resolved = match self.sandbox().resolve(path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult::error(call_id, e)),
        };
        if !resolved.exists() {
            return Ok(ToolResult::error(
                call_id,
                format!("Directory not found: {}", path_str),
            ));
        }
        if !resolved.is_dir() {
            return Ok(ToolResult::error(
                call_id,
                format!("Not a directory: {}", path_str),
            ));
        }

        let root = self.workspace_root.clone();
        let glob = glob.map(|g| g.to_string());
        // The walk is a blocking syscall; owning a blocking thread keeps a large tree from
        // parking an async worker, the same reason `search_files` runs its scan this way.
        let request_glob = glob.clone();
        let _permit = FS_WALK_SEMAPHORE
            .acquire()
            .await
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        let listed = tokio::task::spawn_blocking(move || {
            list_entries(&root, &resolved, glob.as_deref(), depth)
        })
        .await
        .map_err(|e| HarnessError::Io(format!("list task failed: {}", e)))?;
        let entries = listed.entries;

        // An empty result must say *why* it is empty: a silent success reads as "nothing to
        // see here" when the truth is a glob that matched nothing or an empty directory.
        let mut output = if entries.is_empty() {
            match request_glob {
                Some(g) => format!("[no entries match glob '{}']", g),
                None => format!("[nothing under '{}']", path_str),
            }
        } else {
            let mut listing = entries.join("\n");
            listing.push('\n');
            listing
        };
        if listed.depth_capped {
            output.push_str(&format!(
                "[listing stopped at depth {depth}; use 'path' to go deeper or raise 'depth']\n"
            ));
        }
        if listed.entries_capped {
            output.push_str(&format!(
                "[listing stopped after {MAX_LISTED_ENTRIES} entries; narrow 'path' or add 'glob']"
            ));
        }
        if output.len() > MAX_LISTED_OUTPUT_CHARS {
            output = clip_middle(
                &output,
                MAX_LISTED_OUTPUT_CHARS,
                "\n[listing clipped: middle omitted; narrow 'path' or add 'glob']\n",
            );
        }

        Ok(ToolResult::success(call_id, output))
    }
}

/// What one walked listing found, and which bound stopped it.
struct ListedEntries {
    entries: Vec<String>,
    /// The display cap dropped entries.
    entries_capped: bool,
    /// The walk stopped at `depth` while a directory still had children below it.
    depth_capped: bool,
}

/// Recursively list entries under `resolved`, skipping noise directories and applying the
/// optional glob. `depth` is the maximum walk depth below the listed directory (root is 0).
fn list_entries(
    workspace_root: &Path,
    resolved: &Path,
    glob: Option<&str>,
    depth: usize,
) -> ListedEntries {
    let mut entries: Vec<String> = Vec::new();
    let mut entries_capped = false;
    let mut depth_capped = false;

    for entry in walkdir::WalkDir::new(resolved)
        .max_depth(depth)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !is_noise_dir(&e.file_name().to_string_lossy()))
        .filter_map(Result::ok)
    {
        // The walk yields the root itself first; echoing it back is noise, not a listing.
        if entry.depth() == 0 {
            continue;
        }

        let path = entry.path();
        let is_dir = entry.file_type().is_dir();

        // A directory at the boundary may have children the walk never visited. Say so even when
        // the glob filters the directory itself out: its contents can still match.
        if !depth_capped && entry.depth() >= depth && is_dir {
            depth_capped = true;
        }

        if let Some(g) = glob {
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !glob_matches(g, fname, path, workspace_root) {
                continue;
            }
        }

        // The collection cap counts *matches*, not visited entries, so a glob that matches
        // only a few files deep in a large tree still returns all of them.
        if entries.len() >= MAX_COLLECTED_ENTRIES {
            entries_capped = true;
            break;
        }

        let rel = workspace_relative(path, workspace_root);

        entries.push(if is_dir { format!("{rel}/") } else { rel });
    }

    // Sorted so two listings of the same tree are identical, and — because the display cap is
    // applied *after* sorting — a capped subset is the alphabetically-first entries rather
    // than whatever order the filesystem happened to hand back.
    entries.sort();
    if entries.len() > MAX_LISTED_ENTRIES {
        entries.truncate(MAX_LISTED_ENTRIES);
        entries_capped = true;
    }

    ListedEntries {
        entries,
        entries_capped,
        depth_capped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A valid PNG signature is enough for this tool: it decodes nothing, it only refuses what
    /// the provider would reject.
    const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\nfake pixels";

    #[tokio::test]
    async fn view_image_hands_the_model_a_data_url() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("shot.png"), PNG_HEADER).unwrap();
        let tool = ViewImageTool::new(dir.path().to_path_buf());

        let result = tool
            .execute(
                "call_1",
                &json!({ "path": "shot.png" }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(!result.is_error, "{}", result.content);
        assert_eq!(result.images.len(), 1);
        assert!(
            result.images[0].starts_with("data:image/png;base64,"),
            "{}",
            result.images[0]
        );
        assert!(result.content.contains("shot.png"));
    }

    #[tokio::test]
    async fn view_image_refuses_a_renamed_text_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("not-really.png"), b"plain text").unwrap();
        let tool = ViewImageTool::new(dir.path().to_path_buf());

        let result = tool
            .execute(
                "call_1",
                &json!({ "path": "not-really.png" }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.images.is_empty());
        assert!(result.content.contains("does not contain valid"));
    }

    #[tokio::test]
    async fn view_image_rejects_a_non_image_extension() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"text").unwrap();
        let tool = ViewImageTool::new(dir.path().to_path_buf());

        let result = tool
            .execute(
                "call_1",
                &json!({ "path": "notes.txt" }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("Unsupported image type"));
    }

    /// The model reaches for `read_file` first. A UTF-8 decode error explains the symptom but
    /// not the cure; the error must name the tool that can actually show the image.
    #[tokio::test]
    async fn read_file_points_an_image_at_view_image() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("shot.png"), PNG_HEADER).unwrap();
        let tool = ReadFileTool::new(dir.path().to_path_buf(), 10_000, ReadCache::new());

        let result = tool
            .execute(
                "call_1",
                &json!({ "path": "shot.png" }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("view_image"));
    }

    #[test]
    fn glob_star_spans_any_run_including_separators() {
        assert!(glob_match("*.rs", "agent.rs"));
        assert!(glob_match("*.rs", "session/compaction.rs"));
        // A bare pattern matches the file name, not the path — `src/*.rs` is the path form.
        assert!(!glob_match("*.rs", "src/cars"));
    }

    #[test]
    fn glob_question_matches_exactly_one_char() {
        assert!(glob_match("a?c.txt", "abc.txt"));
        assert!(!glob_match("a?c.txt", "ac.txt"));
        assert!(!glob_match("a?c.txt", "abbc.txt"));
    }

    #[test]
    fn glob_requires_exact_match_without_wildcards() {
        // The old suffix matcher let `rs` match `cars`; a literal must now equal the text.
        assert!(glob_match("cars", "cars"));
        assert!(!glob_match("rs", "cars"));
        assert!(!glob_match("cars", "vendors"));
    }

    #[test]
    fn glob_many_stars_do_not_blow_the_stack() {
        let pattern = "*".repeat(500) + "needle";
        assert!(glob_match(&pattern, &("x".repeat(2000) + "needle")));
        assert!(!glob_match(&pattern, &("x".repeat(2000) + "nope")));
    }

    #[test]
    fn glob_empty_pattern_matches_only_empty_text() {
        assert!(glob_match("", ""));
        assert!(!glob_match("", "a"));
        // A trailing star on an empty text still matches.
        assert!(glob_match("*", ""));
    }

    /// A capped listing must be the alphabetically-first entries, not whichever ones the
    /// filesystem happened to hand back: `list_entries` sorts before it truncates.
    #[test]
    fn list_entries_caps_after_sorting_so_a_truncated_listing_is_predictable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for i in 0..(MAX_LISTED_ENTRIES + 500) {
            std::fs::write(root.join(format!("{:05}.txt", i)), "x").unwrap();
        }

        let listed = list_entries(root, root, None, DEFAULT_LIST_DEPTH);

        assert!(listed.entries_capped, "dropping entries must be announced");
        assert_eq!(listed.entries.len(), MAX_LISTED_ENTRIES);
        assert_eq!(
            listed.entries.first().map(String::as_str),
            Some("00000.txt")
        );
        let expected_last = format!("{:05}.txt", MAX_LISTED_ENTRIES - 1);
        assert_eq!(
            listed.entries.last().map(String::as_str),
            Some(expected_last.as_str())
        );
    }

    /// A bare glob matches the entry *name*, so `*rust-harness*` finds `rust-harness.md` but
    /// not a sibling directory called `rust-agent-harness` — the pattern has to spell out the
    /// name it wants.
    #[test]
    fn list_entries_bare_glob_matches_the_entry_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("rust-agent-harness")).unwrap();
        std::fs::write(root.join("rust-harness.md"), "x").unwrap();

        let matched = list_entries(root, root, Some("*rust-harness*"), DEFAULT_LIST_DEPTH);
        assert_eq!(matched.entries, vec!["rust-harness.md".to_string()]);

        let dirs = list_entries(root, root, Some("*agent-harness*"), DEFAULT_LIST_DEPTH);
        assert_eq!(dirs.entries, vec!["rust-agent-harness/".to_string()]);

        let nothing = list_entries(root, root, Some("*nope*"), DEFAULT_LIST_DEPTH);
        assert!(
            nothing.entries.is_empty(),
            "an unmatched glob returns nothing, not a guess"
        );
    }

    /// The walk stops at the requested depth and says so, rather than producing a listing the
    /// byte cap would only cut after the work was done.
    #[test]
    fn list_entries_stops_at_the_depth_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src").join("deep").join("deeper")).unwrap();
        std::fs::write(root.join("src").join("main.rs"), "x").unwrap();
        std::fs::write(root.join("src").join("deep").join("nested.rs"), "x").unwrap();
        std::fs::write(
            root.join("src").join("deep").join("deeper").join("lost.rs"),
            "x",
        )
        .unwrap();

        let listed = list_entries(root, root, None, 2);

        assert!(
            listed.entries.contains(&"src/".to_string()),
            "{:?}",
            listed.entries
        );
        assert!(
            listed.entries.contains(&"src/deep/".to_string()),
            "{:?}",
            listed.entries
        );
        assert!(
            listed.entries.contains(&"src/main.rs".to_string()),
            "{:?}",
            listed.entries
        );
        assert!(
            listed
                .entries
                .iter()
                .all(|entry| !entry.ends_with("nested.rs") && !entry.ends_with("lost.rs")),
            "nothing below the boundary is walked: {:?}",
            listed.entries
        );
        assert!(listed.depth_capped, "the cut is announced");
    }

    #[test]
    fn clip_middle_keeps_both_ends_and_stays_within_budget() {
        let text = format!("HEAD{}TAIL", "m".repeat(10_000));
        let out = clip_middle(&text, 200, "[...]");
        assert!(out.starts_with("HEAD"), "the head survives");
        assert!(out.ends_with("TAIL"), "the tail survives");
        assert!(out.contains("[...]"), "the omission is announced");
        assert!(out.len() <= 200, "the result fits the budget");
        assert_eq!(clip_middle("fits", 200, "[...]"), "fits");
    }

    /// The cut lands on a character boundary at both ends, so a CJK or emoji listing cannot turn
    /// a bounded answer into a panic or a broken string.
    #[test]
    fn clip_middle_never_splits_a_multibyte_character() {
        let text = "é".repeat(500);
        let out = clip_middle(&text, 101, "[...]");
        assert!(out.len() <= 101);
        assert!(out.chars().all(|c| c == 'é' || "[...]".contains(c)));
    }

    #[test]
    fn glob_matches_uses_path_for_slash_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join("src").join("helper_test.rs");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(&file, "x").unwrap();

        // Bare pattern: matched against the file name.
        assert!(glob_matches("*_test.rs", "helper_test.rs", &file, root));
        // Path-shaped pattern: matched against the workspace-relative path.
        assert!(glob_matches("src/*.rs", "helper_test.rs", &file, root));
        assert_matches_contains(&file, root);
        assert!(!glob_matches("tests/*.rs", "helper_test.rs", &file, root));
    }

    fn assert_matches_contains(file: &std::path::Path, root: &std::path::Path) {
        assert!(glob_matches("*helper*", "helper_test.rs", file, root));
    }

    #[test]
    fn resolve_path_expands_tilde() {
        let home_path = crate::config::home_dir();
        if home_path != std::path::Path::new(".") {
            let resolved = resolve_path(&home_path, "~/").unwrap();
            let expected = home_path.canonicalize().unwrap_or(home_path);
            // `canonicalize` returns a `\\?\` verbatim path on Windows while the resolver strips
            // it; compare the two paths as the user would see them.
            let plain = |path: &std::path::Path| {
                path.to_string_lossy()
                    .trim_start_matches(r"\\?\")
                    .to_string()
            };
            assert_eq!(plain(&resolved), plain(&expected));
        }
    }

    #[tokio::test]
    async fn patch_refuses_a_new_string_carrying_a_replay_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let original = "fn alpha() {}\nfn beta() {}\n";
        let file = root.join("sample.rs");
        std::fs::write(&file, original).unwrap();
        let cache = ReadCache::new();
        let patcher = PatchTool::new(root, cache);
        let placeholder = "\n\n[omitted on replay: 100 chars, 2 lines not re-sent; the call already ran with the full text. Re-read the file for its current contents]\n\n";

        let res = patcher
            .execute(
                "call_1",
                &json!({
                    "path": "sample.rs",
                    "old_string": "fn alpha() {}",
                    "new_string": format!("fn alpha() {{{placeholder}}}")
                }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(res.is_error);
        assert!(res.content.contains("read_file"), "{}", res.content);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }

    #[tokio::test]
    async fn write_file_refuses_content_carrying_a_replay_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let file = root.join("new_file.rs");
        let writer = WriteFileTool::new(root, ReadCache::new());
        let legacy = "\n\n[tool argument clipped when replayed: middle omitted]\n\n";

        let res = writer
            .execute(
                "call_1",
                &json!({
                    "path": "new_file.rs",
                    "content": format!("fn a() {{{legacy}}}")
                }),
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(res.is_error);
        assert!(res.content.contains("read_file"), "{}", res.content);
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn patch_accepts_source_text_spelling_the_marker_escaped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let original = "const MARKER: &str = \"old\";\n";
        let file = root.join("sample.rs");
        std::fs::write(&file, original).unwrap();
        let cache = ReadCache::new();
        let reader = ReadFileTool::new(root.clone(), 10_000, cache.clone());
        let patcher = PatchTool::new(root, cache);
        let cancel = CancellationToken::new();

        let read_res = reader
            .execute("call_read", &json!({ "path": "sample.rs" }), &cancel)
            .await
            .unwrap();
        assert!(!read_res.is_error);

        let replacement = r#"const MARKER: &str = "\n\n[tool argument clipped when replayed: middle omitted]\n\n";"#;
        let patch_res = patcher
            .execute(
                "call_patch",
                &json!({
                    "path": "sample.rs",
                    "old_string": "const MARKER: &str = \"old\";",
                    "new_string": replacement
                }),
                &cancel,
            )
            .await
            .unwrap();

        assert!(!patch_res.is_error, "{}", patch_res.content);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("{replacement}\n")
        );
    }
}

sandboxed_tool!(ReadFileTool);
sandboxed_tool!(WriteFileTool);
sandboxed_tool!(PatchTool);
sandboxed_tool!(SearchFilesTool);
sandboxed_tool!(ListFilesTool);
