//! Per-session loopback reverse proxy for native 60–144 FPS live iframe browsing.
//!
//! Binds an ephemeral `127.0.0.1:0` listener per Luna session so every root-relative
//! asset, API call, cookie, SPA route, and HMR WebSocket works untouched. Strips
//! iframe-blocking headers (`X-Frame-Options`, HTML `Content-Security-Policy`),
//! rewrites redirects and cookies to stay inside the proxy, and injects the
//! lightweight [`super::bridge`] script into HTML documents.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use tokio::sync::RwLock;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as TungMsg;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::bridge::{build_bridge_script, inject_bridge_into_html};

/// Upper bound on proxied request/response bodies to protect daemon memory.
const MAX_PROXY_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Upstream HTTP timeout for proxied dev-server requests.
const PROXY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Public handle returned to `BrowserPanel.tsx` when starting the native iframe proxy.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProxyInfo {
    pub proxy_origin: String,
    pub iframe_url: String,
    pub bridge_token: String,
    pub upstream_url: String,
}

/// Active loopback proxy listener bound to one Luna session.
pub struct ProxySession {
    pub proxy_origin: String,
    pub bridge_token: String,
    target: Arc<RwLock<Url>>,
    shutdown: CancellationToken,
}

impl ProxySession {
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    pub async fn set_target(&self, url: Url) {
        let mut guard = self.target.write().await;
        *guard = url;
    }

    pub fn info_for(&self, upstream: &Url) -> ProxyInfo {
        let mut iframe_url = self.proxy_origin.clone();
        iframe_url.push_str(upstream.path());
        if let Some(q) = upstream.query() {
            iframe_url.push('?');
            iframe_url.push_str(q);
        }
        if let Some(f) = upstream.fragment() {
            iframe_url.push('#');
            iframe_url.push_str(f);
        }
        ProxyInfo {
            proxy_origin: self.proxy_origin.clone(),
            iframe_url,
            bridge_token: self.bridge_token.clone(),
            upstream_url: upstream.to_string(),
        }
    }
}

#[derive(Clone)]
struct ProxyState {
    target: Arc<RwLock<Url>>,
    proxy_origin: String,
    bridge_token: String,
    http: reqwest::Client,
}

fn new_bridge_token() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("{:032x}", u128::from_be_bytes(bytes))
}

fn origin_of(url: &Url) -> String {
    let scheme = url.scheme();
    let host = url.host_str().unwrap_or("127.0.0.1");
    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match url.port() {
        Some(port) => format!("{scheme}://{host_fmt}:{port}"),
        None => format!("{scheme}://{host_fmt}"),
    }
}

fn effective_port(url: &Url) -> Option<u16> {
    url.port_or_known_default()
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    matches!(trimmed, "localhost" | "127.0.0.1" | "::1")
}

