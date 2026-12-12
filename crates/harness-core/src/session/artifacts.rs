//! Image artifacts: screenshots and images a session produced or received, kept as
//! records beside the transcript so a UI can list, preview, and download them after the
//! fact — including after compaction has folded the messages that carried them.
//!
//! Two shapes exist. A *file* artifact points at bytes on disk (a `desktop_screenshot`
//! capture, a pasted screenshot the CLI saved before inlining it). An *inline* artifact
//! carries the `data:` URL itself (pixels a tool handed the model, or an attachment the
//! user sent), because those bytes exist nowhere else.
//!
//! Records are deduplicated per session on their content: the same screenshot pasted
//! twice, or read back with `view_image` after being attached, is one artifact.

use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::HarnessError;

/// One screenshot or image belonging to a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    /// Content-derived id (`art_<hash>`); the same artifact in the same session always
    /// carries the same id, which is what makes recording idempotent.
    pub id: String,
    pub session_id: String,
    /// `screenshot` or `image`.
    pub kind: String,
    /// What produced it: a tool name (`view_image`, `desktop_screenshot`, …) or
    /// `user_attachment` for something the user sent.
    pub source: String,
    /// Human-facing name (the file name when there is one).
    pub label: String,
    /// Absolute path when the bytes live in a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    pub size_bytes: u64,
    /// The tool call that produced it, when a tool did — the link the web UI uses to
    /// show the picture inside that call's drawer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Inline bytes for artifacts that exist only as a data URL. Never serialized to
    /// clients: the web server serves decoded bytes from the content route instead of
    /// shipping megabytes of base64 in a list payload.
    #[serde(default, skip)]
    pub data_url: Option<String>,
}

/// The dedupe identity of an artifact inside its session.
///
/// A file-backed artifact keys on path + size whether or not it also carries inline
/// pixels (a pasted screenshot the CLI saved, then read back with `view_image`, is one
/// artifact, not two). An inline-only artifact keys on its payload. Extending the file
/// in place changes its size, hence its key: an overwritten screenshot is a new artifact.
pub fn artifact_dedupe_key(record: &ArtifactRecord) -> String {
    let material = match &record.path {
        Some(path) => format!("file:{}:{}:{}", path, record.size_bytes, record.label),
        None => match &record.data_url {
            Some(data_url) => format!(
                "inline:{}:{}",
                record.mime,
                data_url.split(';').nth(1).unwrap_or(data_url.as_str())
            ),
            None => format!("bare:{}:{}", record.label, record.size_bytes),
        },
    };
    let mut hasher = Sha256::new();
    hasher.update(material.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn artifact_id(session_id: &str, dedupe_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session_id.as_bytes());
    hasher.update(b"|");
    hasher.update(dedupe_key.as_bytes());
    format!("art_{}", &format!("{:x}", hasher.finalize())[..32])
}

const IMAGE_EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];

/// Whether a path names an image file by extension.
pub fn is_image_path(path: &str) -> bool {
    let lower = path.trim().trim_matches('"').to_ascii_lowercase();
    IMAGE_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
}

/// The mime a path's extension claims. Callers that hold actual bytes should sniff them
/// instead (a renamed file must not be served under the wrong type); this is the label
/// for records extracted from text, where the bytes are not at hand.
pub fn mime_for_image_path(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".bmp") {
        "image/bmp"
    } else {
        "image/png"
    }
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        _ => "png",
    }
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn kind_for(source: &str, path: Option<&str>) -> &'static str {
    let haystack = format!(
        "{} {}",
        source.to_ascii_lowercase(),
        path.unwrap_or_default().to_ascii_lowercase()
    );
    if haystack.contains("screenshot") {
        "screenshot"
    } else {
        "image"
    }
}

