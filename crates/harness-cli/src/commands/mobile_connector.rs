//! `luna mobile-connector serve`: the built-in mobile connector.
//!
//! This embeds the standalone `luna-mobile-connector` (separate
//! `luna-mobile` project) in the `luna` binary so `/pair` in normal chat
//! works automatically: when no connector answers on loopback, `/pair`
//! spawns this command detached (see `chat::commands::pair`) and mints the
//! code from it. No separate binary to install, and no manual
//! `luna web --token ...` plus `LUNA_WEB_TOKEN=...` dance: when the
//! connector starts without an explicit token, it reuses a running
//! `luna web`'s launch token from `~/.luna/web-server.json`, or spawns a
//! detached `luna web` itself with a persisted static token
//! (`~/.luna/mobile-web-token`) and uses that.
//!
//! Pairing mint/redeem never need the upstream web server; only the proxied
//! phone routes do, which is why a token failure here degrades to
//! pairing-only instead of refusing to start.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use harness_core::{Config, HarnessError};
use harness_web::{run_mobile_connector, MobileConnectorOptions};
use serde::Deserialize;

use crate::commands::web;

/// Startup budget for a freshly spawned detached `luna web` to bind.
const WEB_READY_TIMEOUT_SECS: u64 = 15;
/// Ready-file poll cadence while waiting for a spawned web server.
const WEB_READY_POLL_MS: u64 = 25;

#[derive(Args, Debug, Clone)]
pub struct MobileConnectorCommand {
    #[command(subcommand)]
    pub subcommand: Option<MobileConnectorSub>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum MobileConnectorSub {
    /// Serve the mobile connector on the LAN (default when omitted)
    Serve(MobileConnectorServeArgs),
}

#[derive(Args, Debug, Clone)]
pub struct MobileConnectorServeArgs {
    /// Interface to bind (phones dial this over the LAN)
    #[arg(long, default_value = "0.0.0.0")]
    pub host: String,

    /// Port to listen on
    #[arg(long, default_value_t = 3081)]
    pub port: u16,

    /// Upstream harness web base URL (env `LUNA_WEB_URL`; default loopback 3080)
    #[arg(long)]
    pub luna_url: Option<String>,

    /// Static harness token (env `LUNA_WEB_TOKEN`). Omit to reuse the running
    /// `luna web` token or let the connector start one itself.
    #[arg(long)]
    pub luna_token: Option<String>,

    /// Operator token for non-loopback admin calls (env `CONNECTOR_OPERATOR_TOKEN`)
    #[arg(long)]
    pub operator_token: Option<String>,

    /// Internal flag used by the detached background worker process
    #[arg(long, hide = true)]
    pub daemon_child: bool,