/// Rewrite a `Location` header pointing at the upstream origin (or its loopback
/// alias on the same port) so redirects keep navigating inside the local proxy.
pub fn rewrite_location_header(raw: &str, upstream: &Url, proxy_origin: &str) -> String {
    let Ok(parsed) = Url::parse(raw) else {
        return raw.to_string();
    };
    let same_origin = parsed.scheme() == upstream.scheme()
        && effective_port(&parsed) == effective_port(upstream)
        && match (parsed.host_str(), upstream.host_str()) {
            (Some(a), Some(b)) => {
                a.eq_ignore_ascii_case(b) || (is_loopback_host(a) && is_loopback_host(b))
            }
            _ => false,
        };
    if !same_origin {
        return raw.to_string();
    }
    let mut out = String::from(proxy_origin);
    out.push_str(parsed.path());
    if let Some(q) = parsed.query() {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = parsed.fragment() {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// Relax `Set-Cookie` attributes so cookies stick on plain `http://127.0.0.1:<port>`.
pub fn rewrite_set_cookie_header(raw: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (idx, part) in raw.split(';').enumerate() {
        let trimmed = part.trim();
        if idx == 0 {
            parts.push(trimmed.to_string());
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("domain=") || lower == "secure" {
            continue;
        }
        if lower == "samesite=none" {
            parts.push("SameSite=Lax".to_string());
            continue;
        }
        parts.push(trimmed.to_string());
    }
    parts.join("; ")
}

fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get("upgrade")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

fn build_upstream_url(base: &Url, uri: &Uri, websocket: bool) -> Result<Url, String> {
    let scheme = if websocket {
        if base.scheme() == "https" {
            "wss"
        } else {
            "ws"
        }
    } else {
        base.scheme()
    };
    let host = base
        .host_str()
        .ok_or_else(|| "Upstream URL missing host".to_string())?;
    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
    let raw = match base.port() {
        Some(port) => format!("{scheme}://{host_fmt}:{port}{path_and_query}"),
        None => format!("{scheme}://{host_fmt}{path_and_query}"),
    };
    Url::parse(&raw).map_err(|e| format!("Invalid proxied URL '{raw}': {e}"))
}

fn host_authority(url: &Url) -> String {
    let host = url.host_str().unwrap_or("127.0.0.1");
    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match url.port() {
        Some(port) => format!("{host_fmt}:{port}"),
        None => host_fmt,
    }
}

async fn handle_proxy_request(State(st): State<ProxyState>, req: Request<Body>) -> Response {
    let upstream_base = st.target.read().await.clone();

    if is_websocket_upgrade(req.headers()) {
        return handle_ws_upgrade(st, upstream_base, req).await;
    }

    let (parts, body) = req.into_parts();
    let upstream_url = match build_upstream_url(&upstream_base, &parts.uri, false) {
        Ok(u) => u,
        Err(err) => return (StatusCode::BAD_GATEWAY, err).into_response(),
    };
    let req_bytes = match to_bytes(body, MAX_PROXY_BODY_BYTES).await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("Proxy request body too large: {err}"),
            )
                .into_response()
        }
    };

    let upstream_origin = origin_of(&upstream_base);
    let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let mut builder = st
        .http
        .request(method.clone(), upstream_url)
        .timeout(PROXY_REQUEST_TIMEOUT);

    for (name, value) in &parts.headers {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop_header(&lower)
            || lower == "host"
            || lower == "accept-encoding"
            || lower == "content-length"
        {
            continue;
        }
        if lower == "origin" {
            builder = builder.header("origin", upstream_origin.as_str());
            continue;
        }
        if lower == "referer" {
            if let Ok(raw_ref) = value.to_str() {
                let rewritten = raw_ref.replacen(&st.proxy_origin, &upstream_origin, 1);
                builder = builder.header("referer", rewritten);
                continue;
            }
        }
        builder = builder.header(name.as_str(), value.as_bytes());
    }
    builder = builder.header("host", host_authority(&upstream_base));
    builder = builder.header("accept-encoding", "identity");

    if !req_bytes.is_empty() && !matches!(parts.method, Method::GET | Method::HEAD) {
        builder = builder.body(req_bytes.to_vec());
    }

    let resp = match builder.send().await {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Preview proxy failed to reach {upstream_origin}: {err}"),
            )
                .into_response()
        }
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let resp_headers = resp.headers().clone();
    let content_type = resp_headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_html = content_type.contains("text/html") && parts.method != Method::HEAD;

    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Preview proxy failed reading response: {err}"),
            )
                .into_response()
        }
    };

    let mut out_headers = HeaderMap::new();
    for (name, value) in &resp_headers {
        let lower = name.as_str().to_ascii_lowercase();
        if is_hop_by_hop_header(&lower)
            || lower == "x-frame-options"
            || lower == "content-security-policy-report-only"
            || (is_html
                && (lower == "content-security-policy"
                    || lower == "content-length"
                    || lower == "content-encoding"))
        {
            continue;
        }
        if lower == "location" {
            if let Ok(raw_loc) = value.to_str() {
                let rewritten = rewrite_location_header(raw_loc, &upstream_base, &st.proxy_origin);
                if let Ok(hv) = HeaderValue::from_str(&rewritten) {
                    out_headers.append(name.clone(), hv);
                    continue;
                }
            }
        }
        if lower == "set-cookie" {
            if let Ok(raw_cookie) = value.to_str() {
                let rewritten = rewrite_set_cookie_header(raw_cookie);
                if let Ok(hv) = HeaderValue::from_str(&rewritten) {
                    out_headers.append(name.clone(), hv);
                    continue;
                }
            }
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            out_headers.append(hn, hv);
        }
    }

    let body = if is_html {
        let html = String::from_utf8_lossy(&bytes);
        let script = build_bridge_script(&upstream_origin, &st.proxy_origin, &st.bridge_token);
        let injected = inject_bridge_into_html(&html, &script);
        Body::from(injected)
    } else {
        Body::from(bytes)
    };

    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = out_headers;
    response
}

