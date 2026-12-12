//! On-demand access to a session's image artifacts (`list_artifacts` / `view_artifact`).
//!
//! Artifacts are deliberately NOT part of the per-turn prompt: neither their pixels nor
//! an inventory of them is injected into every request. They sit in the session registry
//! (see [`crate::session::artifacts`]) and the model reaches them only by calling these
//! tools — `list_artifacts` returns metadata (ids, labels, paths, dimensions), and
//! `view_artifact` hands back one image's pixels for that turn alone, through the same
//! `ToolResult::images` path `view_image` uses. A file artifact is also just a path, so
//! `view_image` on that path reaches the same bytes.
//!
//! Registration is separate from `register_core_tools_*` because these tools need the
//! session store, which the core-tool registration does not carry; hosts register them
//! next to the memory tools, where the store and session id are already in hand.

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::error::HarnessError;
use crate::session::{
    decode_image_data_url, image_dimensions, list_session_artifacts, mime_for_image_path,
    ArtifactRecord, SessionStore,
};
use crate::traits::{Tool, ToolRegistry};
use crate::types::ToolResult;

/// Same budget as `view_image`: a screenshot fits, a 20 MB scan does not dominate a turn.
const MAX_ARTIFACT_BYTES: u64 = 8 * 1024 * 1024;

/// Register `list_artifacts` and `view_artifact` bound to one session's store.
pub async fn register_artifact_tools(
    registry: &Arc<dyn ToolRegistry>,
    store: Arc<dyn SessionStore>,
    session_id: impl Into<String>,
) -> Result<(), HarnessError> {
    let session_id = session_id.into();
    registry
        .register(Arc::new(ListArtifactsTool {
            store: store.clone(),
            session_id: session_id.clone(),
        }))
        .await?;
    registry
        .register(Arc::new(ViewArtifactTool { store, session_id }))
        .await
}

fn artifact_metadata(record: &ArtifactRecord) -> serde_json::Value {
    // `ArtifactRecord`'s own serialization already omits inline bytes (`data_url` is
    // skipped); this is the same shape, minus the session id the caller already knows.
    json!({
        "id": record.id,
        "kind": record.kind,
        "source": record.source,
        "label": record.label,
        "path": record.path,
        "mime": record.mime,
        "width": record.width,
        "height": record.height,
        "size_bytes": record.size_bytes,
        "tool_call_id": record.tool_call_id,
        "created_at": record.created_at.to_rfc3339(),
    })
}

/// List the session's screenshots and images (metadata only — no pixels are sent).
pub struct ListArtifactsTool {
    store: Arc<dyn SessionStore>,
    session_id: String,
}

#[async_trait]
impl Tool for ListArtifactsTool {
    fn name(&self) -> &str {
        "list_artifacts"
    }

    fn description(&self) -> &str {
        "List the screenshots and images recorded for this session: id, label, file path \
         when the image lives in a file, dimensions and size. Metadata only — no image \
         bytes are returned. Call this to find an image you (or the user) produced \
         earlier, then `view_artifact` (or `view_image` on the path) to actually see it. \
         Artifacts are never attached to a prompt automatically; they are fetched on \
         demand like this."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of artifacts to return, newest first (default 100, max 500)"
                }
            }
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let limit = arguments
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(100)
            .clamp(1, 500) as usize;

        let mut artifacts =
            match list_session_artifacts(self.store.as_ref(), &self.session_id).await {
                Ok(artifacts) => artifacts,
                Err(error) => {
                    return Ok(ToolResult::error(
                        call_id,
                        format!("could not list artifacts: {error}"),
                    ))
                }
            };
        // Newest first: the picture the user most likely means is the latest one.
        artifacts.reverse();
        let total = artifacts.len();
        artifacts.truncate(limit);

        let listed: Vec<serde_json::Value> = artifacts.iter().map(artifact_metadata).collect();
        Ok(ToolResult::success(
            call_id,
            format!(
                "{} image artifact(s) in this session ({} shown, newest first). \
                 Pass an id, path, or label to view_artifact to see one.\n{}",
                total,
                listed.len(),
                serde_json::to_string_pretty(&listed).unwrap_or_else(|_| "[]".to_string())
            ),
        ))
    }
}