/// Pixel dimensions read from the image header itself (PNG/GIF/JPEG/WebP-VP8X). `None`
/// when the format is not one of those or the header is truncated — dimensions are
/// display metadata, never worth failing a record over.
pub fn image_dimensions(bytes: &[u8], mime: &str) -> (Option<u32>, Option<u32>) {
    let be32 = |at: usize| -> Option<u32> {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    match mime {
        "image/png" => (be32(16), be32(20)),
        "image/gif" => {
            let w = bytes
                .get(6..8)
                .map(|b| u16::from_le_bytes([b[0], b[1]]) as u32);
            let h = bytes
                .get(8..10)
                .map(|b| u16::from_le_bytes([b[0], b[1]]) as u32);
            (w, h)
        }
        "image/jpeg" => jpeg_dimensions(bytes),
        "image/webp" if bytes.len() >= 30 && bytes.get(12..16) == Some(b"VP8X") => {
            let le24 = |at: usize| -> Option<u32> {
                bytes
                    .get(at..at + 3)
                    .map(|b| b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16)
            };
            (le24(24).map(|w| w + 1), le24(27).map(|h| h + 1))
        }
        _ => (None, None),
    }
}

fn jpeg_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    let mut i = 2usize;
    // A start-of-frame segment needs marker(2) + length(2) + precision(1) + height/width(4):
    // indices i..=i+6, so the walk stops when fewer than 7 bytes remain.
    while i + 7 <= bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        // Start-of-frame markers carry `height`/`width` right after the length.
        if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            let height = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
            return (Some(width), Some(height));
        }
        let seg_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if seg_len < 2 {
            break;
        }
        i += 2 + seg_len;
    }
    (None, None)
}

/// Decode a `data:<mime>;base64,<payload>` URL into `(mime, bytes)`. `None` when the URL
/// is not a base64 image data URL or the payload does not decode.
pub fn decode_image_data_url(data_url: &str) -> Option<(String, Vec<u8>)> {
    let rest = data_url.trim().strip_prefix("data:")?;
    let (mime, payload) = rest.split_once(";base64,")?;
    if !mime.starts_with("image/") {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .ok()?;
    Some((mime.to_string(), bytes))
}

/// A data URL found in message text. The mime is read back from the decoded bytes at
/// extraction time, so only the whole URL is kept here.
struct FoundImage {
    url: String,
}

/// Whole-line (or whitespace-delimited) image data URLs in `content`. The length floor
/// mirrors the transcript replay rule: prose quoting the `data:image/...` format is not
/// an attachment.
fn find_data_urls(content: &str) -> Vec<FoundImage> {
    let mut found = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find("data:image/") {
        let candidate = &rest[start..];
        let Some(semi) = candidate.find(';') else {
            break;
        };
        let Some(payload_start) = candidate[semi..].find(",") else {
            break;
        };
        let payload_start = semi + payload_start + 1;
        let payload_end = candidate[payload_start..]
            .find(|c: char| c.is_whitespace())
            .map(|end| payload_start + end)
            .unwrap_or(candidate.len());
        let payload = &candidate[payload_start..payload_end];
        if payload.len() >= 64 {
            found.push(FoundImage {
                url: candidate[..payload_end].to_string(),
            });
        }
        rest = &candidate[payload_end.max(1)..];
    }
    found
}

/// A `[image: 1920x1080 saved to /path]` marker: the path and dimensions the CLI paste
/// path stamps ahead of the pixels.
struct FoundMarker {
    path: String,
    width: Option<u32>,
    height: Option<u32>,
}

fn find_saved_markers(content: &str) -> Vec<FoundMarker> {
    let mut markers = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find("[image:") {
        let after = &rest[start + "[image:".len()..];
        let Some(end) = after.find(']') else { break };
        let inner = &after[..end];
        if let Some(marker_at) = inner.rfind("saved to ") {
            let path = inner[marker_at + "saved to ".len()..].trim().to_string();
            let dims = inner[..marker_at].trim();
            let (width, height) = match dims.split_once('x') {
                Some((w, h)) => (w.trim().parse::<u32>().ok(), h.trim().parse::<u32>().ok()),
                None => (None, None),
            };
            if !path.is_empty() {
                markers.push(FoundMarker {
                    path,
                    width,
                    height,
                });
            }
        }
        rest = &after[end + 1..];
    }
    markers
}

#[allow(clippy::too_many_arguments)]
fn build_record(
    session_id: &str,
    kind: &str,
    source: &str,
    label: String,
    path: Option<String>,
    mime: &str,
    width: Option<u32>,
    height: Option<u32>,
    size_bytes: u64,
    tool_call_id: Option<String>,
    data_url: Option<String>,
) -> ArtifactRecord {
    let mut record = ArtifactRecord {
        id: String::new(),
        session_id: session_id.to_string(),
        kind: kind.to_string(),
        source: source.to_string(),
        label,
        path,
        mime: mime.to_string(),
        width,
        height,
        size_bytes,
        tool_call_id,
        created_at: Utc::now(),
        data_url,
    };
    let dedupe = artifact_dedupe_key(&record);
    record.id = artifact_id(session_id, &dedupe);
    record
}

/// Artifacts a user attached to one message: inline pixels, their saved files, or both.
///
/// Markers and data URLs pair up in order (the paste path emits a marker then its
/// pixels); a marker with no pixel partner still records its file.
pub fn extract_user_artifacts(session_id: &str, content: &str) -> Vec<ArtifactRecord> {
    let images = find_data_urls(content);
    let markers = find_saved_markers(content);
    let mut records = Vec::new();

    for (index, image) in images.iter().enumerate() {
        let Some((mime, bytes)) = decode_image_data_url(&image.url) else {
            continue;
        };
        let (mut width, mut height) = image_dimensions(&bytes, &mime);
        let marker = markers.get(index);
        if let Some(marker) = marker {
            width = width.or(marker.width);
            height = height.or(marker.height);
        }
        let path = marker.map(|marker| marker.path.clone());
        let label = match &path {
            Some(path) => file_name(path),
            None => format!(
                "image-{}.{}",
                image.url_image_tag(),
                extension_for_mime(&mime)
            ),
        };
        records.push(build_record(
            session_id,
            kind_for("user_attachment", path.as_deref()),
            "user_attachment",
            label,
            path,
            &mime,
            width,
            height,
            bytes.len() as u64,
            None,
            Some(image.url.clone()),
        ));
    }

    // Saved files whose pixels were elided (an older transcript, a marker-only paste):
    // the file is the artifact.
    for marker in markers.iter().skip(images.len()) {
        records.push(build_record(
            session_id,
            kind_for("user_attachment", Some(&marker.path)),
            "user_attachment",
            file_name(&marker.path),
            Some(marker.path.clone()),
            mime_for_image_path(&marker.path),
            marker.width,
            marker.height,
            file_size(&marker.path),
            None,
            None,
        ));
    }

    records
}

trait ImageTag {
    fn url_image_tag(&self) -> String;
}

impl ImageTag for FoundImage {
    /// A short, stable tag for naming an inline image that has no file name.
    fn url_image_tag(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.url.as_bytes());
        format!("{:x}", hasher.finalize())[..8].to_string()
    }
}

