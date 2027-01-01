/// Extracts formatted diff lines from tool call arguments (handles old/new strings, diff/patchText,
/// and both snake_case and camelCase parameters).
pub fn extract_patch_diff(arguments: &serde_json::Value) -> Vec<String> {
    let text_any = |keys: &[&str]| -> Option<&str> {
        for k in keys {
            if let Some(s) = arguments
                .get(*k)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return Some(s);
            }
        }
        None
    };

    let old_str = text_any(&["old_string", "oldString", "old_str", "old"]);
    let new_str = text_any(&["new_string", "newString", "new_str", "new"]);
    let path = text_any(&["path", "file_path", "filePath", "filepath", "file"]);

    if let (Some(old), Some(new)) = (old_str, new_str) {
        let start_line = path.and_then(|p| find_patch_start_line(p, old, new));
        return format_patch_diff_with_start(old, new, start_line);
    }

    if let Some(diff_str) = text_any(&["diff", "patch", "patchText"]) {
        return format_unified_diff(diff_str);
    }

    if let Some(old) = old_str {
        let start_line = path.and_then(|p| find_patch_start_line(p, old, ""));
        return format_patch_diff_with_start(old, "", start_line);
    }
    if let Some(new) = new_str {
        let start_line = path.and_then(|p| find_patch_start_line(p, "", new));
        return format_patch_diff_with_start("", new, start_line);
    }

    if let Some(raw_edits) = arguments
        .get("edits")
        .or_else(|| arguments.get("patches"))
        .and_then(|v| v.as_array())
    {
        let mut hunks: Vec<Vec<String>> = Vec::new();
        for edit in raw_edits {
            let Some(obj) = edit.as_object() else {
                continue;
            };
            let edit_text = |keys: &[&str]| -> Option<&str> {
                for k in keys {
                    if let Some(s) = obj
                        .get(*k)
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        return Some(s);
                    }
                }
                None
            };
            let old = edit_text(&[
                "old_string",
                "oldString",
                "old_str",
                "old",
                "oldText",
                "Target",
                "target",
            ])
            .unwrap_or("");
            let new = edit_text(&[
                "new_string",
                "newString",
                "new_str",
                "new",
                "newText",
                "Replacement",
                "replacement",
            ])
            .unwrap_or("");
            if old.is_empty() && new.is_empty() {
                continue;
            }
            let start_line = path.and_then(|p| find_patch_start_line(p, old, new));
            let hunk = format_patch_diff_with_start(old, new, start_line);
            if !hunk.is_empty() {
                hunks.push(hunk);
            }
        }
        let total = hunks.len();
        let mut lines = Vec::new();
        for (idx, hunk) in hunks.into_iter().enumerate() {
            if total > 1 {
                lines.push(format!("\x1b[2m  @@ edit {}/{total} @@\x1b[0m", idx + 1));
            }
            lines.extend(hunk);
        }
        return lines;
    }

    Vec::new()
}

fn read_target_file_on_disk(p: &str) -> Option<String> {
    let path_obj = std::path::Path::new(p);
    let expanded = if let Some(stripped) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            std::path::PathBuf::from(home).join(stripped)
        } else {
            path_obj.to_path_buf()
        }
    } else {
        path_obj.to_path_buf()
    };
    if expanded.is_file() {
        std::fs::read_to_string(&expanded).ok()
    } else if let Ok(cwd) = std::env::current_dir() {
        let joined = cwd.join(&expanded);
        if joined.is_file() {
            std::fs::read_to_string(joined).ok()
        } else {
            None
        }
    } else {
        None
    }
}

fn find_patch_start_line(path: &str, old_str: &str, new_str: &str) -> Option<usize> {
    let content = read_target_file_on_disk(path)?;
    for needle in [old_str, new_str] {
        if needle.is_empty() {
            continue;
        }
        if let Some(byte_idx) = content.find(needle) {
            let line = 1 + content[..byte_idx].bytes().filter(|&b| b == b'\n').count();
            return Some(line);
        }
    }
    None
}

/// SGR truecolor escape sequences (protocol constants; the color *values* always resolve through
/// the active [`super::super::tui::theme`] palette).
const SGR_BG_TRUECOLOR: &str = "\x1b[48;2;";
const SGR_FG_TRUECOLOR: &str = "\x1b[38;2;";
const SGR_BOLD: &str = "\x1b[1m";
const SGR_RESET: &str = "\x1b[0m";