/// Show one recorded artifact to the model: its pixels, for this turn only.
pub struct ViewArtifactTool {
    store: Arc<dyn SessionStore>,
    session_id: String,
}

fn arg_str<'a>(arguments: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    arguments
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn resolve_artifact<'a>(
    artifacts: &'a [ArtifactRecord],
    arguments: &serde_json::Value,
) -> Result<&'a ArtifactRecord, String> {
    if let Some(id) = arg_str(arguments, "id") {
        return artifacts
            .iter()
            .find(|artifact| artifact.id == id)
            .ok_or_else(|| {
                format!(
                    "no artifact with id '{id}'; call list_artifacts to see the ids in this session"
                )
            });
    }
    if let Some(path) = arg_str(arguments, "path") {
        return artifacts
            .iter()
            .find(|artifact| {
                artifact.path.as_deref() == Some(path)
                    || artifact
                        .path
                        .as_deref()
                        .is_some_and(|candidate| candidate.ends_with(path))
            })
            .ok_or_else(|| {
                format!(
                    "no artifact at path '{path}'; call list_artifacts to see the recorded paths"
                )
            });
    }
    if let Some(label) = arg_str(arguments, "label") {
        let exact: Vec<&ArtifactRecord> = artifacts
            .iter()
            .filter(|artifact| artifact.label == label)
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0]);
        }
        if exact.len() > 1 {
            return Err(format!(
                "label '{label}' matches {} artifacts; narrow it down with an id from list_artifacts",
                exact.len()
            ));
        }
        let partial: Vec<&ArtifactRecord> = artifacts
            .iter()
            .filter(|artifact| artifact.label.contains(label))
            .collect();
        return match partial.len() {
            1 => Ok(partial[0]),
            0 => Err(format!(
                "no artifact labelled '{label}'; call list_artifacts to see the labels in this session"
            )),
            count => Err(format!(
                "label '{label}' matches {count} artifacts; narrow it down with an id from list_artifacts"
            )),
        };
    }
    Err(
        "view_artifact needs one of: id, path, label (see list_artifacts for the values)"
            .to_string(),
    )
}

/// The data URL for one artifact: its stored inline pixels, or its file read off disk.
async fn artifact_data_url(record: &ArtifactRecord) -> Result<String, String> {
    if let Some(data_url) = &record.data_url {
        if decode_image_data_url(data_url).is_some() {
            return Ok(data_url.clone());
        }
        return Err(format!(
            "artifact '{}' has inline bytes that no longer decode",
            record.label
        ));
    }
    let Some(path) = &record.path else {
        return Err(format!(
            "artifact '{}' has neither inline bytes nor a file path",
            record.label
        ));
    };
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|error| format!("artifact file '{path}' cannot be read: {error}"))?;
    if metadata.len() > MAX_ARTIFACT_BYTES {
        return Err(format!(
            "artifact file '{path}' is too large to attach ({} bytes; limit is {} bytes)",
            metadata.len(),
            MAX_ARTIFACT_BYTES
        ));
    }
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|error| format!("artifact file '{path}' cannot be read: {error}"))?;
    let mime = sniff_image_mime(&bytes).unwrap_or_else(|| mime_for_image_path(path));
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

#[async_trait]
impl Tool for ViewArtifactTool {
    fn name(&self) -> &str {
        "view_artifact"
    }

