use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;
use std::time::{Duration, Instant};

/// How long an exchanged web session stays valid.
const SESSION_TTL: Duration = Duration::from_secs(24 * 60 * 60);

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

use axum::http::HeaderMap;
use rand::RngCore;

/// Manages authentication tokens and the Host/Origin trust fence for the web UI.
pub struct WebAuthState {
    /// Cryptographically random process launch token passed in the initial URL query.
    pub launch_token: String,
    /// Launch token is single-use: consumed on first successful exchange.
    launch_consumed: AtomicBool,
    /// Reusable owner-only local token for same-user CLI/TUI clients so they
    /// never consume the single-use browser launch token.
    local_cli_token: String,
    /// Active authorized session cookies issued after exchanging the launch token,
    /// with the instant each expires.
    authorized_sessions: RwLock<HashMap<String, Instant>>,
    /// Bound listener host (e.g. "127.0.0.1").
    pub bound_host: String,
    /// Extra accepted authorities specified via `--trusted-host`.
    pub trusted_hosts: Vec<String>,
}

impl WebAuthState {
    pub fn new(
        bound_host: String,
        trusted_hosts: Vec<String>,
        static_token: Option<String>,
    ) -> Self {
        let launch_token = static_token.unwrap_or_else(|| {
            let mut bytes = [0u8; 16];
            rand::thread_rng().fill_bytes(&mut bytes);
            format!("{:032x}", u128::from_be_bytes(bytes))
        });

        let local_cli_token = {
            let mut bytes = [0u8; 16];
            rand::thread_rng().fill_bytes(&mut bytes);
            format!("{:032x}", u128::from_be_bytes(bytes))
        };

        Self {
            launch_token,
            launch_consumed: AtomicBool::new(false),
            local_cli_token,
            authorized_sessions: RwLock::new(HashMap::new()),
            bound_host,
            trusted_hosts,
        }
    }

    /// Validate the launch token and issue a new authorized session token.
    ///
    /// On loopback-only listeners (`127.0.0.1`, `localhost`, `::1` with no extra
    /// `--trusted-host`), the token is reusable for the server's lifetime so the
    /// user can open the same URL across multiple local browsers or profiles.
    /// On non-loopback / proxied listeners it stays strictly single-use so a
    /// leaked URL in logs or scrollback cannot mint sessions remotely.
    pub fn exchange_launch_token(&self, token: &str) -> Option<String> {
        if !constant_time_eq(token.trim(), &self.launch_token) {
            return None;
        }
        let reusable_local = is_loopback_host(&self.bound_host) && self.trusted_hosts.is_empty();
        if !reusable_local && self.launch_consumed.swap(true, Ordering::SeqCst) {
            return None;
        }
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        let session_token = format!("{:032x}", u128::from_be_bytes(bytes));
        if let Ok(mut set) = self.authorized_sessions.write() {
            set.insert(session_token.clone(), Instant::now() + SESSION_TTL);
        }
        Some(session_token)
    }

    pub fn local_cli_token(&self) -> &str {
        &self.local_cli_token
    }

    pub fn is_local_token_authorized(&self, token: &str) -> bool {
        constant_time_eq(token.trim(), &self.local_cli_token)
    }

    /// Check if a session cookie token is valid.
    pub fn is_session_authorized(&self, token: &str) -> bool {
        if let Ok(mut set) = self.authorized_sessions.write() {
            let now = Instant::now();
            set.retain(|_, expiry| *expiry > now);
            set.contains_key(token)
        } else {
            false
        }
    }

    /// Host / Origin trust fence: verify that the incoming Host and Origin headers
    /// match the bound address, localhost loopback, or an explicitly trusted host.
    pub fn verify_trust_fence(&self, headers: &HeaderMap) -> bool {
        if let Some(host_val) = headers.get("host").and_then(|v| v.to_str().ok()) {
            let host_only = host_val.split(':').next().unwrap_or(host_val);
            if !self.is_host_trusted(host_only) {
                return false;
            }
        }

        if let Some(origin_val) = headers.get("origin").and_then(|v| v.to_str().ok()) {
            // An Origin that cannot be parsed (for example `null` from a sandboxed frame) must not
            // slip past the fence by leaving the host unchecked.
            let Ok(parsed) = url::Url::parse(origin_val) else {
                return false;
            };
            if !parsed
                .host_str()
                .is_some_and(|host| self.is_host_trusted(host))
            {
                return false;
            }
        }

        true
    }

    fn is_host_trusted(&self, host: &str) -> bool {
        // Direct loopback checks
        if host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]" {
            return true;
        }
        if host == self.bound_host {
            return true;
        }
        // Check trusted hosts list
        for trusted in &self.trusted_hosts {
            let trusted_only = trusted.split(':').next().unwrap_or(trusted);
            if host.eq_ignore_ascii_case(trusted_only) {
                return true;
            }
        }
        false
    }
}

/// Helper to test if a string represents an unspecified/wildcard IP address.
pub fn is_wildcard_host(host: &str) -> bool {
    let clean = host.trim().trim_matches('[').trim_matches(']');
    if clean == "0.0.0.0" || clean == "::" {
        return true;
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return ip.is_unspecified();
    }
    false
}

/// Helper to test if a string represents a loopback address.
pub fn is_loopback_host(host: &str) -> bool {
    let clean = host.trim().trim_matches('[').trim_matches(']');
    if clean == "127.0.0.1" || clean == "localhost" || clean == "::1" {
        return true;
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_token_is_single_use_on_non_loopback() {
        let auth = WebAuthState::new("0.0.0.0".into(), Vec::new(), Some("launch-token".into()));
        let session = auth
            .exchange_launch_token("launch-token")
            .expect("first exchange");
        assert!(auth.is_session_authorized(&session));
        assert!(
            auth.exchange_launch_token("launch-token").is_none(),
            "second exchange must fail on non-loopback listener"
        );
    }

    #[test]
    fn launch_token_is_reusable_on_loopback() {
        let auth = WebAuthState::new("127.0.0.1".into(), Vec::new(), Some("launch-token".into()));
        let first = auth
            .exchange_launch_token("launch-token")
            .expect("first loopback exchange");
        let second = auth
            .exchange_launch_token("launch-token")
            .expect("second loopback exchange for another browser");
        assert_ne!(first, second);
        assert!(auth.is_session_authorized(&first));
        assert!(auth.is_session_authorized(&second));
    }

    #[test]
    fn trust_fence_rejects_an_origin_it_cannot_parse() {
        let auth = WebAuthState::new("127.0.0.1".into(), Vec::new(), Some("launch-token".into()));
        let mut headers = HeaderMap::new();
        headers.insert("host", "localhost:8080".parse().unwrap());

        headers.insert("origin", "null".parse().unwrap());
        assert!(!auth.verify_trust_fence(&headers));

        headers.insert("origin", "http://localhost:8080".parse().unwrap());
        assert!(auth.verify_trust_fence(&headers));

        headers.insert("origin", "https://evil.example".parse().unwrap());
        assert!(!auth.verify_trust_fence(&headers));
    }
}