/// Render a theme `Color` as a truecolor SGR sequence (`rgb;r;g;b`); non-Rgb theme colors fall
/// back to plain reset so the terminal default shows through.
fn sgr_color(color: ratatui::style::Color) -> String {
    match color {
        ratatui::style::Color::Rgb(r, g, b) => format!("{r};{g};{b}"),
        _ => String::from("39"),
    }
}

/// One styled diff row: themed background + optional line number + bold themed foreground.
fn diff_row(
    line_num: Option<usize>,
    num_w: usize,
    marker: &str,
    line: &str,
    bg: ratatui::style::Color,
    fg: ratatui::style::Color,
) -> String {
    let gutter = match line_num {
        Some(n) => format!("  {n:>num_w$} {marker}"),
        None => format!("  {marker}"),
    };
    format!(
        "{SGR_BG_TRUECOLOR}{}{SGR_FG_TRUECOLOR}{}{SGR_BOLD}{gutter} {line}{SGR_RESET}",
        sgr_color(bg),
        sgr_color(fg)
    )
}

fn parse_hunk_starts(header: &str) -> Option<(usize, usize)> {
    // Format: `@@ -old_start[,old_len] +new_start[,new_len] @@`
    let inner = header.strip_prefix("@@")?.trim_start();
    let mut old_start = None;
    let mut new_start = None;
    for tok in inner.split_whitespace() {
        if tok == "@@" {
            break;
        }
        if let Some(rest) = tok.strip_prefix('-') {
            let num = rest.split(',').next()?;
            old_start = num.parse::<usize>().ok();
        } else if let Some(rest) = tok.strip_prefix('+') {
            let num = rest.split(',').next()?;
            new_start = num.parse::<usize>().ok();
        }
    }
    Some((old_start.unwrap_or(1), new_start.unwrap_or(1)))
}

/// Formats a unified diff string with red deletions, green additions, and 1-based line numbers.
pub fn format_unified_diff(diff_str: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut old_line: Option<usize> = None;
    let mut new_line: Option<usize> = None;
    // Estimate max line number for consistent gutter alignment.
    let mut max_line = 1usize;
    let mut cur_old = 1usize;
    let mut cur_new = 1usize;
    for raw in diff_str.lines() {
        if let Some((os, ns)) = parse_hunk_starts(raw) {
            cur_old = os;
            cur_new = ns;
            max_line = max_line.max(cur_old).max(cur_new);
        } else if raw.starts_with('+') && !raw.starts_with("+++") {
            cur_new += 1;
            max_line = max_line.max(cur_new);
        } else if raw.starts_with('-') && !raw.starts_with("---") {
            cur_old += 1;
            max_line = max_line.max(cur_old);
        } else if raw.starts_with(' ') {
            cur_old += 1;
            cur_new += 1;
            max_line = max_line.max(cur_old).max(cur_new);
        }
    }
    let num_w = max_line.to_string().len().max(3);

    for line in diff_str.lines() {
        let val = line.trim_end_matches(&['\r', '\n'][..]);
        if val.starts_with("+++") || val.starts_with("---") {
            lines.push(format!("\x1b[2m    {}\x1b[0m", val));
        } else if val.starts_with("@@") {
            if let Some((os, ns)) = parse_hunk_starts(val) {
                old_line = Some(os);
                new_line = Some(ns);
            }
            lines.push(format!("\x1b[2m  {}\x1b[0m", val));
        } else if val.starts_with('+') {
            let n = new_line;
            if let Some(v) = new_line {
                new_line = Some(v + 1);
            }
            lines.push(diff_row(
                n,
                num_w,
                "+",
                val.strip_prefix('+').unwrap_or(val),
                super::super::tui::theme::diff_add_bg(),
                super::super::tui::theme::text_primary(),
            ));
        } else if val.starts_with('-') {
            let n = old_line;
            if let Some(v) = old_line {
                old_line = Some(v + 1);
            }
            lines.push(diff_row(
                n,
                num_w,
                "-",
                val.strip_prefix('-').unwrap_or(val),
                super::super::tui::theme::diff_del_bg(),
                super::super::tui::theme::text_primary(),
            ));
        } else if !val.is_empty() {
            let content = val.strip_prefix(' ').unwrap_or(val);
            let n = new_line;
            if let Some(v) = new_line {
                new_line = Some(v + 1);
                old_line = old_line.map(|o| o + 1);
            }
            match n {
                Some(ln) => lines.push(format!("\x1b[2m  {ln:>num_w$}   {content}\x1b[0m")),
                None => lines.push(format!("\x1b[2m    {content}\x1b[0m")),
            }
        }
    }
    lines
}