    fn description(&self) -> &str {
        "Display one screenshot or image recorded for this session to yourself as pixels. \
         Pass the artifact's id, file path, or label — `list_artifacts` shows all three. \
         The image is attached for this turn only; it is not added to future prompts \
         automatically, so call this again whenever you need to see it again."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Artifact id from list_artifacts (preferred)"
                },
                "path": {
                    "type": "string",
                    "description": "File path of a file-backed artifact"
                },
                "label": {
                    "type": "string",
                    "description": "Artifact label (file name) from list_artifacts"
                }
            }
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        arguments: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let artifacts = match list_session_artifacts(self.store.as_ref(), &self.session_id).await {
            Ok(artifacts) => artifacts,
            Err(error) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("could not list artifacts: {error}"),
                ))
            }
        };
        let record = match resolve_artifact(&artifacts, arguments) {
            Ok(record) => record,
            Err(message) => return Ok(ToolResult::error(call_id, message)),
        };
        let data_url = match artifact_data_url(record).await {
            Ok(url) => url,
            Err(message) => return Ok(ToolResult::error(call_id, message)),
        };
        let (mime, bytes) =
            decode_image_data_url(&data_url).unwrap_or_else(|| (record.mime.clone(), Vec::new()));
        let (width, height) = match (record.width, record.height) {
            (Some(width), Some(height)) => (Some(width), Some(height)),
            _ => image_dimensions(&bytes, &mime),
        };
        let dimensions = match (width, height) {
            (Some(width), Some(height)) => format!("{width}x{height}, "),
            _ => String::new(),
        };
        Ok(ToolResult::success_with_images(
            call_id,
            format!(
                "Artifact '{}' ({mime}, {dimensions}{} bytes, from {}). The pixels follow \
                 in the next user message; call view_artifact again whenever you need to \
                 see it again.",
                record.label, record.size_bytes, record.source
            ),
            vec![data_url],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SessionStore, SqliteSessionStore};
    use serde_json::json;
    use std::sync::Arc;

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&[0, 0, 0, 13]);
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(&[7u8; 64]);
        bytes
    }

    async fn store_with_one_inline(session: &str) -> (Arc<dyn SessionStore>, ArtifactRecord) {
        let store = Arc::new(SqliteSessionStore::in_memory().expect("store"));
        store.ensure_session(session).await.expect("session");
        let url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png_bytes(320, 200))
        );
        let record = crate::session::extract_user_artifacts(session, &url)
            .into_iter()
            .next()
            .expect("one artifact");
        store.record_artifact(&record).await.expect("record");
        (store, record)
    }

    #[tokio::test]
    async fn list_artifacts_returns_metadata_without_pixels() {
        let (store, record) = store_with_one_inline("s1").await;
        let tool = ListArtifactsTool {
            store,
            session_id: "s1".to_string(),
        };
        let result = tool
            .execute("call_1", &json!({}), &CancellationToken::new())
            .await
            .expect("result");
        assert!(!result.is_error, "{}", result.content);
        assert!(
            !result.content.contains("base64,"),
            "the list must never carry pixels: {}",
            result.content
        );
        assert!(result.content.contains(&record.id));
        assert!(result.content.contains("320"));
    }

    #[tokio::test]
    async fn view_artifact_hands_back_the_pixels_by_id() {
        let (store, record) = store_with_one_inline("s1").await;
        let tool = ViewArtifactTool {
            store,
            session_id: "s1".to_string(),
        };
        let result = tool
            .execute(
                "call_2",
                &json!({ "id": record.id }),
                &CancellationToken::new(),
            )
            .await
            .expect("result");
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(result.images.len(), 1);
        assert!(result.images[0].starts_with("data:image/png;base64,"));
    }

    #[tokio::test]
    async fn view_artifact_unknown_id_is_a_guided_error() {
        let (store, _record) = store_with_one_inline("s1").await;
        let tool = ViewArtifactTool {
            store,
            session_id: "s1".to_string(),
        };
        let result = tool
            .execute(
                "call_3",
                &json!({ "id": "art_nope" }),
                &CancellationToken::new(),
            )
            .await
            .expect("result");
        assert!(result.is_error);
        assert!(
            result.content.contains("list_artifacts"),
            "{}",
            result.content
        );
        assert!(result.images.is_empty());
    }
}
