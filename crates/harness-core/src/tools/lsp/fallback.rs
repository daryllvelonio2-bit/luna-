//! Lightweight structural AST-style fallback when no external LSP server binary is installed.
//!
//! Covers Rust, TypeScript/JavaScript, Python, Go, and C/C++ with:
//! - Symbol outline extraction (`symbols`) with 1-indexed line/column spans
//! - Workspace-wide definition lookup (`definition`, `workspace_symbol`)
//! - Comment/string-aware identifier reference search (`references`)
//! - Delimiter balance diagnostics (`diagnostics`)

use std::path::Path;

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use super::client::DiagnosticItem;

/// Maximum files scanned during fallback workspace symbol / reference lookups.
const MAX_FALLBACK_FILES: usize = 1_000;

/// Maximum individual file size scanned by fallback (bytes).
const MAX_FALLBACK_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SymbolEntry {
    pub name: String,
    pub kind: String,
    pub path: String,
    /// 1-indexed line number.
    pub line: usize,
    /// 1-indexed column number.
    pub character: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocationEntry {
    pub path: String,
    /// 1-indexed line number.
    pub line: usize,
    /// 1-indexed column number.
    pub character: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Extract structural symbol declarations from a source file.
pub fn extract_symbols(path: &Path, content: &str) -> Vec<SymbolEntry> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let display_path = path.to_string_lossy().into_owned();
    let mut symbols = Vec::new();
    let mut current_container: Option<String> = None;
    let mut brace_depth = 0isize;
    let mut container_depth: Option<isize> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }

        if let Some((kind, name)) = match_declaration(&ext, trimmed) {
            let col = raw_line.find(&name).unwrap_or(0) + 1;
            let container = if matches!(kind, "method") || (brace_depth > 0 && kind == "fn") {
                current_container.clone()
            } else {
                None
            };
            if matches!(
                kind,
                "struct" | "enum" | "trait" | "impl" | "class" | "interface"
            ) {
                current_container = Some(name.clone());
                container_depth = Some(brace_depth);
            }
            symbols.push(SymbolEntry {
                name,
                kind: kind.to_string(),
                path: display_path.clone(),
                line: line_no,
                character: col,
                container,
            });
        }

        let code = strip_line_strings_and_comments(&ext, raw_line);
        for ch in code.chars() {
            if ch == '{' {
                brace_depth += 1;
            } else if ch == '}' {
                brace_depth = (brace_depth - 1).max(0);
                if container_depth.is_some_and(|d| brace_depth <= d) {
                    current_container = None;
                    container_depth = None;
                }
            }
        }
    }
    symbols
}

fn match_declaration(ext: &str, trimmed: &str) -> Option<(&'static str, String)> {
    match ext {
        "rs" => match_rust_decl(trimmed),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => match_ts_decl(trimmed),
        "py" | "pyi" => match_py_decl(trimmed),
        "go" => match_go_decl(trimmed),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => match_c_decl(trimmed),
        _ => match_rust_decl(trimmed)
            .or_else(|| match_ts_decl(trimmed))
            .or_else(|| match_py_decl(trimmed)),
    }
}