/// Extracts formatted diff lines from a write_file or write tool call.
///
/// If an existing file is present on disk and differs from the new content,
/// formats a unified diff against the previous on-disk content.
/// Otherwise, formats the written lines as green addition lines.
pub fn extract_write_diff(arguments: &serde_json::Value) -> Vec<String> {
    extract_write_diff_impl(arguments, true)
}

/// Extracts formatted diff lines from a write tool call without reading the target file from disk.
///
/// Replay of stored history must use this variant: the file on disk now holds the post-write
/// content, so diffing against it would be wrong and slow. Without explicit old content in the
/// arguments, the written lines are shown as green additions.
pub fn extract_write_diff_no_disk(arguments: &serde_json::Value) -> Vec<String> {
    extract_write_diff_impl(arguments, false)
}

fn extract_write_diff_impl(arguments: &serde_json::Value, read_from_disk: bool) -> Vec<String> {
    let text_any = |keys: &[&str]| -> Option<&str> {
        for k in keys {
            if let Some(s) = arguments
                .get(*k)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return Some(s);
            }
        }
        None
    };

    let new_content = text_any(&[
        "content",
        "contents",
        "text",
        "new_string",
        "newString",
        "code",
    ]);
    let path = text_any(&["path", "filePath", "filepath", "file"]);

    let Some(new) = new_content else {
        return Vec::new();
    };

    // If explicit old content was provided in arguments
    if let Some(old) = text_any(&[
        "old_content",
        "oldContent",
        "old_string",
        "oldString",
        "old_str",
        "old",
    ]) {
        return format_patch_diff(old, new);
    }

    if read_from_disk {
        if let Some(p) = path {
            if let Some(old) = read_target_file_on_disk(p) {
                if old != new {
                    let diff_str = similar::TextDiff::from_lines(old.as_str(), new)
                        .unified_diff()
                        .context_radius(3)
                        .to_string();
                    let lines = format_unified_diff(&diff_str);
                    if !lines.is_empty() {
                        return lines;
                    }
                }
            }
        }
    }

    let mut diff = format_patch_diff("", new);
    if diff.len() > 2000 {
        let orig_len = diff.len();
        diff.truncate(2000);
        diff.push(format!(
            "\x1b[2m    ... ({} more lines omitted)\x1b[0m",
            orig_len.saturating_sub(2000)
        ));
    }
    diff
}

/// Returns true if the tool modifies files and produces diffs.
pub fn is_diff_or_write_tool(name: &str) -> bool {
    matches!(
        name,
        "patch" | "edit" | "apply_patch" | "multi_patch" | "write_file" | "write" | "create_file"
    )
}

/// Extracts formatted diff lines for any patch or write tool.
pub fn extract_tool_diff(name: &str, arguments: &serde_json::Value) -> Vec<String> {
    match name {
        "patch" | "edit" | "apply_patch" | "multi_patch" => extract_patch_diff(arguments),
        "write_file" | "write" | "create_file" => extract_write_diff(arguments),
        _ => Vec::new(),
    }
}

/// Like [`extract_tool_diff`], but write-tool diffs never read the target file from disk.
///
/// Stored-history replay calls this: by replay time the file already contains the written
/// content, so a disk diff would misrepresent the change. Patch tools are unaffected (they
/// diff old/new strings already present in the arguments). The live observer keeps
/// [`extract_tool_diff`].
pub fn extract_tool_diff_no_disk(name: &str, arguments: &serde_json::Value) -> Vec<String> {
    match name {
        "patch" | "edit" | "apply_patch" | "multi_patch" => extract_patch_diff(arguments),
        "write_file" | "write" | "create_file" => extract_write_diff_no_disk(arguments),
        _ => Vec::new(),
    }
}