/// Recursively collect `"path": "<image…>"` entries from a tool result's JSON — the
/// shape `desktop_screenshot` answers in (`{…, "data": {"path": …, "width": …}}`).
fn collect_json_image_paths(
    value: &serde_json::Value,
    out: &mut Vec<(String, Option<u32>, Option<u32>)>,
) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(path) = map.get("path").and_then(serde_json::Value::as_str) {
                if is_image_path(path) {
                    out.push((
                        path.to_string(),
                        map.get("width")
                            .and_then(serde_json::Value::as_u64)
                            .map(|w| w as u32),
                        map.get("height")
                            .and_then(serde_json::Value::as_u64)
                            .map(|h| h as u32),
                    ));
                }
            }
            for child in map.values() {
                collect_json_image_paths(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_json_image_paths(item, out);
            }
        }
        _ => {}
    }
}

fn argument_path(arguments: &serde_json::Value) -> Option<String> {
    ["path", "filePath", "filepath", "file"]
        .iter()
        .find_map(|key| arguments.get(*key).and_then(serde_json::Value::as_str))
        .map(str::to_string)
}

/// Artifacts one tool call produced: the pixels it returned (`view_image`), plus any
/// image file paths its JSON answer names (`desktop_screenshot`).
///
/// `images` are the data URLs the result carries before the agent moves them into the
/// conversation; `content` is the text the model (and transcript) sees.
pub fn extract_tool_artifacts(
    session_id: &str,
    tool_name: &str,
    tool_call_id: &str,
    arguments: &serde_json::Value,
    content: &str,
    images: &[String],
) -> Vec<ArtifactRecord> {
    let mut records = Vec::new();
    let arg_path = argument_path(arguments);
    let mut recorded_paths: Vec<String> = Vec::new();

    for data_url in images {
        let Some((mime, bytes)) = decode_image_data_url(data_url) else {
            continue;
        };
        let (width, height) = image_dimensions(&bytes, &mime);
        if let Some(path) = &arg_path {
            recorded_paths.push(path.clone());
        }
        records.push(build_record(
            session_id,
            kind_for(tool_name, arg_path.as_deref()),
            tool_name,
            match &arg_path {
                Some(path) => file_name(path),
                None => format!(
                    "image-{}.{}",
                    data_url_suffix(data_url),
                    extension_for_mime(&mime)
                ),
            },
            arg_path.clone(),
            &mime,
            width,
            height,
            bytes.len() as u64,
            Some(tool_call_id.to_string()),
            Some(data_url.clone()),
        ));
    }

    // File artifacts named in the result — and, when the answer is not JSON, the path
    // the call itself pointed at (a screenshot tool that only echoes text).
    let mut json_paths = Vec::new();
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(content) {
        collect_json_image_paths(&parsed, &mut json_paths);
    }
    let wants_arg_path_fallback =
        json_paths.is_empty() && tool_name.to_ascii_lowercase().contains("screenshot");
    if wants_arg_path_fallback {
        if let Some(path) = &arg_path {
            if is_image_path(path) {
                json_paths.push((path.clone(), None, None));
            }
        }
    }

    for (path, width, height) in json_paths {
        if recorded_paths.iter().any(|recorded| recorded == &path) {
            continue;
        }
        records.push(build_record(
            session_id,
            kind_for(tool_name, Some(&path)),
            tool_name,
            file_name(&path),
            Some(path.clone()),
            mime_for_image_path(&path),
            width,
            height,
            file_size(&path),
            Some(tool_call_id.to_string()),
            None,
        ));
    }

    records
}

