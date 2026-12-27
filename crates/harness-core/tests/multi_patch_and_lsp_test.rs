use std::path::PathBuf;
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use harness_core::config::LspServerConfig;
use harness_core::config::{LspSettings, McpServerConfig, McpSettings, McpTransportKind};
use harness_core::tools::lsp::{LspManager, LspTool};
use harness_core::tools::{MultiPatchTool, PatchTool, ReadCache, ReadFileTool, WriteFileTool};
use harness_core::Tool;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn multi_patch_applies_ordered_edits_atomically() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("lib.rs");
    std::fs::write(&file, "fn alpha() {\n    let x = 1;\n}\nfn beta() {}\n").unwrap();

    let cache = ReadCache::new();
    let read = ReadFileTool::new(dir.path().to_path_buf(), 50_000, cache.clone());
    read.execute(
        "r1",
        &json!({ "path": "lib.rs" }),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    let multi = MultiPatchTool::new(dir.path().to_path_buf(), cache);
    assert!(multi.is_mutating());

    let preview = multi
        .preview(&json!({
            "path": "lib.rs",
            "edits": [
                { "old_string": "let x = 1;", "new_string": "let x = 2;" },
                { "old_string": "let x = 2;", "new_string": "let x = 42;" },
                { "old_string": "fn beta() {}", "new_string": "fn beta() { return; }" }
            ]
        }))
        .await
        .expect("preview should produce unified diff");
    assert!(preview.diff.unwrap().contains("let x = 42;"));

    let res = multi
        .execute(
            "mp1",
            &json!({
                "path": "lib.rs",
                "edits": [
                    { "old_string": "let x = 1;", "new_string": "let x = 2;" },
                    { "old_string": "let x = 2;", "new_string": "let x = 42;" },
                    { "old_string": "fn beta() {}", "new_string": "fn beta() { return; }" }
                ]
            }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!res.is_error, "{}", res.content);

    let updated = std::fs::read_to_string(&file).unwrap();
    assert!(updated.contains("let x = 42;"));
    assert!(updated.contains("fn beta() { return; }"));
}

#[tokio::test]
async fn multi_patch_rolls_back_when_any_edit_fails() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("sample.rs");
    let original = "fn one() { let a = 1; }\nfn two() { let b = 2; }\n";
    std::fs::write(&file, original).unwrap();

    let cache = ReadCache::new();
    let multi = MultiPatchTool::new(dir.path().to_path_buf(), cache);

    let res = multi
        .execute(
            "mp-fail",
            &json!({
                "path": "sample.rs",
                "edits": [
                    { "old_string": "let a = 1;", "new_string": "let a = 99;" },
                    { "old_string": "DOES_NOT_EXIST", "new_string": "boom" }
                ]
            }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(res.is_error);
    assert!(res.content.contains("edits[1]"), "{}", res.content);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
}

#[tokio::test]
async fn multi_patch_supports_replace_all_and_rejects_ambiguous() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("dup.rs");
    std::fs::write(&file, "let v = foo;\nlet w = foo;\n").unwrap();

    let multi = MultiPatchTool::new(dir.path().to_path_buf(), ReadCache::new());

    let amb = multi
        .execute(
            "mp-amb",
            &json!({
                "path": "dup.rs",
                "edits": [{ "old_string": "foo", "new_string": "bar" }]
            }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(amb.is_error);
    assert!(amb.content.contains("matched 2 times"), "{}", amb.content);

    let ok = multi
        .execute(
            "mp-all",
            &json!({
                "path": "dup.rs",
                "edits": [{ "old_string": "foo", "new_string": "bar", "replace_all": true }]
            }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!ok.is_error, "{}", ok.content);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "let v = bar;\nlet w = bar;\n"
    );
}

#[tokio::test]
async fn lsp_fallback_symbols_definition_references_and_diagnostics() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("engine.rs");
    std::fs::write(
        &file,
        r#"
pub struct Engine {
    count: usize,
}

impl Engine {
    pub fn start(&self) -> usize {
        // start is mentioned in a comment and "start" in a string
        self.count
    }
}

pub fn run(e: &Engine) -> usize {
    e.start()
}
"#,
    )
    .unwrap();

    let settings = LspSettings {
        enabled: true,
        diagnostics_after_edit: true,
        diagnostic_timeout_secs: 1,
        request_timeout_secs: 2,
        servers: Default::default(),
    };
    let manager = LspManager::new(dir.path().to_path_buf(), settings);
    let lsp = LspTool::new(dir.path().to_path_buf(), manager.clone());
    assert!(!lsp.is_mutating());

    // Symbols outline
    let syms = lsp
        .execute(
            "l1",
            &json!({ "action": "symbols", "path": "engine.rs" }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!syms.is_error, "{}", syms.content);
    let parsed: serde_json::Value = serde_json::from_str(&syms.content).unwrap();
    assert_eq!(parsed["source"], "structural-fallback");
    let names: Vec<&str> = parsed["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(names.contains(&"Engine"));
    assert!(names.contains(&"start"));
    assert!(names.contains(&"run"));

    // Go-to-definition from `e.start()` on line 14
    let defs = lsp
        .execute(
            "l2",
            &json!({ "action": "definition", "path": "engine.rs", "line": 14, "character": 8 }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!defs.is_error, "{}", defs.content);
    let defs_json: serde_json::Value = serde_json::from_str(&defs.content).unwrap();
    assert_eq!(defs_json["symbol"], "start");
    assert_eq!(defs_json["locations"][0]["line"], 7);

    // References skips comment and string literal
    let refs = lsp
        .execute(
            "l3",
            &json!({ "action": "references", "path": "engine.rs", "line": 14, "character": 8 }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let refs_json: serde_json::Value = serde_json::from_str(&refs.content).unwrap();
    assert_eq!(refs_json["locations"].as_array().unwrap().len(), 2);

    // Diagnostics-after-edit via write_file and patch reports unclosed delimiter
    let cache = ReadCache::new();
    let writer =
        WriteFileTool::new(dir.path().to_path_buf(), cache.clone()).with_lsp(manager.clone());
    let write_res = writer
        .execute(
            "w1",
            &json!({ "path": "broken.rs", "content": "fn bad() {\n    let x = 1;\n" }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!write_res.is_error);
    assert!(
        write_res
            .content
            .contains("[diagnostics (structural-fallback)"),
        "expected diagnostics block, got: {}",
        write_res.content
    );

    // Fixing the brace via patch produces no diagnostics block
    let patcher = PatchTool::new(dir.path().to_path_buf(), cache).with_lsp(manager);
    let fix_res = patcher
        .execute(
            "p1",
            &json!({
                "path": "broken.rs",
                "old_string": "let x = 1;\n",
                "new_string": "let x = 1;\n}\n"
            }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!fix_res.is_error);
    assert!(
        !fix_res.content.contains("[diagnostics"),
        "clean edit should not emit diagnostics: {}",
        fix_res.content
    );
}

#[cfg(unix)]
#[tokio::test]
async fn lsp_stdio_client_exchanges_real_content_length_messages() {
    let dir = TempDir::new().unwrap();
    let server_script = dir.path().join("mock_lsp.py");
    std::fs::write(
        &server_script,
        r#"import json, sys

def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, v = line.decode().split(":", 1)
        headers[k.strip().lower()] = v.strip()
    length = int(headers["content-length"])
    return json.loads(sys.stdin.buffer.read(length).decode())

def send_msg(obj):
    raw = json.dumps(obj).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\r\n\r\n".encode() + raw)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    msg_id = msg.get("id")
    if method == "initialize":
        send_msg({"jsonrpc": "2.0", "id": msg_id, "result": {"capabilities": {"documentSymbolProvider": True}}})
    elif method == "textDocument/didOpen":
        uri = msg["params"]["textDocument"]["uri"]
        send_msg({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "diagnostics": [{
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}},
                    "severity": 1,
                    "code": "E0001",
                    "message": "mock LSP error"
                }]
            }
        })
    elif method == "textDocument/documentSymbol":
        send_msg({"jsonrpc": "2.0", "id": msg_id, "result": [{"name": "mock_fn", "kind": 12}]})
    elif method == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": msg_id, "result": None})
    elif method == "exit":
        break
"#,
    )
    .unwrap();

    let py = std::process::Command::new("which")
        .arg("python3")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let Some(python_path) = py else {
        return;
    };

    let src = dir.path().join("demo.mock");
    std::fs::write(&src, "fn x() {}\n").unwrap();

    let mut servers = std::collections::BTreeMap::new();
    servers.insert(
        "mock".to_string(),
        LspServerConfig {
            command: python_path,
            args: vec![server_script.to_string_lossy().into_owned()],
            language_id: Some("mock".to_string()),
        },
    );
    let manager = LspManager::new(
        dir.path().to_path_buf(),
        LspSettings {
            enabled: true,
            diagnostics_after_edit: true,
            diagnostic_timeout_secs: 2,
            request_timeout_secs: 5,
            servers,
        },
    );
    let tool = LspTool::new(dir.path().to_path_buf(), Arc::clone(&manager));

    let syms = tool
        .execute(
            "s1",
            &json!({ "action": "symbols", "path": "demo.mock" }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!syms.is_error, "{}", syms.content);
    let val: serde_json::Value = serde_json::from_str(&syms.content).unwrap();
    assert!(
        val["source"].as_str().unwrap().starts_with("lsp:"),
        "expected real LSP source, got: {val}"
    );
    assert_eq!(val["symbols"][0]["name"], "mock_fn");

    let diag = tool
        .execute(
            "d1",
            &json!({ "action": "diagnostics", "path": "demo.mock" }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!diag.is_error, "{}", diag.content);
    assert!(diag.content.contains("mock LSP error"), "{}", diag.content);
}

#[test]
fn mcp_config_validates_transports_and_oauth() {
    // Backwards-compatible stdio config without `transport`
    let yaml = r#"
enabled: true
startup_timeout_secs: 10
call_timeout_secs: 30
servers:
  - name: local
    command: sh
"#;
    let settings: McpSettings = serde_yaml::from_str(yaml).unwrap();
    settings.validate().unwrap();
    assert_eq!(settings.servers[0].transport, McpTransportKind::Stdio);

    // Remote Streamable HTTP config requires http(s) URL
    let mut bad_http = McpSettings::default();
    bad_http.servers.push(McpServerConfig {
        name: "remote".into(),
        transport: McpTransportKind::StreamableHttp,
        command: String::new(),
        args: vec![],
        env: Default::default(),
        cwd: None,
        url: Some("ftp://example.com/mcp".into()),
        headers: Default::default(),
        oauth: None,
        enabled: true,
        tools: vec![],
        resources: true,
        prompts: true,
    });
    assert!(bad_http.validate().is_err());

    // Valid SSE config with empty command
    let mut good_sse = McpSettings::default();
    good_sse.servers.push(McpServerConfig {
        name: "remote".into(),
        transport: McpTransportKind::Sse,
        command: String::new(),
        args: vec![],
        env: Default::default(),
        cwd: None,
        url: Some("https://example.com/sse".into()),
        headers: Default::default(),
        oauth: None,
        enabled: true,
        tools: vec![],
        resources: true,
        prompts: true,
    });
    good_sse.validate().unwrap();
    let _ = PathBuf::from(".");
}
