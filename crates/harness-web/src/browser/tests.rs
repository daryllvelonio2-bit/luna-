use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use harness_core::{Config, Tool};
use tokio_util::sync::CancellationToken;

use super::tool::BrowserTool;
use super::*;
use crate::state::WebState;

async fn test_web_state() -> (tempfile::TempDir, Arc<WebState>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("luna");
    let ws_dir = tmp.path().join("ws");
    std::fs::create_dir_all(&data_dir).expect("mkdir data");
    std::fs::create_dir_all(&ws_dir).expect("mkdir ws");

    let mut cfg = Config::default();
    cfg.paths.workspace_root = ws_dir;
    cfg.paths.sessions_db = data_dir.join("sessions.db");
    cfg.paths.credentials = data_dir.join("credentials.json");
    cfg.paths.models_cache = data_dir.join("models_cache.json");
    cfg.paths.skills_dir = data_dir.join("skills");
    cfg.paths.todos_dir = data_dir.join("todos");

    let state = WebState::new(
        cfg,
        "127.0.0.1".to_string(),
        Vec::new(),
        Some("tok".into()),
        false,
    )
    .await
    .expect("web state");
    (tmp, state)
}

#[test]
fn browser_session_name_sanitizes_special_chars() {
    assert_eq!(browser_session_name("s123"), "luna-s123");
    assert_eq!(browser_session_name("a/b:c d"), "luna-a-b-c-d");
    assert_eq!(browser_session_name(""), "luna-default");
}

#[test]
fn validate_browser_url_enforces_scheme_and_origin_policy() {
    // Local & private allowed by default.
    assert_eq!(
        validate_browser_url("localhost:5173", false).unwrap(),
        "http://localhost:5173/"
    );
    assert_eq!(
        validate_browser_url("http://127.0.0.1:3080/chat", false).unwrap(),
        "http://127.0.0.1:3080/chat"
    );
    assert_eq!(
        validate_browser_url("http://192.168.1.42:3000", false).unwrap(),
        "http://192.168.1.42:3000/"
    );
    // Public blocked by default, allowed when opted in.
    assert!(validate_browser_url("https://example.com", false).is_err());
    assert_eq!(
        validate_browser_url("https://example.com", true).unwrap(),
        "https://example.com/"
    );
    // Dangerous schemes and link-local metadata always blocked.
    assert!(validate_browser_url("file:///etc/passwd", true).is_err());
    assert!(validate_browser_url("javascript:alert(1)", true).is_err());
    assert!(validate_browser_url("http://169.254.169.254/latest/meta-data", true).is_err());
}

#[test]
fn resolve_from_dirs_finds_matching_binary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("agent-browser");
    std::fs::write(&exe, b"").expect("touch");
    let found = resolve_from_dirs(
        std::slice::from_ref(&dir.path().to_path_buf()),
        &["agent-browser"],
    );
    assert_eq!(found.as_deref(), Some(exe.to_string_lossy().as_ref()));
    assert_eq!(resolve_from_dirs(&[PathBuf::new()], &["missing-bin"]), None);
}

#[test]
fn crop_png_respects_bounds_padding_and_errors() {
    let img = image::RgbaImage::from_pixel(200, 100, image::Rgba([10, 20, 30, 255]));
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    let png = buf.into_inner();

    let cropped = crop_png(&png, 20.0, 10.0, 40.0, 30.0, true).unwrap();
    let decoded = image::load_from_memory(&cropped).unwrap();
    assert_eq!(decoded.width(), 60); // 40 + 10 left + 10 right
    assert_eq!(decoded.height(), 50); // 30 + 10 top + 10 bottom

    // Clamp at image edges when element sits in top-left corner.
    let edge = crop_png(&png, 0.0, 0.0, 20.0, 15.0, true).unwrap();
    let edge_decoded = image::load_from_memory(&edge).unwrap();
    assert_eq!(edge_decoded.width(), 30);
    assert_eq!(edge_decoded.height(), 25);

    // Invalid PNG bytes return an error rather than panicking.
    assert!(crop_png(b"not-a-png", 0.0, 0.0, 10.0, 10.0, false).is_err());
}