/// On-disk size for a file artifact's dedupe key and display, `0` when the file is gone
/// (a backfill over a transcript whose screenshots have since been cleaned up).
fn file_size(path: &str) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// Every artifact of a session, backfilling the registry from the stored transcript on
/// first use: sessions (and pre-upgrade history) that predate live recording still get
/// their screenshots and attachments, including ones compaction folded out of replay.
///
/// The scan runs once per session (guarded by the store's backfill marker) and dedupes
/// against live records, so calling this on every list is one marker read after the
/// first. Nothing here enters a prompt: callers decide whether to show metadata (the
/// web UI, `list_artifacts`) or hand back one image's pixels (`view_artifact`).
pub async fn list_session_artifacts(
    store: &dyn crate::session::SessionStore,
    session_id: &str,
) -> Result<Vec<ArtifactRecord>, HarnessError> {
    if !store.artifacts_backfilled(session_id).await? {
        // A session with no row has no transcript to scan (and recording against a
        // missing session would fail its foreign key); its list is simply empty.
        if store.get(session_id).await.is_ok() {
            let replay = store.replay_transcript(session_id, usize::MAX).await?;
            for record in extract_transcript_artifacts(session_id, &replay.history) {
                if let Err(error) = store.record_artifact(&record).await {
                    tracing::warn!(
                        "artifact backfill for session '{session_id}' skipped '{}': {error}",
                        record.label
                    );
                }
            }
            store.mark_artifacts_backfilled(session_id).await?;
        }
    }
    store.list_artifacts(session_id).await
}

fn data_url_suffix(data_url: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data_url.as_bytes());
    format!("{:x}", hasher.finalize())[..8].to_string()
}