/// Deletions are styled with a red background; additions are styled with a green background.
pub fn format_patch_diff(old_string: &str, new_string: &str) -> Vec<String> {
    format_patch_diff_with_start(old_string, new_string, None)
}

/// Same as [`format_patch_diff`], with an optional 1-based starting line number in the file.
pub fn format_patch_diff_with_start(
    old_string: &str,
    new_string: &str,
    start_line: Option<usize>,
) -> Vec<String> {
    if old_string.is_empty() && new_string.is_empty() {
        return Vec::new();
    }
    let diff = similar::TextDiff::from_lines(old_string, new_string);
    let changes: Vec<_> = diff.iter_all_changes().collect();
    let max_line = start_line.map(|s| s + changes.len()).unwrap_or(1);
    let num_w = max_line.to_string().len().max(3);
    let mut old_line = start_line;
    let mut new_line = start_line;
    let mut lines = Vec::with_capacity(changes.len());

    for change in changes {
        let val = change.value().trim_end_matches(&['\r', '\n'][..]);
        match change.tag() {
            similar::ChangeTag::Delete => {
                let n = old_line;
                if let Some(v) = old_line {
                    old_line = Some(v + 1);
                }
                lines.push(diff_row(
                    n,
                    num_w,
                    "-",
                    val,
                    super::super::tui::theme::diff_del_bg(),
                    super::super::tui::theme::text_primary(),
                ));
            }
            similar::ChangeTag::Insert => {
                let n = new_line;
                if let Some(v) = new_line {
                    new_line = Some(v + 1);
                }
                lines.push(diff_row(
                    n,
                    num_w,
                    "+",
                    val,
                    super::super::tui::theme::diff_add_bg(),
                    super::super::tui::theme::text_primary(),
                ));
            }
            similar::ChangeTag::Equal => {
                let n = new_line;
                if let Some(v) = new_line {
                    new_line = Some(v + 1);
                    old_line = old_line.map(|o| o + 1);
                }
                match n {
                    Some(ln) => lines.push(format!("\x1b[2m  {ln:>num_w$}   {val}\x1b[0m")),
                    None => lines.push(format!("\x1b[2m    {val}\x1b[0m")),
                }
            }
        }
    }
    lines
}

