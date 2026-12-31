use std::io::Cursor;
use std::path::PathBuf;

use super::*;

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
fn crop_png_respects_bounds_and_padding() {
    let img = image::RgbaImage::from_pixel(200, 100, image::Rgba([10, 20, 30, 255]));
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    let cropped = crop_png(&buf.into_inner(), 20.0, 10.0, 40.0, 30.0, true).unwrap();
    let decoded = image::load_from_memory(&cropped).unwrap();
    assert_eq!(decoded.width(), 60); // 40 + 10 left + 10 right
    assert_eq!(decoded.height(), 50); // 30 + 10 top + 10 bottom
}

#[test]
fn format_helpers_include_selector_and_changes() {
    let rect = serde_json::json!({ "x": 10, "y": 20, "width": 100, "height": 40 });
    let el = serde_json::json!({
        "selector": "button.primary",
        "dom_path": "main > button.primary",
        "text": "Save",
        "styles": { "fontSize": "14px", "padding": "8px 16px" }
    });
    let cap = format_capture_context(
        "element",
        "http://localhost:5173/",
        "App",
        &rect,
        Some(&el),
        Some("make bigger"),
    );
    assert!(cap.contains("button.primary"));
    assert!(cap.contains("make bigger"));

    let changes = vec![serde_json::json!({
        "selector": "button.primary",
        "summary": "Move button by (+12px, +0px)"
    })];
    let diff = format_visual_changes_context("http://localhost:5173/", "App", &changes, None);
    assert!(diff.contains("1 edit"));
    assert!(diff.contains("Move button by (+12px, +0px)"));
}