/// The artifacts a stored transcript already carries, for backfilling sessions that
/// predate the registry: user attachments from user rows, and tool artifacts from the
/// call/result pairs the transcript preserves.
pub fn extract_transcript_artifacts(
    session_id: &str,
    history: &[crate::session::StoredMessage],
) -> Vec<ArtifactRecord> {
    use std::collections::HashMap;

    let mut calls: HashMap<String, (String, serde_json::Value)> = HashMap::new();
    for stored in history {
        for call in &stored.message.tool_calls {
            calls.insert(call.id.clone(), (call.name.clone(), call.arguments.clone()));
        }
    }

    let mut records = Vec::new();
    for stored in history {
        let message = &stored.message;
        match message.role {
            crate::types::Role::User => {
                if let Some(content) = &message.content {
                    records.extend(extract_user_artifacts(session_id, content));
                }
            }
            crate::types::Role::Tool => {
                let Some(result) = &message.tool_result else {
                    continue;
                };
                let (name, arguments) = calls
                    .get(&result.call_id)
                    .cloned()
                    .unwrap_or_else(|| ("tool".to_string(), serde_json::Value::Null));
                let images: Vec<String> = result
                    .content
                    .lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with("data:image/") && line.contains(";base64,"))
                    .map(str::to_string)
                    .collect();
                records.extend(extract_tool_artifacts(
                    session_id,
                    &name,
                    &result.call_id,
                    &arguments,
                    &result.content,
                    &images,
                ));
            }
            _ => {}
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn png_data_url(width: u32, height: u32, fill: u8) -> String {
        // Minimal PNG: signature + IHDR chunk with the given dimensions. Enough for the
        // header readers; the artifact layer never decodes pixels.
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&[0, 0, 0, 13]);
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(&[fill; 64]);
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    }

    #[test]
    fn user_attachment_with_a_saved_marker_keeps_path_and_dimensions() {
        let url = png_data_url(800, 600, 7);
        let content =
            format!("[image: 1920x1080 saved to /home/u/.luna/screenshots/clip.png]\n{url}");
        let records = extract_user_artifacts("s1", &content);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.kind, "screenshot");
        assert_eq!(record.source, "user_attachment");
        assert_eq!(record.label, "clip.png");
        assert_eq!(
            record.path.as_deref(),
            Some("/home/u/.luna/screenshots/clip.png")
        );
        assert_eq!(record.width, Some(800), "the header wins over the marker");
        assert_eq!(record.height, Some(600));
        assert!(record.size_bytes > 64);
        assert!(record.data_url.is_some());
    }

    #[test]
    fn a_bare_data_url_is_an_unnamed_image_and_prose_is_not_an_attachment() {
        let url = png_data_url(10, 10, 3);
        let records = extract_user_artifacts("s1", &format!("look:\n{url}\ndone"));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, "image");
        assert!(records[0].label.starts_with("image-"));
        assert!(records[0].path.is_none());

        let prose = extract_user_artifacts("s1", "the format is data:image/png;base64,... ok");
        assert!(prose.is_empty(), "a quoted format string is not pixels");
    }

    #[test]
    fn the_same_pixels_get_the_same_id() {
        let url = png_data_url(4, 4, 9);
        let first = extract_user_artifacts("s1", &url)[0].clone();
        let second = extract_user_artifacts("s1", &format!("again {url}"))[0].clone();
        assert_eq!(first.id, second.id);
        let other_session = extract_user_artifacts("s2", &url)[0].clone();
        assert_ne!(first.id, other_session.id);
    }

    #[test]
    fn view_image_pixels_record_with_the_argument_path() {
        let url = png_data_url(640, 480, 1);
        let records = extract_tool_artifacts(
            "s1",
            "view_image",
            "call_1",
            &json!({ "path": "assets/shot.png" }),
            "Attached 'shot.png' (image/png, 100 bytes) to the conversation as an image.",
            &[url],
        );
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, "image");
        assert_eq!(records[0].label, "shot.png");
        assert_eq!(records[0].tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(
            (records[0].width, records[0].height),
            (Some(640), Some(480))
        );
    }

    #[test]
    fn a_screenshot_answer_records_its_file_and_dimensions() {
        // The desktop envelope: {"ok":true,"command":"screenshot","data":{…}}.
        let content = json!({
            "ok": true,
            "command": "screenshot",
            "data": {
                "path": "/tmp/luna-screenshot-42.png",
                "width": 1920,
                "height": 1080,
                "target": "screen"
            }
        })
        .to_string();
        let records = extract_tool_artifacts(
            "s1",
            "desktop_screenshot",
            "call_2",
            &json!({ "app": "Firefox" }),
            &content,
            &[],
        );
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, "screenshot");
        assert_eq!(
            records[0].path.as_deref(),
            Some("/tmp/luna-screenshot-42.png")
        );
        assert_eq!(
            (records[0].width, records[0].height),
            (Some(1920), Some(1080))
        );
    }

    #[test]
    fn jpeg_and_gif_headers_yield_dimensions() {
        // SOI + APP0 len + SOF0 segment: FF C0, len, precision, height, width.
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 8];
        jpeg.extend_from_slice(&480u16.to_be_bytes());
        jpeg.extend_from_slice(&640u16.to_be_bytes());
        assert_eq!(
            image_dimensions(&jpeg, "image/jpeg"),
            (Some(640), Some(480))
        );

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&200u16.to_le_bytes());
        assert_eq!(image_dimensions(&gif, "image/gif"), (Some(320), Some(200)));
    }

    #[test]
    fn a_non_image_path_is_not_an_artifact() {
        assert!(!is_image_path("/tmp/notes.txt"));
        assert!(!is_image_path("/tmp/archive"));
        assert!(is_image_path("/tmp/Shot.JPEG"));
    }
}