fn take_ident(s: &str) -> Option<String> {
    let mut chars = s.chars().peekable();
    let first = *chars.peek()?;
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return None;
    }
    let name: String = chars
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
        .collect();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn strip_rust_vis(mut s: &str) -> &str {
    loop {
        if let Some(rest) = s.strip_prefix("pub(") {
            if let Some(end) = rest.find(')') {
                s = rest[end + 1..].trim_start();
                continue;
            }
        }
        if let Some(rest) = s.strip_prefix("pub ") {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix("async ") {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix("unsafe ") {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix("const ") {
            // Only strip `const` when followed by `fn` so `const FOO` stays a const declaration.
            if rest.trim_start().starts_with("fn ") {
                s = rest.trim_start();
                continue;
            }
        }
        if let Some(rest) = s.strip_prefix("default ") {
            s = rest.trim_start();
            continue;
        }
        return s;
    }
}

fn match_rust_decl(trimmed: &str) -> Option<(&'static str, String)> {
    let s = strip_rust_vis(trimmed);
    for (kw, kind) in [
        ("fn ", "fn"),
        ("struct ", "struct"),
        ("enum ", "enum"),
        ("trait ", "trait"),
        ("type ", "type"),
        ("const ", "const"),
        ("static ", "static"),
        ("mod ", "module"),
    ] {
        if let Some(rest) = s.strip_prefix(kw) {
            return take_ident(rest.trim_start()).map(|n| (kind, n));
        }
    }
    if let Some(rest) = s.strip_prefix("impl") {
        let rest = rest.trim_start();
        if rest.is_empty()
            || rest.starts_with('<')
            || rest.starts_with(' ')
            || s.starts_with("impl ")
        {
            let without_generics = skip_leading_generics(rest);
            // `impl Trait for Type` -> record `Type`
            if let Some(idx) = without_generics.find(" for ") {
                if let Some(name) = take_ident(without_generics[idx + 5..].trim_start()) {
                    return Some(("impl", name));
                }
            }
            return take_ident(without_generics.trim_start()).map(|n| ("impl", n));
        }
    }
    None
}

fn skip_leading_generics(s: &str) -> &str {
    let s = s.trim_start();
    if !s.starts_with('<') {
        return s;
    }
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        if ch == '<' {
            depth += 1;
        } else if ch == '>' {
            depth -= 1;
            if depth == 0 {
                return s[idx + 1..].trim_start();
            }
        }
    }
    s
}

fn match_ts_decl(trimmed: &str) -> Option<(&'static str, String)> {
    let mut s = trimmed;
    for prefix in ["export ", "default ", "declare ", "async ", "abstract "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
        }
    }
    for (kw, kind) in [
        ("function ", "fn"),
        ("class ", "class"),
        ("interface ", "interface"),
        ("type ", "type"),
        ("enum ", "enum"),
        ("const ", "const"),
    ] {
        if let Some(rest) = s.strip_prefix(kw) {
            return take_ident(rest.trim_start()).map(|n| (kind, n));
        }
    }
    None
}

fn match_py_decl(trimmed: &str) -> Option<(&'static str, String)> {
    let s = trimmed
        .strip_prefix("async ")
        .unwrap_or(trimmed)
        .trim_start();
    if let Some(rest) = s.strip_prefix("def ") {
        return take_ident(rest.trim_start()).map(|n| ("fn", n));
    }
    if let Some(rest) = s.strip_prefix("class ") {
        return take_ident(rest.trim_start()).map(|n| ("class", n));
    }
    None
}

fn match_go_decl(trimmed: &str) -> Option<(&'static str, String)> {
    if let Some(rest) = trimmed.strip_prefix("func ") {
        let rest = rest.trim_start();
        if let Some(after_recv) = rest.strip_prefix('(') {
            if let Some(close) = after_recv.find(')') {
                return take_ident(after_recv[close + 1..].trim_start()).map(|n| ("method", n));
            }
        }
        return take_ident(rest).map(|n| ("fn", n));
    }
    if let Some(rest) = trimmed.strip_prefix("type ") {
        let rest = rest.trim_start();
        let name = take_ident(rest)?;
        let after = rest[name.len()..].trim_start();
        let kind = if after.starts_with("struct") {
            "struct"
        } else if after.starts_with("interface") {
            "interface"
        } else {
            "type"
        };
        return Some((kind, name));
    }
    None
}

fn match_c_decl(trimmed: &str) -> Option<(&'static str, String)> {
    for (kw, kind) in [
        ("struct ", "struct"),
        ("class ", "class"),
        ("enum ", "enum"),
        ("typedef ", "type"),
        ("#define ", "const"),
    ] {
        if let Some(rest) = trimmed.strip_prefix(kw) {
            return take_ident(rest.trim_start()).map(|n| (kind, n));
        }
    }
    None
}

/// Extract the identifier under a 1-indexed `(line, character)` position.
pub fn ident_at(content: &str, line: usize, character: usize) -> Option<String> {
    let target_line = content.lines().nth(line.checked_sub(1)?)?;
    let chars: Vec<char> = target_line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = character.saturating_sub(1).min(chars.len() - 1);
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let pivot = if is_ident(chars[idx]) {
        idx
    } else if idx > 0 && is_ident(chars[idx - 1]) {
        idx - 1
    } else {
        return None;
    };
    let mut start = pivot;
    while start > 0 && is_ident(chars[start - 1]) {
        start -= 1;
    }
    let mut end = pivot + 1;
    while end < chars.len() && is_ident(chars[end]) {
        end += 1;
    }
    let ident: String = chars[start..end].iter().collect();
    (!ident.is_empty()).then_some(ident)
}

/// Find identifier definitions across the workspace using the structural declaration parser.
pub fn find_definitions(workspace_root: &Path, symbol_name: &str) -> Vec<LocationEntry> {
    let mut hits = Vec::new();
    for path in iter_source_files(workspace_root) {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for sym in extract_symbols(&path, &content) {
            if sym.name == symbol_name {
                let preview = content
                    .lines()
                    .nth(sym.line.saturating_sub(1))
                    .map(|l| l.trim().to_string());
                hits.push(LocationEntry {
                    path: sym.path,
                    line: sym.line,
                    character: sym.character,
                    preview,
                });
            }
        }
    }
    hits
}

/// Search workspace symbol declarations matching `query` (case-insensitive substring).
pub fn workspace_symbols(workspace_root: &Path, query: &str, limit: usize) -> Vec<SymbolEntry> {
    let needle = query.to_ascii_lowercase();
    let mut out = Vec::new();
    for path in iter_source_files(workspace_root) {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for sym in extract_symbols(&path, &content) {
            if needle.is_empty() || sym.name.to_ascii_lowercase().contains(&needle) {
                out.push(sym);
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

/// Find whole-identifier references across the workspace, skipping line comments and strings.
pub fn find_references(workspace_root: &Path, ident: &str, limit: usize) -> Vec<LocationEntry> {
    let mut refs = Vec::new();
    if ident.is_empty() {
        return refs;
    }
    for path in iter_source_files(workspace_root) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let display_path = path.to_string_lossy().into_owned();
        for (idx, raw_line) in content.lines().enumerate() {
            let code = strip_line_strings_and_comments(&ext, raw_line);
            for col in find_ident_columns(&code, ident) {
                refs.push(LocationEntry {
                    path: display_path.clone(),
                    line: idx + 1,
                    character: col,
                    preview: Some(raw_line.trim().to_string()),
                });
                if refs.len() >= limit {
                    return refs;
                }
            }
        }
    }
    refs
}

fn find_ident_columns(line: &str, ident: &str) -> Vec<usize> {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let mut cols = Vec::new();
    let mut search_from = 0;
    while let Some(rel) = line[search_from..].find(ident) {
        let start = search_from + rel;
        let end = start + ident.len();
        let prev_ok = line[..start]
            .chars()
            .next_back()
            .map(|c| !is_ident(c))
            .unwrap_or(true);
        let next_ok = line[end..]
            .chars()
            .next()
            .map(|c| !is_ident(c))
            .unwrap_or(true);
        if prev_ok && next_ok {
            cols.push(start + 1);
        }
        search_from = end;
    }
    cols
}

/// Fast delimiter-balance check for brace-based languages (skips strings, chars, and comments).
pub fn structural_diagnostics(path: &Path, content: &str) -> Vec<DiagnosticItem> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "go"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "hpp"
            | "java"
            | "json"
    ) {
        return Vec::new();
    }

    let mut stack: Vec<(char, usize, usize)> = Vec::new();
    let mut diagnostics = Vec::new();
    let mut in_block_comment = false;

    for (line_idx, raw_line) in content.lines().enumerate() {
        let chars: Vec<char> = raw_line.chars().collect();
        let mut i = 0;
        let mut in_double = false;
        let mut in_single = false;
        let mut escaped = false;

        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied();

            if in_block_comment {
                if c == '*' && next == Some('/') {
                    in_block_comment = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if in_double {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_double = false;
                }
                i += 1;
                continue;
            }
            if in_single {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '\'' {
                    in_single = false;
                }
                i += 1;
                continue;
            }

            if c == '/' && next == Some('/') {
                break;
            }
            if c == '/' && next == Some('*') {
                in_block_comment = true;
                i += 2;
                continue;
            }
            if c == '"' {
                in_double = true;
                i += 1;
                continue;
            }
            // In Rust, skip lifetimes like `'a` instead of treating `'` as a char literal.
            if c == '\'' {
                if ext == "rs" {
                    let is_char_lit = chars.get(i + 2) == Some(&'\'')
                        || (chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\''));
                    if !is_char_lit {
                        i += 1;
                        continue;
                    }
                }
                in_single = true;
                i += 1;
                continue;
            }

            match c {
                '(' | '[' | '{' => stack.push((c, line_idx + 1, i + 1)),
                ')' | ']' | '}' => {
                    let expected = match c {
                        ')' => '(',
                        ']' => '[',
                        '}' => '{',
                        _ => unreachable!(),
                    };
                    match stack.last().copied() {
                        Some((open, _, _)) if open == expected => {
                            stack.pop();
                        }
                        Some((open, oline, ocol)) => {
                            diagnostics.push(DiagnosticItem {
                                line: line_idx + 1,
                                character: i + 1,
                                severity: "error".to_string(),
                                message: format!(
                                    "mismatched delimiter '{c}' (expected closing for '{open}' opened at {oline}:{ocol})"
                                ),
                                code: Some("delimiter-mismatch".to_string()),
                                source: Some("structural-fallback".to_string()),
                            });
                            return diagnostics;
                        }
                        None => {
                            diagnostics.push(DiagnosticItem {
                                line: line_idx + 1,
                                character: i + 1,
                                severity: "error".to_string(),
                                message: format!("unexpected closing delimiter '{c}'"),
                                code: Some("unmatched-delimiter".to_string()),
                                source: Some("structural-fallback".to_string()),
                            });
                            return diagnostics;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    if let Some((open, oline, ocol)) = stack.last().copied() {
        diagnostics.push(DiagnosticItem {
            line: oline,
            character: ocol,
            severity: "error".to_string(),
            message: format!("unclosed delimiter '{open}'"),
            code: Some("unclosed-delimiter".to_string()),
            source: Some("structural-fallback".to_string()),
        });
    }
    diagnostics
}

fn strip_line_strings_and_comments(ext: &str, line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut in_double = false;
    let mut escaped = false;
    let hash_comments = matches!(ext, "py" | "pyi" | "sh" | "toml" | "yaml" | "yml");

    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if in_double {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_double = false;
            }
            out.push(' ');
            i += 1;
            continue;
        }
        if c == '/' && next == Some('/') {
            break;
        }
        if hash_comments && c == '#' {
            break;
        }
        if c == '"' {
            in_double = true;
            out.push(' ');
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn iter_source_files(root: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git" | "target" | "node_modules" | "dist" | ".next" | "__pycache__" | ".venv"
            )
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "rs" | "ts"
                | "tsx"
                | "js"
                | "jsx"
                | "mjs"
                | "cjs"
                | "py"
                | "pyi"
                | "go"
                | "c"
                | "h"
                | "cc"
                | "cpp"
                | "hpp"
                | "java"
        ) {
            continue;
        }
        if entry
            .metadata()
            .map(|m| m.len() <= MAX_FALLBACK_FILE_BYTES)
            .unwrap_or(false)
        {
            files.push(entry.into_path());
            if files.len() >= MAX_FALLBACK_FILES {
                break;
            }
        }
    }
    files
}
