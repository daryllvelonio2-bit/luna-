//! LSP manager and read-only `lsp` tool providing semantic navigation and diagnostics-after-edit.
//!
//! Uses real stdio language servers (auto-detected or configured via `tools.lsp.servers`) when
//! installed, and transparently falls back to the structural analyzer in [`fallback`] when no
//! language server binary is available. Every response declares its `source` (`lsp:<cmd>` or
//! `structural-fallback`).

pub mod client;
pub mod fallback;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::config::{LspServerConfig, LspSettings};
use crate::error::HarnessError;
use crate::tools::sandbox::Sandbox;
use crate::traits::Tool;
use crate::types::ToolResult;

pub use client::{DiagnosticItem, LspClient};

/// Maximum diagnostics lines appended after a file edit to stay concise.
const MAX_AFTER_EDIT_DIAGNOSTICS: usize = 20;

/// Maximum results returned by `references` or `workspace_symbol`.
const MAX_QUERY_RESULTS: usize = 100;

/// Built-in default LSP server candidates when no config override exists.
fn default_server_for_ext(
    ext: &str,
) -> Option<(&'static str, &'static [&'static str], &'static str)> {
    match ext {
        "rs" => Some(("rust-analyzer", &[], "rust")),
        "ts" | "tsx" => Some(("typescript-language-server", &["--stdio"], "typescript")),
        "js" | "jsx" | "mjs" | "cjs" => {
            Some(("typescript-language-server", &["--stdio"], "javascript"))
        }
        "py" | "pyi" => Some(("pyright-langserver", &["--stdio"], "python")),
        "go" => Some(("gopls", &[], "go")),
        "c" | "h" => Some(("clangd", &[], "c")),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some(("clangd", &[], "cpp")),
        "zig" => Some(("zls", &[], "zig")),
        _ => None,
    }
}

fn find_executable_in_path(program: &str) -> Option<PathBuf> {
    let candidate = Path::new(program);
    if candidate.is_absolute() && candidate.is_file() {
        return Some(candidate.to_path_buf());
    }
    #[cfg(windows)]
    let exts: Vec<String> = if candidate.extension().is_none() {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .filter(|ext| !ext.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(program);
        if full.is_file() {
            return Some(full);
        }
        #[cfg(windows)]
        for ext in &exts {
            let with_ext = dir.join(format!("{program}{ext}"));
            if with_ext.is_file() {
                return Some(with_ext);
            }
        }
    }
    None
}

/// Manages lazily spawned language servers for one workspace session.
pub struct LspManager {
    workspace_root: PathBuf,
    settings: LspSettings,
    /// Keyed by server command string so e.g. `.ts` and `.js` share one server process.
    clients: Mutex<HashMap<String, Arc<LspClient>>>,
}

impl LspManager {
    pub fn new(workspace_root: PathBuf, settings: LspSettings) -> Arc<Self> {
        Arc::new(Self {
            workspace_root,
            settings,
            clients: Mutex::new(HashMap::new()),
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.settings.enabled
    }

    fn resolve_server(&self, path: &Path) -> Option<(String, Vec<String>, String)> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())?
            .to_ascii_lowercase();
        if let Some(LspServerConfig {
            command,
            args,
            language_id,
        }) = self.settings.servers.get(&ext)
        {
            let resolved = find_executable_in_path(command)?;
            let lang = language_id.clone().unwrap_or_else(|| ext.clone());
            return Some((resolved.to_string_lossy().into_owned(), args.clone(), lang));
        }
        let (cmd, args, lang) = default_server_for_ext(&ext)?;
        let resolved = find_executable_in_path(cmd)?;
        Some((
            resolved.to_string_lossy().into_owned(),
            args.iter().map(|s| s.to_string()).collect(),
            lang.to_string(),
        ))
    }

    async fn get_or_start_client(
        &self,
        command: &str,
        args: &[String],
    ) -> Result<Arc<LspClient>, HarnessError> {
        let mut guard = self.clients.lock().await;
        if let Some(existing) = guard.get(command) {
            return Ok(existing.clone());
        }
        let client = LspClient::spawn(
            command,
            args,
            &self.workspace_root,
            self.settings.request_timeout_secs,
        )
        .await?;
        guard.insert(command.to_string(), client.clone());
        Ok(client)
    }

    /// Run diagnostics right after a file mutation (`write_file`, `patch`, `multi_patch`).
    /// Returns `Some("\n\n[diagnostics ...]")` only when errors or warnings are found.
    pub async fn diagnostics_after_edit(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Option<String> {
        if !self.settings.enabled || !self.settings.diagnostics_after_edit {
            return None;
        }
        let (source, items) = self.collect_diagnostics(path, Some(cancel)).await;
        if items.is_empty() {
            return None;
        }
        let total = items.len();
        let mut out = format!("\n\n[diagnostics ({source}): {total} issue(s)]");
        for item in items.iter().take(MAX_AFTER_EDIT_DIAGNOSTICS) {
            let code_suffix = item
                .code
                .as_deref()
                .map(|c| format!(" [{c}]"))
                .unwrap_or_default();
            out.push_str(&format!(
                "\n- {}:{}: {} {}{}",
                item.line, item.character, item.severity, item.message, code_suffix
            ));
        }
        if total > MAX_AFTER_EDIT_DIAGNOSTICS {
            out.push_str(&format!(
                "\n- ... {} more diagnostic(s) omitted (call lsp action=\"diagnostics\" to inspect)",
                total - MAX_AFTER_EDIT_DIAGNOSTICS
            ));
        }
        Some(out)
    }

    async fn collect_diagnostics(
        &self,
        path: &Path,
        cancel: Option<&CancellationToken>,
    ) -> (String, Vec<DiagnosticItem>) {
        let Ok(content) = tokio::fs::read_to_string(path).await else {
            return ("unavailable".to_string(), Vec::new());
        };
        if let Some((cmd, args, lang)) = self.resolve_server(path) {
            if let Ok(client) = self.get_or_start_client(&cmd, &args).await {
                if let Ok((uri, changed, before_seq)) =
                    client.sync_document_tracked(path, &lang, &content).await
                {
                    let items = client
                        .diagnostics_for(
                            &uri,
                            changed,
                            before_seq,
                            Duration::from_secs(self.settings.diagnostic_timeout_secs.max(1)),
                            cancel,
                        )
                        .await;
                    return (format!("lsp:{cmd}"), items);
                }
            }
        }
        (
            "structural-fallback".to_string(),
            fallback::structural_diagnostics(path, &content),
        )
    }
}

/// Read-only semantic navigation and diagnostics tool (`lsp`).
pub struct LspTool {
    workspace_root: PathBuf,
    extra_roots: Vec<PathBuf>,
    manager: Arc<LspManager>,
}

impl LspTool {
    pub fn new(workspace_root: PathBuf, manager: Arc<LspManager>) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
            manager,
        }
    }

    pub fn with_extra_roots(mut self, extra_roots: Vec<PathBuf>) -> Self {
        self.extra_roots = extra_roots;
        self
    }

    fn sandbox(&self) -> Sandbox {
        Sandbox::with_extra_roots(self.workspace_root.clone(), self.extra_roots.clone())
    }
}

#[async_trait]
impl Tool for LspTool {
    fn name(&self) -> &str {
        "lsp"
    }

    fn description(&self) -> &str {
        "Semantic code navigation and diagnostics via Language Server Protocol (with structural AST fallback when no language server is installed). Actions: 'symbols' (file outline), 'definition' (go-to-definition), 'references' (find-references), 'hover' (type/doc info), 'diagnostics' (errors/warnings), 'workspace_symbol' (search declarations across workspace)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["symbols", "definition", "references", "hover", "diagnostics", "workspace_symbol"],
                    "description": "Semantic query to execute"
                },
                "path": {
                    "type": "string",
                    "description": "File path (required for symbols, definition, references, hover, diagnostics)"
                },
                "line": {
                    "type": "integer",
                    "description": "1-indexed line number (required for definition, references, hover)"
                },
                "character": {
                    "type": "integer",
                    "description": "1-indexed column number (required for definition, references, hover)"
                },
                "query": {
                    "type": "string",
                    "description": "Search query for workspace_symbol"
                },
                "include_declaration": {
                    "type": "boolean",
                    "description": "Include declaration site in references (default: true)"
                }
            },
            "required": ["action"]
        })
    }

    fn is_mutating(&self) -> bool {
        false
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        if !self.manager.is_enabled() {
            return Ok(ToolResult::error(
                call_id,
                "LSP is disabled in configuration (tools.lsp.enabled = false)",
            ));
        }
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Ok(ToolResult::error(
                call_id,
                "Missing required argument 'action'",
            ));
        };

        if action == "workspace_symbol" {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            return self
                .handle_workspace_symbol(call_id, query, cancel_token)
                .await;
        }

        let Some(path_str) = args.get("path").and_then(Value::as_str) else {
            return Ok(ToolResult::error(
                call_id,
                format!("Action '{action}' requires argument 'path'"),
            ));
        };
        let resolved = match self.sandbox().resolve(path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult::error(call_id, e)),
        };
        let content = match tokio::fs::read_to_string(&resolved).await {
            Ok(c) => c,
            Err(e) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Failed to read '{path_str}': {e}"),
                ));
            }
        };

        match action {
            "diagnostics" => {
                let (source, items) = self
                    .manager
                    .collect_diagnostics(&resolved, Some(cancel_token))
                    .await;
                let payload = json!({ "source": source, "path": path_str, "diagnostics": items });
                Ok(ToolResult::success(
                    call_id,
                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                ))
            }
            "symbols" => {
                if let Some((cmd, srv_args, lang)) = self.manager.resolve_server(&resolved) {
                    if let Ok(client) = self.manager.get_or_start_client(&cmd, &srv_args).await {
                        if let Ok(uri) = client.sync_document(&resolved, &lang, &content).await {
                            if let Ok(raw) = client
                                .request(
                                    "textDocument/documentSymbol",
                                    json!({ "textDocument": { "uri": uri } }),
                                    Some(cancel_token),
                                )
                                .await
                            {
                                let payload = json!({
                                    "source": format!("lsp:{cmd}"),
                                    "path": path_str,
                                    "symbols": raw,
                                });
                                return Ok(ToolResult::success(
                                    call_id,
                                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                                ));
                            }
                        }
                    }
                }
                let symbols = fallback::extract_symbols(&resolved, &content);
                let payload = json!({
                    "source": "structural-fallback",
                    "path": path_str,
                    "symbols": symbols,
                });
                Ok(ToolResult::success(
                    call_id,
                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                ))
            }
            "definition" | "references" | "hover" => {
                let Some(line) = args.get("line").and_then(Value::as_u64).map(|n| n as usize)
                else {
                    return Ok(ToolResult::error(
                        call_id,
                        format!("Action '{action}' requires 1-indexed integer argument 'line'"),
                    ));
                };
                let Some(character) = args
                    .get("character")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                else {
                    return Ok(ToolResult::error(
                        call_id,
                        format!(
                            "Action '{action}' requires 1-indexed integer argument 'character'"
                        ),
                    ));
                };
                let include_declaration = args
                    .get("include_declaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                self.handle_position_query(
                    call_id,
                    action,
                    path_str,
                    &resolved,
                    &content,
                    line,
                    character,
                    include_declaration,
                    cancel_token,
                )
                .await
            }
            other => Ok(ToolResult::error(
                call_id,
                format!("Unknown lsp action '{other}'"),
            )),
        }
    }
}

