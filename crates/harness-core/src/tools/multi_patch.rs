//! Atomic multi-edit find-and-replace tool (`multi_patch`).
//!
//! Applies an ordered batch of `{ old_string, new_string, replace_all? }` edits to a single file
//! in memory and writes the result only if every edit succeeds. Because edits are evaluated
//! sequentially against the working buffer, later edits can match text produced by earlier ones,
//! while any missing or ambiguous match aborts the entire batch without touching disk.

use async_trait::async_trait;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use super::fs::{
    apply_single_patch, replay_marker_refusal, write_file_atomic, ReadCache, SinglePatchError,
};
use super::lsp::LspManager;
use super::sandbox::Sandbox;
use crate::approval::{unified_diff, ToolPreview};
use crate::error::HarnessError;
use crate::traits::Tool;
use crate::types::ToolResult;

/// Maximum number of edits accepted in one `multi_patch` call to keep previews and errors readable.
pub const MAX_MULTI_PATCH_EDITS: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct PatchEdit<'a> {
    pub index: usize,
    pub old_string: &'a str,
    pub new_string: &'a str,
    pub replace_all: bool,
}

pub struct MultiPatchTool {
    workspace_root: PathBuf,
    extra_roots: Vec<PathBuf>,
    read_cache: ReadCache,
    lsp: Option<Arc<LspManager>>,
}

impl MultiPatchTool {
    pub fn new(workspace_root: PathBuf, read_cache: ReadCache) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
            read_cache,
            lsp: None,
        }
    }

    pub fn with_extra_roots(mut self, extra_roots: Vec<PathBuf>) -> Self {
        self.extra_roots = extra_roots;
        self
    }

    pub fn with_lsp(mut self, lsp: Arc<LspManager>) -> Self {
        self.lsp = Some(lsp);
        self
    }

    fn sandbox(&self) -> Sandbox {
        Sandbox::with_extra_roots(self.workspace_root.clone(), self.extra_roots.clone())
    }
}

fn parse_edits<'a>(args: &'a serde_json::Value) -> Result<Vec<PatchEdit<'a>>, String> {
    let raw_edits = args
        .get("edits")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Missing required array argument 'edits'".to_string())?;

    if raw_edits.is_empty() {
        return Err("'edits' must contain at least one edit object".to_string());
    }
    if raw_edits.len() > MAX_MULTI_PATCH_EDITS {
        return Err(format!(
            "'edits' exceeds maximum batch size of {MAX_MULTI_PATCH_EDITS} (got {})",
            raw_edits.len()
        ));
    }

    let mut edits = Vec::with_capacity(raw_edits.len());
    for (index, item) in raw_edits.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("edits[{index}] must be an object"))?;
        let old_string = obj
            .get("old_string")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("edits[{index}] is missing string field 'old_string'"))?;
        let new_string = obj
            .get("new_string")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("edits[{index}] is missing string field 'new_string'"))?;
        let replace_all = obj
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if let Some(marker) = crate::session::find_replay_marker(new_string) {
            return Err(replay_marker_refusal(
                &format!("edits[{index}].new_string"),
                marker,
            ));
        }
        if let Some(marker) = crate::session::find_replay_marker(old_string) {
            return Err(replay_marker_refusal(
                &format!("edits[{index}].old_string"),
                marker,
            ));
        }

        edits.push(PatchEdit {
            index,
            old_string,
            new_string,
            replace_all,
        });
    }

    Ok(edits)
}

fn apply_edit_batch(
    current: &str,
    path_str: &str,
    edits: &[PatchEdit<'_>],
) -> Result<(String, usize), String> {
    let mut working = current.to_string();
    let mut total_replacements = 0usize;
    for edit in edits {
        match apply_single_patch(&working, edit.old_string, edit.new_string, edit.replace_all) {
            Ok((next, count)) => {
                working = next;
                total_replacements += count;
            }
            Err(SinglePatchError::NotFound) => {
                return Err(format!(
                    "edits[{}].old_string not found in '{}' — no edits were applied",
                    edit.index, path_str
                ));
            }
            Err(SinglePatchError::Ambiguous(count)) => {
                return Err(format!(
                    "edits[{}].old_string matched {} times in '{}'; include more context or set replace_all: true — no edits were applied",
                    edit.index, count, path_str
                ));
            }
        }
    }
    Ok((working, total_replacements))
}

#[async_trait]
impl Tool for MultiPatchTool {
    fn name(&self) -> &str {
        "multi_patch"
    }

    fn description(&self) -> &str {
        "Apply multiple targeted find-and-replace edits to one file atomically in a single call. Edits run sequentially in memory; if any edit fails to match uniquely, the file is left unchanged. Prefer this over multiple sequential patch calls on the same file."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to file to edit"
                },
                "edits": {
                    "type": "array",
                    "description": "Ordered list of find-and-replace edits to apply atomically",
                    "minItems": 1,
                    "maxItems": MAX_MULTI_PATCH_EDITS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_string": {
                                "type": "string",
                                "description": "Exact text to find and replace. Include 2-4 lines of unique surrounding context."
                            },
                            "new_string": {
                                "type": "string",
                                "description": "Replacement text"
                            },
                            "replace_all": {
                                "type": "boolean",
                                "description": "Replace all occurrences of old_string (default: false)"
                            }
                        },
                        "required": ["old_string", "new_string"]
                    }
                }
            },
            "required": ["path", "edits"]
        })
    }

    fn is_mutating(&self) -> bool {
        true
    }

    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        let path = args.get("path").and_then(|p| p.as_str())?;
        let edits = parse_edits(args).ok()?;
        let resolved = self.sandbox().resolve(path).ok()?;
        let current = std::fs::read_to_string(&resolved).ok()?;
        let (patched, _) = apply_edit_batch(&current, path, &edits).ok()?;
        Some(ToolPreview {
            target: Some(path.to_string()),
            diff: Some(unified_diff(&current, &patched, path)),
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

        let edits = match parse_edits(args) {
            Ok(edits) => edits,
            Err(err) => return Ok(ToolResult::error(call_id, err)),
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

        let current = match tokio::fs::read_to_string(&resolved).await {
            Ok(c) => c,
            Err(e) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Failed to read file: {}", e),
                ))
            }
        };

        let (patched, replacements) = match apply_edit_batch(&current, path_str, &edits) {
            Ok(result) => result,
            Err(err) => return Ok(ToolResult::error(call_id, err)),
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

        let mut message = format!(
            "Successfully applied {} edit(s) ({} replacement(s)) to '{}'",
            edits.len(),
            replacements,
            path_str
        );
        if let Some(lsp) = &self.lsp {
            if let Some(diag_block) = lsp.diagnostics_after_edit(&resolved, cancel_token).await {
                message.push_str(&diag_block);
            }
        }

        Ok(ToolResult::success(call_id, message))
    }
}