#[test]
fn format_helpers_include_icon_metadata_html_and_multiple_edits() {
    let rect = serde_json::json!({ "x": 10, "y": 20, "width": 24, "height": 24 });
    let el = serde_json::json!({
        "selector": "button.icon-btn > svg.lucide-globe",
        "dom_path": "header > button.icon-btn > svg.lucide-globe",
        "classes": ["lucide", "lucide-globe"],
        "role": "img",
        "aria_label": "Open browser",
        "src": "/icons/globe.svg",
        "href": "/browser",
        "text": "",
        "styles": { "width": "16px", "height": "16px", "color": "rgb(255, 255, 255)" },
        "outer_html": "<svg class=\"lucide lucide-globe\" viewBox=\"0 0 24 24\"><circle cx=\"12\" cy=\"12\" r=\"10\"/></svg>"
    });
    let cap = format_capture_context(
        "element",
        "http://localhost:5173/",
        "App",
        &rect,
        Some(&el),
        Some("make this icon cleaner"),
    );
    assert!(cap.contains("button.icon-btn > svg.lucide-globe"));
    assert!(cap.contains("Classes: lucide lucide-globe"));
    assert!(cap.contains("Role: img"));
    assert!(cap.contains("Aria-label: \"Open browser\""));
    assert!(cap.contains("Src: /icons/globe.svg"));
    assert!(cap.contains("Href: /browser"));
    assert!(cap.contains("```html"));
    assert!(cap.contains("<circle cx=\"12\" cy=\"12\" r=\"10\"/>"));
    assert!(cap.contains("make this icon cleaner"));

    let changes = vec![
        serde_json::json!({
            "selector": "button.primary",
            "summary": "Move button by (+12px, +0px)"
        }),
        serde_json::json!({
            "selector": "h1.hero",
            "summary": "Change text on h1: \"Old\" → \"New\""
        }),
    ];
    let diff = format_visual_changes_context(
        "http://localhost:5173/",
        "App",
        &changes,
        Some("keep mobile layout responsive"),
    );
    assert!(diff.contains("2 edits"));
    assert!(diff.contains("Move button by (+12px, +0px)"));
    assert!(diff.contains("Change text on h1"));
    assert!(diff.contains("keep mobile layout responsive"));
}