impl LspTool {
    #[allow(clippy::too_many_arguments)]
    async fn handle_position_query(
        &self,
        call_id: &str,
        action: &str,
        path_str: &str,
        resolved: &Path,
        content: &str,
        line: usize,
        character: usize,
        include_declaration: bool,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let lsp_line = line.saturating_sub(1);
        let lsp_char = character.saturating_sub(1);

        if let Some((cmd, srv_args, lang)) = self.manager.resolve_server(resolved) {
            if let Ok(client) = self.manager.get_or_start_client(&cmd, &srv_args).await {
                if let Ok(uri) = client.sync_document(resolved, &lang, content).await {
                    let (method, params) = match action {
                        "definition" => (
                            "textDocument/definition",
                            json!({
                                "textDocument": { "uri": uri },
                                "position": { "line": lsp_line, "character": lsp_char }
                            }),
                        ),
                        "references" => (
                            "textDocument/references",
                            json!({
                                "textDocument": { "uri": uri },
                                "position": { "line": lsp_line, "character": lsp_char },
                                "context": { "includeDeclaration": include_declaration }
                            }),
                        ),
                        _ => (
                            "textDocument/hover",
                            json!({
                                "textDocument": { "uri": uri },
                                "position": { "line": lsp_line, "character": lsp_char }
                            }),
                        ),
                    };
                    if let Ok(raw) = client.request(method, params, Some(cancel_token)).await {
                        let payload = json!({
                            "source": format!("lsp:{cmd}"),
                            "action": action,
                            "path": path_str,
                            "result": raw,
                        });
                        return Ok(ToolResult::success(
                            call_id,
                            serde_json::to_string_pretty(&payload).unwrap_or_default(),
                        ));
                    }
                }
            }
        }

        // Structural fallback when no LSP server is available.
        let Some(ident) = fallback::ident_at(content, line, character) else {
            return Ok(ToolResult::success(
                call_id,
                serde_json::to_string_pretty(&json!({
                    "source": "structural-fallback",
                    "action": action,
                    "result": [],
                    "note": "No identifier found at the requested position",
                }))
                .unwrap_or_default(),
            ));
        };

        let result = match action {
            "definition" => {
                let defs = fallback::find_definitions(&self.workspace_root, &ident);
                json!({ "source": "structural-fallback", "symbol": ident, "locations": defs })
            }
            "references" => {
                let refs =
                    fallback::find_references(&self.workspace_root, &ident, MAX_QUERY_RESULTS);
                json!({ "source": "structural-fallback", "symbol": ident, "locations": refs })
            }
            _ => {
                let defs = fallback::find_definitions(&self.workspace_root, &ident);
                json!({
                    "source": "structural-fallback",
                    "symbol": ident,
                    "definitions": defs,
                    "note": "No language server installed; returning declaration sites instead of inferred types",
                })
            }
        };
        Ok(ToolResult::success(
            call_id,
            serde_json::to_string_pretty(&result).unwrap_or_default(),
        ))
    }

    async fn handle_workspace_symbol(
        &self,
        call_id: &str,
        query: &str,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        // Reuse any already-running LSP client first without cold-starting one just for a search.
        let active = {
            let guard = self.manager.clients.lock().await;
            guard.values().next().cloned()
        };
        if let Some(client) = active {
            if let Ok(raw) = client
                .request(
                    "workspace/symbol",
                    json!({ "query": query }),
                    Some(cancel_token),
                )
                .await
            {
                let payload = json!({
                    "source": format!("lsp:{}", client.command()),
                    "query": query,
                    "symbols": raw,
                });
                return Ok(ToolResult::success(
                    call_id,
                    serde_json::to_string_pretty(&payload).unwrap_or_default(),
                ));
            }
        }
        let symbols = fallback::workspace_symbols(&self.workspace_root, query, MAX_QUERY_RESULTS);
        let payload = json!({
            "source": "structural-fallback",
            "query": query,
            "symbols": symbols,
        });
        Ok(ToolResult::success(
            call_id,
            serde_json::to_string_pretty(&payload).unwrap_or_default(),
        ))
    }
}