/// Count additions and deletions from formatted or unified diff lines.
///
/// Matches formatted diff markers (`"  + "` / `"  - "`, with optional line-number gutter
/// `"  100 + "` / `"  100 - "`) and raw unified diff markers at column 0 (`"+"` / `"-"`,
/// excluding `"+++"` / `"---"`), without miscounting indented context lines.
pub fn count_diff_lines(diff_lines: &[String]) -> (usize, usize) {
    let mut added = 0;
    let mut deleted = 0;
    for line in diff_lines {
        let mut prefix = [0u8; 24];
        let mut prefix_len = 0;
        let mut in_esc = false;
        for c in line.chars() {
            if c == '\x1b' {
                in_esc = true;
            } else if in_esc {
                if c.is_ascii_alphabetic() {
                    in_esc = false;
                }
            } else {
                if prefix_len < prefix.len() && c.is_ascii() {
                    prefix[prefix_len] = c as u8;
                }
                prefix_len += 1;
                if prefix_len >= prefix.len() {
                    break;
                }
            }
        }
        let s = &prefix[..prefix_len];
        if (s.starts_with(b"+") && !s.starts_with(b"+++")) || s.starts_with(b"  + ") {
            added += 1;
            continue;
        }
        if (s.starts_with(b"-") && !s.starts_with(b"---")) || s.starts_with(b"  - ") {
            deleted += 1;
            continue;
        }
        // Check optional `<spaces><digits><space><+|-> `
        let mut idx = 0;
        while idx < s.len() && s[idx] == b' ' {
            idx += 1;
        }
        let digit_start = idx;
        while idx < s.len() && s[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx > digit_start && idx + 1 < s.len() && s[idx] == b' ' {
            let after = &s[idx + 1..];
            if after.starts_with(b"+ ") {
                added += 1;
            } else if after.starts_with(b"- ") {
                deleted += 1;
            }
        }
    }
    (added, deleted)
}

/// Count additions and deletions produced by a turn item.
pub fn item_diff_counts(item: &crate::commands::chat::render::TurnProcessItem) -> (usize, usize) {
    if item.is_error {
        return (0, 0);
    }
    if let Some(counts) = item.diff_counts {
        return counts;
    }
    if !item.diff_lines.is_empty() {
        return count_diff_lines(&item.diff_lines);
    }
    if let Some(ref args) = item.arguments {
        if is_diff_or_write_tool(&item.tool_name) {
            let lines = extract_tool_diff(&item.tool_name, args);
            return count_diff_lines(&lines);
        }
    }
    (0, 0)
}

/// Count total additions and deletions produced across all tool items in a turn.
pub fn turn_diff_counts(turn: &crate::commands::chat::render::TurnRecord) -> (usize, usize) {
    let mut total_a = 0;
    let mut total_d = 0;
    for item in &turn.tool_items {
        let (a, d) = item_diff_counts(item);
        total_a += a;
        total_d += d;
    }
    (total_a, total_d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_count_diff_lines_ansi_and_plain() {
        let lines = vec![
            "\x1b[48;2;200;0;0m\x1b[38;2;255;255;255;1m  - old line 1\x1b[0m".to_string(),
            "\x1b[48;2;200;0;0m\x1b[38;2;255;255;255;1m  - old line 2\x1b[0m".to_string(),
            "\x1b[48;2;0;160;0m\x1b[38;2;255;255;255;1m  + new line 1\x1b[0m".to_string(),
            "\x1b[48;2;0;160;0m\x1b[38;2;255;255;255;1m  + new line 2\x1b[0m".to_string(),
            "\x1b[48;2;0;160;0m\x1b[38;2;255;255;255;1m  + new line 3\x1b[0m".to_string(),
            "\x1b[2m    context line\x1b[0m".to_string(),
            "--- a/file.rs".to_string(),
            "+++ b/file.rs".to_string(),
            "@@ -1,3 +1,4 @@".to_string(),
        ];
        let (added, deleted) = count_diff_lines(&lines);
        assert_eq!(added, 3);
        assert_eq!(deleted, 2);
    }

    #[test]
    fn test_unified_and_patch_diff_line_numbers_and_count() {
        let udiff = "\
@@ -200,3 +200,3 @@
 ctx_a
-old_line
+new_line
 ctx_b
";
        let formatted = format_unified_diff(udiff);
        assert!(
            formatted.iter().any(|l| l.contains("200   ctx_a")),
            "{formatted:?}"
        );
        assert!(
            formatted.iter().any(|l| l.contains("201 - old_line")),
            "{formatted:?}"
        );
        assert!(
            formatted.iter().any(|l| l.contains("201 + new_line")),
            "{formatted:?}"
        );
        assert!(
            formatted.iter().any(|l| l.contains("202   ctx_b")),
            "{formatted:?}"
        );
        assert_eq!(count_diff_lines(&formatted), (1, 1));

        let patched = format_patch_diff_with_start("a\nb\n", "a\nc\n", Some(300));
        assert!(patched.iter().any(|l| l.contains("300   a")), "{patched:?}");
        assert!(patched.iter().any(|l| l.contains("301 - b")), "{patched:?}");
        assert!(patched.iter().any(|l| l.contains("301 + c")), "{patched:?}");
        assert_eq!(count_diff_lines(&patched), (1, 1));
    }

    #[test]
    fn test_multi_patch_extracts_diff_hunks_and_counts() {
        let args = serde_json::json!({
            "path": "nonexistent_multi_patch_test.rs",
            "edits": [
                { "old_string": "let a = 1;\n", "new_string": "let a = 2;\nlet b = 3;\n" },
                { "old_string": "foo()\nbar()\n", "new_string": "baz()\n" },
            ]
        });
        assert!(is_diff_or_write_tool("multi_patch"));
        let lines = extract_tool_diff("multi_patch", &args);
        assert!(
            lines.iter().any(|l| l.contains("@@ edit 1/2 @@")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("@@ edit 2/2 @@")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("- let a = 1;")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("+ let a = 2;")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("+ let b = 3;")),
            "{lines:?}"
        );
        assert_eq!(count_diff_lines(&lines), (3, 3));
        assert_eq!(extract_tool_diff_no_disk("multi_patch", &args), lines);
    }
}