    /// Internal readiness file written after binding (spawn handshake)
    #[arg(long, hide = true)]
    pub ready_file: Option<PathBuf>,
}

impl Default for MobileConnectorServeArgs {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 3081,
            luna_url: None,
            luna_token: None,
            operator_token: None,
            daemon_child: false,
            ready_file: None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ReadyPayload {
    ok: bool,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    port: Option<u16>,
}

/// Whether `base` names this machine (loopback host literal or `localhost`).
pub(crate) fn is_loopback_base(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.trim().to_string())
}

/// The `token` query value from a `luna web` launch URL.
fn token_query_param(launch_url: &str) -> Option<String> {
    let url = url::Url::parse(launch_url).ok()?;
    url.query_pairs()
        .find(|(key, _)| key == "token")
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

fn open_log(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

/// Spawn this `luna` binary detached (own session, stdio to `log_path`) with
/// `args`. Mirrors `web`'s daemon spawn so the child outlives the TUI.
pub(crate) fn spawn_detached_luna(args: &[String], log_path: &Path) -> std::io::Result<Child> {
    let exe = std::env::current_exe()?;
    let log_out = open_log(log_path)?;
    let log_err = log_out.try_clone()?;

    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    cmd.spawn()
}

/// Spawn the built-in connector detached on `port`, log to `log_path`, and
/// hand back the child plus the ready file it will write once bound. Used by
/// `/pair`, which polls the ready file instead of guessing at startup time.
pub(crate) fn spawn_detached_connector(
    port: u16,
    ready_file: &Path,
    log_path: &Path,
) -> Result<Child, String> {
    let args = vec![
        "mobile-connector".to_string(),
        "serve".to_string(),
        "--host".to_string(),
        "0.0.0.0".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--ready-file".to_string(),
        ready_file.display().to_string(),
    ];
    spawn_detached_luna(&args, log_path)
        .map_err(|e| format!("spawning the built-in connector failed: {e}"))
}

/// Ensure a local `luna web` upstream is running when needed, without
/// consuming its single-use browser launch token when `web-local-token` is
/// available:
///
/// 1. A running `luna web` (identity-checked via `web-server.json`): if
///    `web-local-token` exists, return `None` so the connector reads the
///    reusable local token from `runtime_dir` directly; otherwise fall back to
///    its launch token.
/// 2. No web server running and the upstream is loopback: spawn a detached
///    `luna web --daemon-child` (which writes `web-local-token` and
///    `web-server.json`), then let the connector read `web-local-token`.
/// 3. Otherwise `None`: pairing still works; proxied routes fail until a
///    token or local runtime is available.
fn ensure_upstream_token(config: &Config, luna_base: &str) -> Option<String> {
    let runtime = web::runtime_dir(config);
    let local_token_path = runtime.join("web-local-token");

    if let Some(state) = web::read_state(&web::state_file_path(config)) {
        if web::pid_is_luna_web(state.pid) {
            if local_token_path.is_file()
                && std::fs::read_to_string(&local_token_path)
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
            {
                return None;
            }
            return token_query_param(&state.launch_url);
        }
    }

    if !is_loopback_base(luna_base) {
        return None;
    }
    let port = url::Url::parse(luna_base)
        .ok()
        .and_then(|url| url.port())
        .unwrap_or(3080);

    // If web-local-token already exists and something is already listening on
    // 127.0.0.1:<port>, reuse it rather than spawning a doomed duplicate daemon
    // when web-server.json has a stale PID.
    if local_token_path.is_file()
        && std::fs::read_to_string(&local_token_path)
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok() {
            return None;
        }
    }

    let ready_path = std::env::temp_dir().join(format!(
        "luna-mobile-web-ready-{}.json",
        uuid::Uuid::new_v4().simple()
    ));
    let _ = std::fs::remove_file(&ready_path);
    let args = vec![
        "web".to_string(),
        "--daemon-child".to_string(),
        "--no-open".to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--ready-file".to_string(),
        ready_path.display().to_string(),
    ];
    let mut child = match spawn_detached_luna(&args, &runtime.join("web.log")) {
        Ok(child) => child,
        Err(err) => {
            tracing::warn!("mobile connector could not spawn luna web: {err}");
            return None;
        }
    };

    let deadline = Instant::now() + Duration::from_secs(WEB_READY_TIMEOUT_SECS);
    loop {
        if let Ok(raw) = std::fs::read_to_string(&ready_path) {
            if let Ok(ready) = serde_json::from_str::<ReadyPayload>(&raw) {
                let _ = std::fs::remove_file(&ready_path);
                if ready.ok {
                    let bound_port = ready.port.unwrap_or(port);
                    let fallback_url = format!("http://127.0.0.1:{bound_port}");
                    let _ = web::write_state_public(
                        &web::state_file_path(config),
                        child.id(),
                        "127.0.0.1",
                        bound_port,
                        ready.url.as_deref().unwrap_or(&fallback_url),
                        &runtime.join("web.log"),
                    );
                    return None;
                }
                tracing::warn!("mobile connector: spawned luna web reported not-ready");
                return None;
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(&ready_path);
            tracing::warn!("mobile connector: spawned luna web exited early ({status})");
            return None;
        }
        if Instant::now() >= deadline {
            let _ = std::fs::remove_file(&ready_path);
            tracing::warn!("mobile connector: timed out waiting for spawned luna web to bind");
            return None;
        }
        std::thread::sleep(Duration::from_millis(WEB_READY_POLL_MS));
    }
}

pub async fn handle_mobile_connector_command(
    cmd: MobileConnectorCommand,
    config: Config,
) -> Result<(), HarnessError> {
    let args = match cmd.subcommand {
        Some(MobileConnectorSub::Serve(args)) => args,
        None => MobileConnectorServeArgs::default(),
    };

    #[cfg(unix)]
    if args.daemon_child {
        unsafe {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
        }
    }

    let explicit_luna_url = args
        .luna_url
        .clone()
        .or_else(|| env_non_empty("LUNA_WEB_URL"));
    let pin_luna_base = explicit_luna_url.is_some();
    let luna_base = explicit_luna_url.unwrap_or_else(|| "http://127.0.0.1:3080".to_string());
    let operator_token = args
        .operator_token
        .clone()
        .or_else(|| env_non_empty("CONNECTOR_OPERATOR_TOKEN"));
    let luna_token = args
        .luna_token
        .clone()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| env_non_empty("LUNA_WEB_TOKEN"))
        .or_else(|| ensure_upstream_token(&config, &luna_base));
    let runtime_dir =
        (luna_token.is_none() && is_loopback_base(&luna_base)).then(|| web::runtime_dir(&config));
    if luna_token.is_none() && runtime_dir.is_none() {
        tracing::warn!(
            "mobile connector: no harness token available; pairing works but \
             proxied app routes need `luna web` or LUNA_WEB_TOKEN"
        );
    }

    let options = MobileConnectorOptions {
        host: args.host,
        port: args.port,
        luna_base,
        pin_luna_base,
        runtime_dir,
        luna_token,
        operator_token,
        ready_file: args.ready_file,
    };
    run_mobile_connector(options)
        .await
        .map_err(|e| HarnessError::Io(format!("mobile connector: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_base_detection() {
        assert!(is_loopback_base("http://127.0.0.1:3081"));
        assert!(is_loopback_base("http://localhost:3081"));
        assert!(is_loopback_base("http://[::1]:3081"));
        assert!(!is_loopback_base("http://192.168.1.10:3081"));
        assert!(!is_loopback_base("not a url"));
    }

    #[test]
    fn launch_token_query_parsing() {
        assert_eq!(
            token_query_param("http://127.0.0.1:3080/?token=abc123").as_deref(),
            Some("abc123")
        );
        assert_eq!(token_query_param("http://127.0.0.1:3080/"), None);
        assert_eq!(token_query_param("not a url"), None);
    }
}
