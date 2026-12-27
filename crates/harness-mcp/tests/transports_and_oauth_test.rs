use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use harness_core::config::{McpOAuthConfig, McpServerConfig, McpSettings, McpTransportKind};
use harness_core::Tool;
use harness_mcp::{
    build_authorization_url, connect_mcp_server, CachedToken, McpGetPromptTool, McpListPromptsTool,
    McpListResourcesTool, McpReadResourceTool, McpToolAdapter, OAuthTokenManager, PkceChallenge,
};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[test]
fn oauth_pkce_and_authorization_url() {
    let pkce = PkceChallenge::generate();
    assert_eq!(pkce.method, "S256");
    assert!(pkce.verifier.len() >= 43);
    assert!(!pkce.challenge.is_empty());
    assert!(!pkce.state.is_empty());

    let url = build_authorization_url(
        "https://auth.example.com/authorize",
        "luna-client",
        "http://127.0.0.1:8787/callback",
        &["mcp:read".to_string(), "mcp:tools".to_string()],
        &pkce,
        Some("https://mcp.example.com"),
    )
    .unwrap();
    assert!(url.contains("response_type=code"));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("scope=mcp%3Aread+mcp%3Atools"));
    assert!(url.contains("resource=https%3A%2F%2Fmcp.example.com"));

    let fresh = CachedToken {
        access_token: "abc".into(),
        refresh_token: None,
        token_type: Some("Bearer".into()),
        expires_at: Some(u64::MAX),
        scope: None,
    };
    assert!(fresh.is_fresh(100));

    let expiring = CachedToken {
        expires_at: Some(150),
        ..fresh
    };
    assert!(!expiring.is_fresh(100)); // inside 60s safety margin
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> (String, String, String) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await.unwrap();
        assert!(n > 0, "unexpected EOF reading HTTP request");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let req_line = headers.lines().next().unwrap_or("").to_string();
    let content_length = headers
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await.unwrap();
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    (
        req_line,
        headers,
        String::from_utf8_lossy(&body[..content_length]).into_owned(),
    )
}