#[test]
fn scripts_builders_embed_runtime_outer_html_and_args() {
    assert!(scripts::INSTALL_EDITOR_JS.contains("outer_html"));
    assert!(scripts::INSTALL_EDITOR_JS.contains("#__luna_editor_overlay"));
    let inspect = scripts::inspect_at_js(12.5, 44.0);
    assert!(inspect.contains("inspectAt(12.5, 44.0)"));
    let select = scripts::select_at_js(8.0, 9.5);
    assert!(select.contains("selectAt(8.0, 9.5)"));
    let edit = scripts::apply_edit_js(r#"{"action":"move","dx":10,"dy":-4}"#);
    assert!(edit.contains(r#"applyEdit({"action":"move","dx":10,"dy":-4})"#));
}

#[tokio::test]
async fn browser_manager_tracks_and_clears_sessions() {
    let mgr = BrowserManager::new();
    mgr.update_state("s-one", |s| {
        s.open = true;
        s.url = "http://localhost:5173/".to_string();
        s.changes_count = 2;
    })
    .await;
    mgr.update_state("s-two", |s| {
        s.open = true;
        s.url = "http://localhost:3000/".to_string();
    })
    .await;
    let _ = mgr.session_lock("s-one").await;
    assert_eq!(mgr.session_ids().await.len(), 2);

    close_all(&mgr).await;
    assert!(mgr.session_ids().await.is_empty());
    let reset = mgr.get_state("s-one").await;
    assert!(!reset.open);
    assert!(reset.url.is_empty());
    assert_eq!(reset.changes_count, 0);
}

#[tokio::test]
async fn browser_tool_reports_state_and_closes_without_spawning_browser() {
    let (_tmp, state) = test_web_state().await;
    let tool = BrowserTool::new(Arc::downgrade(&state), "sess-tool-1");
    assert_eq!(tool.name(), "browser");
    let params = tool.parameters();
    let actions = params
        .pointer("/properties/action/enum")
        .and_then(|v| v.as_array())
        .expect("action enum");
    assert!(actions.iter().any(|v| v.as_str() == Some("reload")));
    assert!(actions.iter().any(|v| v.as_str() == Some("screenshot")));
    assert!(actions.iter().any(|v| v.as_str() == Some("inspect")));
    assert!(params.pointer("/properties/force").is_some());

    // Fail-closed mutating classification: only pure reads are non-mutating.
    assert!(tool.is_mutating());
    for ro in ["state", "screenshot", "inspect"] {
        assert!(
            !tool.is_mutating_call(&serde_json::json!({ "action": ro })),
            "{ro} must be read-only"
        );
    }
    for rw in [
        "open", "reload", "back", "forward", "viewport", "click", "type", "press", "wheel",
        "close", "unknown",
    ] {
        assert!(
            tool.is_mutating_call(&serde_json::json!({ "action": rw })),
            "{rw} must be mutating"
        );
    }

    state
        .browser
        .update_state("sess-tool-1", |s| {
            s.open = true;
            s.url = "http://localhost:5173/dashboard".to_string();
            s.title = "Dashboard".to_string();
            s.revision = 7;
        })
        .await;

    let cancel = CancellationToken::new();
    let res = tool
        .execute("call-1", &serde_json::json!({ "action": "state" }), &cancel)
        .await
        .expect("state ok");
    assert!(!res.is_error);
    let parsed: serde_json::Value = serde_json::from_str(&res.content).expect("json");
    assert_eq!(
        parsed.get("url").and_then(|v| v.as_str()),
        Some("http://localhost:5173/dashboard")
    );
    assert_eq!(parsed.get("open").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(parsed.get("revision").and_then(|v| v.as_u64()), Some(7));

    // Navigation (reload/back/forward/open) is non-blocking even with unsaved edits:
    // it bumps nav_seq so the live 60fps iframe caches edits, drafts, and selection across reload.
    state
        .browser
        .update_state("sess-tool-1", |s| {
            s.changes_count = 2;
        })
        .await;
    let before_seq = state.browser.get_state("sess-tool-1").await.nav_seq;
    for nonblocking in ["reload", "back", "forward", "open"] {
        let mut payload = serde_json::json!({ "action": nonblocking });
        if nonblocking == "open" {
            payload["url"] = serde_json::json!("http://localhost:5173/");
        }
        let res = tool.execute("call-nav", &payload, &cancel).await.unwrap();
        assert!(
            !res.is_error,
            "{nonblocking} must not block on unsaved edits: {}",
            res.content
        );
        let st = state.browser.get_state("sess-tool-1").await;
        assert!(
            st.nav_seq > before_seq,
            "{nonblocking} must bump nav_seq to signal live iframe"
        );
    }

    // Closing still guards unsaved visual preview edits unless force=true.
    let blocked = tool
        .execute(
            "call-close",
            &serde_json::json!({ "action": "close" }),
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        blocked.is_error,
        "close must refuse when unsaved edits exist"
    );
    assert!(
        blocked.content.contains("unsaved visual preview edit"),
        "unexpected error for close: {}",
        blocked.content
    );

    // force: true explicitly overrides the guard.
    let closed = tool
        .execute(
            "call-2",
            &serde_json::json!({ "action": "close", "force": true }),
            &cancel,
        )
        .await
        .expect("force close ok");
    assert!(!closed.is_error);
    assert!(!state.browser.get_state("sess-tool-1").await.open);
}

#[tokio::test]
async fn browser_routes_enforce_auth_and_validate_requests() {
    let (_tmp, state) = test_web_state().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = crate::routes::create_router(state.clone());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base = format!("http://{addr}");

    // Unauthenticated requests must be rejected.
    let anon = reqwest::Client::new();
    let unauth = anon
        .get(format!("{base}/api/sessions/s1/browser/state"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Exchange launch token for a session cookie (same helper as plugin_routes tests).
    let session_token = state.auth.exchange_launch_token("tok").unwrap();
    let mut auth_headers = reqwest::header::HeaderMap::new();
    auth_headers.insert(
        reqwest::header::COOKIE,
        format!("luna_session={session_token}").parse().unwrap(),
    );
    let client = reqwest::Client::builder()
        .default_headers(auth_headers)
        .build()
        .unwrap();

    // State returns clean metadata even before a tab is opened.
    let st_res = client
        .get(format!("{base}/api/sessions/s1/browser/state"))
        .send()
        .await
        .unwrap();
    assert_eq!(st_res.status(), reqwest::StatusCode::OK);
    let st: serde_json::Value = st_res.json().await.unwrap();
    assert_eq!(st.get("open").and_then(|v| v.as_bool()), Some(false));
    assert!(st.get("available").and_then(|v| v.as_bool()).is_some());

    // Policy & argument validation always returns 400 (even without Chrome).
    let bad_scheme = client
        .post(format!("{base}/api/sessions/s1/browser/open"))
        .json(&serde_json::json!({ "url": "file:///etc/passwd", "allow_public": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_scheme.status(), reqwest::StatusCode::BAD_REQUEST);

    let public_blocked = client
        .post(format!("{base}/api/sessions/s1/browser/open"))
        .json(&serde_json::json!({ "url": "https://example.com", "allow_public": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(public_blocked.status(), reqwest::StatusCode::BAD_REQUEST);

    let bad_nav = client
        .post(format!("{base}/api/sessions/s1/browser/nav"))
        .json(&serde_json::json!({ "action": "teleport" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_nav.status(), reqwest::StatusCode::BAD_REQUEST);

    let bad_interact = client
        .post(format!("{base}/api/sessions/s1/browser/interact"))
        .json(&serde_json::json!({ "kind": "explode" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_interact.status(), reqwest::StatusCode::BAD_REQUEST);

    let bad_capture = client
        .post(format!("{base}/api/sessions/s1/browser/capture"))
        .json(&serde_json::json!({ "mode": "fullpage", "x": 0, "y": 0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_capture.status(), reqwest::StatusCode::BAD_REQUEST);

    // Close clears cached session state cleanly.
    state
        .browser
        .update_state("s1", |s| {
            s.open = true;
            s.url = "http://localhost:5173/".to_string();
        })
        .await;
    let close_res = client
        .post(format!("{base}/api/sessions/s1/browser/close"))
        .send()
        .await
        .unwrap();
    assert_eq!(close_res.status(), reqwest::StatusCode::OK);
    assert!(!state.browser.get_state("s1").await.open);

    srv.abort();
}

/// Real Chromium E2E test driven through `agent-browser` against a local HTTP fixture page.
///
/// Run explicitly on machines with `agent-browser` + Chromium installed:
/// `cargo test -p harness-web e2e_real_agent_browser_flow -- --ignored --nocapture`
#[tokio::test]
#[ignore = "requires agent-browser CLI and Chromium"]
async fn e2e_real_agent_browser_flow() {
    use axum::response::Html;
    use axum::routing::get;

    let bin = resolve_agent_browser_bin().expect("agent-browser must be installed");
    let app = axum::Router::new().route(
        "/",
        get(|| async {
            Html(
                r#"<!doctype html>
<html>
<head><title>Luna E2E Fixture</title></head>
<body style="margin:0;padding:24px;font-family:sans-serif">
  <h1 id="hero" style="margin:0 0 12px 0">Hello Luna</h1>
  <button id="icon-btn" class="primary" aria-label="Spark" style="padding:8px 16px">
    <svg id="spark-icon" width="16" height="16" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/></svg>
    <span>Click me</span>
  </button>
  <ul id="items"><li>One</li><li>Two</li></ul>
</body>
</html>"#,
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let b_session = format!("luna-e2e-{}", uuid::Uuid::new_v4());
    let url = format!("http://{addr}/");
    let res = run_agent_browser(&bin, &b_session, &["open", &url], None).await;
    assert!(res.is_ok(), "open failed: {:?}", res.err());

    let el = eval_json(&bin, &b_session, &scripts::inspect_at_js(60.0, 90.0))
        .await
        .expect("inspect");
    assert!(
        el.get("outer_html")
            .and_then(|v| v.as_str())
            .is_some_and(|h| !h.is_empty()),
        "expected outer_html in inspect payload: {el}"
    );

    let edited = eval_json(
        &bin,
        &b_session,
        &scripts::apply_edit_js(r##"{"action":"text","selector":"#hero","text":"Updated"}"##),
    )
    .await
    .expect("edit text");
    assert_eq!(
        edited
            .get("changes")
            .and_then(|v| v.as_array())
            .map(|a| a.len()),
        Some(1)
    );

    let moved = eval_json(
        &bin,
        &b_session,
        &scripts::apply_edit_js(r##"{"action":"move","selector":"#icon-btn","dx":20,"dy":8}"##),
    )
    .await
    .expect("move");
    assert_eq!(
        moved
            .get("changes")
            .and_then(|v| v.as_array())
            .map(|a| a.len()),
        Some(2)
    );

    let shot = screenshot_png_bytes(&bin, &b_session)
        .await
        .expect("screenshot");
    assert!(shot.starts_with(b"\x89PNG"));

    let _ = run_agent_browser(&bin, &b_session, &["reload"], None).await;
    let after_reload = eval_json(&bin, &b_session, scripts::SNAPSHOT_JS)
        .await
        .expect("snapshot");
    assert_eq!(
        after_reload
            .get("changes")
            .and_then(|v| v.as_array())
            .map(|a| a.len()),
        Some(0)
    );

    let _ = run_agent_browser(&bin, &b_session, &["close"], None).await;
    srv.abort();
}

#[test]
fn bridge_injection_places_script_before_body_end_and_escapes_tokens() {
    let script = bridge::build_bridge_script(
        "http://127.0.0.1:8082",
        "http://127.0.0.1:54321",
        "tok\"123",
    );
    assert!(script.contains("data-luna-bridge=\"1\""));
    assert!(script.contains("\"tok\\\"123\""));
    assert!(script.contains("__luna_bridge_cache_v1"));
    assert!(script.contains("collectInputDrafts"));
    assert!(script.contains("restoreCache"));

    let html = "<html><head><title>App</title></head><body><h1>Hi</h1></BODY></html>";
    let injected = bridge::inject_bridge_into_html(html, &script);
    let script_idx = injected.find("data-luna-bridge").expect("script injected");
    let body_end_idx = injected
        .to_ascii_lowercase()
        .find("</body>")
        .expect("body end");
    assert!(script_idx < body_end_idx);

    let fragment = "<div>no body</div>";
    assert!(bridge::inject_bridge_into_html(fragment, &script).ends_with(&script));
}

#[test]
fn proxy_header_rewrites_keep_redirects_and_cookies_inside_loopback() {
    let upstream = url::Url::parse("http://127.0.0.1:8082/app").unwrap();
    assert_eq!(
        proxy::rewrite_location_header(
            "http://127.0.0.1:8082/login?next=/home",
            &upstream,
            "http://127.0.0.1:54321"
        ),
        "http://127.0.0.1:54321/login?next=/home"
    );
    assert_eq!(
        proxy::rewrite_location_header(
            "http://localhost:8082/dashboard",
            &upstream,
            "http://127.0.0.1:54321"
        ),
        "http://127.0.0.1:54321/dashboard"
    );
    assert_eq!(
        proxy::rewrite_location_header(
            "https://example.com/oauth",
            &upstream,
            "http://127.0.0.1:54321"
        ),
        "https://example.com/oauth"
    );

    assert_eq!(
        proxy::rewrite_set_cookie_header(
            "sid=abc; Path=/; Domain=127.0.0.1; Secure; HttpOnly; SameSite=None"
        ),
        "sid=abc; Path=/; HttpOnly; SameSite=Lax"
    );
}

#[tokio::test]
async fn proxy_strips_frame_blockers_injects_bridge_and_shuts_down_cleanly() {
    use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
    use axum::response::IntoResponse;

    let app = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                let mut headers = HeaderMap::new();
                headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
                headers.insert(
                    "content-security-policy",
                    HeaderValue::from_static("frame-ancestors 'none'"),
                );
                headers.insert(
                    header::SET_COOKIE,
                    HeaderValue::from_static("app_sid=xyz; Path=/; Secure; HttpOnly"),
                );
                headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                );
                (
                    StatusCode::OK,
                    headers,
                    "<html><body><h1>Hello Live</h1></body></html>",
                )
                    .into_response()
            }),
        )
        .route(
            "/go",
            axum::routing::get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "http://127.0.0.1:9/dest")],
                    "",
                )
                    .into_response()
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = listener.local_addr().unwrap();
    let up_srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (_tmp, state) = test_web_state().await;
    let upstream_url = format!("http://{up_addr}/");
    let info = state
        .browser
        .ensure_proxy("sess-proxy", url::Url::parse(&upstream_url).unwrap())
        .await
        .expect("ensure_proxy");

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let resp = client
        .get(&info.iframe_url)
        .send()
        .await
        .expect("proxy GET");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    assert!(resp.headers().get("x-frame-options").is_none());
    assert!(resp.headers().get("content-security-policy").is_none());
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(set_cookie.contains("app_sid=xyz"));
    assert!(!set_cookie.to_ascii_lowercase().contains("secure"));
    let body = resp.text().await.expect("html body");
    assert!(body.contains("<h1>Hello Live</h1>"));
    assert!(body.contains("data-luna-bridge=\"1\""));
    assert!(body.contains(&info.bridge_token));

    // Closing the session tears down the proxy cleanly.
    close_session(&state.browser, "sess-proxy").await;
    assert!(state.browser.session_ids().await.is_empty());
    up_srv.abort();
}

#[tokio::test]
async fn browser_proxy_open_and_inline_capture_routes_work_over_auth() {
    let (_tmp, state) = test_web_state().await;
    let cookie_tok = state.auth.exchange_launch_token("tok").unwrap();
    let cookie_hdr = format!("luna_session={cookie_tok}");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = crate::routes::create_router(state.clone());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::new();
    let open_res = client
        .post(format!("http://{addr}/api/sessions/s1/browser/proxy/open"))
        .header("cookie", &cookie_hdr)
        .json(&serde_json::json!({ "url": "http://127.0.0.1:5173/" }))
        .send()
        .await
        .expect("proxy open");
    assert_eq!(open_res.status(), reqwest::StatusCode::OK);
    let open_json: serde_json::Value = open_res.json().await.expect("json");
    assert_eq!(open_json["open"], true);
    assert_eq!(open_json["is_local"], true);
    assert!(open_json["proxy_origin"]
        .as_str()
        .is_some_and(|s| s.starts_with("http://127.0.0.1:")));
    assert!(open_json["bridge_token"]
        .as_str()
        .is_some_and(|s| s.len() >= 16));

    // Inline capture returns rich markdown immediately even without headless Chrome.
    let cap_res = client
        .post(format!("http://{addr}/api/sessions/s1/browser/capture"))
        .header("cookie", &cookie_hdr)
        .json(&serde_json::json!({
            "mode": "element",
            "x": 10.0,
            "y": 20.0,
            "url": "http://127.0.0.1:5173/",
            "title": "Dev App",
            "element": {
                "selector": "button.save",
                "dom_path": "main > button.save",
                "classes": ["save"],
                "text": "Save",
                "rect": { "x": 10, "y": 20, "width": 80, "height": 32 },
                "outer_html": "<button class=\"save\">Save</button>"
            }
        }))
        .send()
        .await
        .expect("inline capture");
    assert_eq!(cap_res.status(), reqwest::StatusCode::OK);
    let cap_json: serde_json::Value = cap_res.json().await.expect("json");
    assert!(cap_json["context_markdown"]
        .as_str()
        .is_some_and(|s| s.contains("button.save") && s.contains("<button class=\"save\">")));

    close_session(&state.browser, "s1").await;
    srv.abort();
}