async fn handle_ws_upgrade(st: ProxyState, upstream_base: Url, req: Request<Body>) -> Response {
    let (mut parts, _body) = req.into_parts();
    let upstream_ws_url = match build_upstream_url(&upstream_base, &parts.uri, true) {
        Ok(u) => u,
        Err(err) => return (StatusCode::BAD_GATEWAY, err).into_response(),
    };
    let protocols: Vec<String> = parts
        .headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .map(|raw| {
            raw.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut ws_upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &st).await {
        Ok(w) => w,
        Err(err) => return err.into_response(),
    };
    if !protocols.is_empty() {
        ws_upgrade = ws_upgrade.protocols(protocols.clone());
    }

    let upstream_origin = origin_of(&upstream_base);
    ws_upgrade.on_upgrade(move |client_ws| async move {
        let Ok(mut ws_req) = upstream_ws_url.as_str().into_client_request() else {
            return;
        };
        if let Ok(hv) = HeaderValue::from_str(&upstream_origin) {
            ws_req.headers_mut().insert("origin", hv);
        }
        if !protocols.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(&protocols.join(", ")) {
                ws_req.headers_mut().insert("sec-websocket-protocol", hv);
            }
        }
        let Ok((upstream_ws, _)) = tokio_tungstenite::connect_async(ws_req).await else {
            return;
        };
        pump_ws(client_ws, upstream_ws).await;
    })
}

async fn pump_ws(
    client: WebSocket,
    upstream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    let (mut c_tx, mut c_rx) = client.split();
    let (mut u_tx, mut u_rx) = upstream.split();

    let c_to_u = tokio::spawn(async move {
        while let Some(Ok(msg)) = c_rx.next().await {
            let out = match msg {
                AxumWsMsg::Text(t) => TungMsg::Text(t.as_str().to_string().into()),
                AxumWsMsg::Binary(b) => TungMsg::Binary(b),
                AxumWsMsg::Ping(p) => TungMsg::Ping(p),
                AxumWsMsg::Pong(p) => TungMsg::Pong(p),
                AxumWsMsg::Close(_) => {
                    let _ = u_tx.send(TungMsg::Close(None)).await;
                    break;
                }
            };
            if u_tx.send(out).await.is_err() {
                break;
            }
        }
    });

    let u_to_c = tokio::spawn(async move {
        while let Some(Ok(msg)) = u_rx.next().await {
            let out = match msg {
                TungMsg::Text(t) => AxumWsMsg::Text(t.as_str().to_string().into()),
                TungMsg::Binary(b) => AxumWsMsg::Binary(b),
                TungMsg::Ping(p) => AxumWsMsg::Ping(p),
                TungMsg::Pong(p) => AxumWsMsg::Pong(p),
                TungMsg::Close(_) => {
                    let _ = c_tx.send(AxumWsMsg::Close(None)).await;
                    break;
                }
                TungMsg::Frame(_) => continue,
            };
            if c_tx.send(out).await.is_err() {
                break;
            }
        }
    });

    tokio::select! {
        _ = c_to_u => {},
        _ = u_to_c => {},
    }
}

/// Spawn a dedicated loopback reverse proxy listener for one Luna session.
pub async fn spawn_proxy_session(target_url: Url) -> Result<ProxySession, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to bind preview proxy listener: {e}"))?;
    let addr: SocketAddr = listener
        .local_addr()
        .map_err(|e| format!("failed to read proxy listener address: {e}"))?;
    let proxy_origin = format!("http://127.0.0.1:{}", addr.port());
    let bridge_token = new_bridge_token();
    let target = Arc::new(RwLock::new(target_url));
    let shutdown = CancellationToken::new();

    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROXY_REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("failed to build preview proxy HTTP client: {e}"))?;

    let state = ProxyState {
        target: target.clone(),
        proxy_origin: proxy_origin.clone(),
        bridge_token: bridge_token.clone(),
        http,
    };

    let app = Router::new()
        .fallback(handle_proxy_request)
        .with_state(state);

    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                stop.cancelled().await;
            })
            .await;
    });

    Ok(ProxySession {
        proxy_origin,
        bridge_token,
        target,
        shutdown,
    })
}