#[tokio::test]
async fn streamable_http_supports_oauth_refresh_sse_resources_and_prompts() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let token_calls = Arc::new(AtomicUsize::new(0));
    let seen_session_header = Arc::new(AtomicUsize::new(0));

    let token_calls_srv = token_calls.clone();
    let seen_session_srv = seen_session_header.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let (req_line, headers, body) = read_http_request(&mut stream).await;

            if req_line.starts_with("POST /token ") {
                let n = token_calls_srv.fetch_add(1, Ordering::Relaxed) + 1;
                let resp_body = json!({
                    "access_token": format!("tok-{n}"),
                    "token_type": "Bearer",
                    "expires_in": 3600
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                continue;
            }

            if req_line.starts_with("DELETE /mcp ") {
                let _ = stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                    .await;
                continue;
            }

            let authed = headers.lines().any(|l| {
                l.to_ascii_lowercase()
                    .starts_with("authorization: bearer tok-")
            });
            if !authed {
                let _ = stream
                    .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                    .await;
                continue;
            }

            if headers.lines().any(|l| {
                l.to_ascii_lowercase()
                    .starts_with("mcp-session-id: sess-42")
            }) {
                seen_session_srv.fetch_add(1, Ordering::Relaxed);
            }

            let rpc: serde_json::Value = serde_json::from_str(&body).unwrap_or(json!({}));
            let method = rpc.get("method").and_then(|m| m.as_str()).unwrap_or("");
            if method == "notifications/initialized" {
                let _ = stream
                    .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n")
                    .await;
                continue;
            }
            let id = rpc.get("id").and_then(|i| i.as_u64()).unwrap_or(1);

            match method {
                "initialize" => {
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                            "serverInfo": { "name": "http-stub", "version": "1.0" }
                        }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "tools/list" => {
                    // Return as SSE response to verify Streamable HTTP SSE decoding!
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{
                                "name": "echo",
                                "description": "Echo text",
                                "inputSchema": { "type": "object" },
                                "annotations": { "readOnlyHint": true }
                            }]
                        }
                    })
                    .to_string();
                    let sse = format!("event: message\ndata: {payload}\n\n");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{sse}",
                        sse.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "tools/call" => {
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": "http-ok" }] }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "resources/list" => {
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "resources": [{ "uri": "doc://readme", "name": "Readme" }] }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "resources/templates/list" => {
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "resourceTemplates": [] }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "resources/read" => {
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "contents": [{ "uri": "doc://readme", "text": "remote resource body" }] }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "prompts/list" => {
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "prompts": [{ "name": "summarize", "description": "Summarize text" }] }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "prompts/get" => {
                    let payload = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "description": "Summarize",
                            "messages": [{ "role": "user", "content": { "type": "text", "text": "go" } }]
                        }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                _ => {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await;
                }
            }
        }
    });

    let server_cfg = McpServerConfig {
        name: "remote".into(),
        transport: McpTransportKind::StreamableHttp,
        command: String::new(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
        url: Some(format!("{base}/mcp")),
        headers: BTreeMap::new(),
        oauth: Some(McpOAuthConfig {
            grant_type: Some("client_credentials".into()),
            token_url: Some(format!("{base}/token")),
            client_id: Some("cid".into()),
            client_secret: Some("csec".into()),
            ..Default::default()
        }),
        enabled: true,
        tools: vec![],
        resources: true,
        prompts: true,
    };
    let settings = McpSettings {
        enabled: true,
        startup_timeout_secs: 5,
        call_timeout_secs: 5,
        servers: vec![server_cfg.clone()],
    };

    let client = connect_mcp_server(&server_cfg, &settings).await.unwrap();
    assert_eq!(client.transport_label(), "streamable_http");
    assert_eq!(token_calls.load(Ordering::Relaxed), 1);

    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    let adapter = McpToolAdapter::namespaced("mcp__remote__echo", tools[0].clone(), client.clone());
    assert!(!adapter.is_mutating());

    let out = adapter
        .execute("c1", &json!({}), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out.content, "http-ok");

    let list_r = McpListResourcesTool::new("remote", client.clone())
        .execute("r1", &json!({}), &CancellationToken::new())
        .await
        .unwrap();
    assert!(list_r.content.contains("doc://readme"));

    let read_r = McpReadResourceTool::new("remote", client.clone())
        .execute(
            "r2",
            &json!({ "uri": "doc://readme" }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(read_r.content, "remote resource body");

    let list_p = McpListPromptsTool::new("remote", client.clone())
        .execute("p1", &json!({}), &CancellationToken::new())
        .await
        .unwrap();
    assert!(list_p.content.contains("summarize"));

    let get_p = McpGetPromptTool::new("remote", client.clone())
        .execute(
            "p2",
            &json!({ "name": "summarize" }),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(get_p.content.contains("Summarize"));

    assert!(seen_session_header.load(Ordering::Relaxed) >= 4);
    client.close().await;
}

#[tokio::test]
async fn legacy_sse_transport_discovers_endpoint_and_routes_replies() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let (sse_tx, mut sse_rx) = tokio::sync::mpsc::channel::<String>(16);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let (req_line, _headers, body) = read_http_request(&mut stream).await;
            if req_line.starts_with("GET /sse ") {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\r\nevent: endpoint\ndata: /messages?session=1\n\n",
                    )
                    .await;
                let mut rx = std::mem::replace(&mut sse_rx, tokio::sync::mpsc::channel(1).1);
                tokio::spawn(async move {
                    while let Some(msg) = rx.recv().await {
                        let frame = format!("event: message\ndata: {msg}\n\n");
                        if stream.write_all(frame.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            } else if req_line.starts_with("POST /messages") {
                let rpc: serde_json::Value = serde_json::from_str(&body).unwrap_or(json!({}));
                let method = rpc.get("method").and_then(|m| m.as_str()).unwrap_or("");
                if method == "notifications/initialized" {
                    let _ = stream
                        .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    continue;
                }
                let id = rpc.get("id").and_then(|i| i.as_u64()).unwrap_or(1);
                let reply = match method {
                    "initialize" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "protocolVersion": "2024-11-05", "capabilities": { "tools": {} } }
                    }),
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{ "name": "ping", "description": "pong", "inputSchema": { "type": "object" } }]
                        }
                    }),
                    _ => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": "sse-pong" }] }
                    }),
                };
                let _ = sse_tx.send(reply.to_string()).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        }
    });

    let server_cfg = McpServerConfig {
        name: "sse-srv".into(),
        transport: McpTransportKind::Sse,
        command: String::new(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
        url: Some(format!("{base}/sse")),
        headers: BTreeMap::new(),
        oauth: None,
        enabled: true,
        tools: vec![],
        resources: true,
        prompts: true,
    };
    let settings = McpSettings {
        enabled: true,
        startup_timeout_secs: 5,
        call_timeout_secs: 5,
        servers: vec![server_cfg.clone()],
    };
    let client = connect_mcp_server(&server_cfg, &settings).await.unwrap();
    assert_eq!(client.transport_label(), "sse");
    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools[0].name, "ping");
    let res = client.call_tool("ping", &json!({})).await.unwrap();
    assert_eq!(res, "sse-pong");
}

#[tokio::test]
async fn oauth_manager_persists_private_cache_file() {
    let tmp = tempfile::tempdir().unwrap();
    let cache_path = tmp.path().join("tok.json");
    let cached = CachedToken {
        access_token: "persisted-tok".into(),
        refresh_token: Some("rt".into()),
        token_type: Some("Bearer".into()),
        expires_at: Some(u64::MAX),
        scope: None,
    };
    std::fs::write(&cache_path, serde_json::to_vec(&cached).unwrap()).unwrap();

    let mgr = OAuthTokenManager::new(
        McpOAuthConfig {
            token_cache_path: Some(cache_path),
            ..Default::default()
        },
        "https://mcp.example.com".into(),
        reqwest::Client::new(),
    );
    assert_eq!(mgr.bearer_token().await.unwrap(), "persisted-tok");
}
