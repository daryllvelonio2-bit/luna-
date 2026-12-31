use std::path::PathBuf;

use colored::Colorize;
use harness_core::config::Config;
use harness_core::{HarnessError, SessionStore};

use crate::auth::{is_loopback_host, is_wildcard_host};
use crate::routes::create_router;
use crate::state::WebState;

#[derive(Debug, Clone)]
pub struct WebServerOptions {
    pub host: String,
    pub port: u16,
    pub no_open: bool,
    pub public_url: Option<String>,
    pub trusted_hosts: Vec<String>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub static_token: Option<String>,
    pub ready_file: Option<PathBuf>,
}

impl Default for WebServerOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3080,
            no_open: false,
            public_url: None,
            trusted_hosts: Vec::new(),
            tls_cert: None,
            tls_key: None,
            static_token: None,
            ready_file: None,
        }
    }
}

pub fn open_browser_detached(url: &str) -> Result<(), String> {
    open::that_detached(url).map_err(|e| e.to_string())
}

/// `[host]` for an IPv6 literal, `host` otherwise. `::1:3080` does not parse as a socket
/// address and `http://::1:3080` is not a URL; both need the brackets.
fn bracketed_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn write_ready_file(path: Option<&PathBuf>, payload: &serde_json::Value) {
    if let Some(p) = path {
        if let Some(parent) = p.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                tracing::warn!("could not create the web runtime dir: {error}");
            }
        }
        // The ready payload carries the launch URL and its one-time token: owner-only.
        let tmp = p.with_extension("tmp");
        if harness_core::fsutil::write_private(&tmp, payload.to_string().as_bytes()).is_ok() {
            if let Err(error) = harness_core::fsutil::replace_file(&tmp, p) {
                tracing::warn!("could not publish the web ready file: {error}");
            }
        } else if let Err(error) =
            harness_core::fsutil::write_private(p, payload.to_string().as_bytes())
        {
            tracing::warn!("could not write the web ready file: {error}");
        }
    }
}

pub async fn run_web_server(config: Config, options: WebServerOptions) -> Result<(), HarnessError> {
    let ready_file = options.ready_file.clone();

    // Wildcard host rejection
    if is_wildcard_host(&options.host) {
        let msg = format!(
            "error: --host {} is an unspecified (wildcard) address, which is not supported: \
             binding every interface would expose remote code execution to the network; \
             bind one concrete IPv4 or IPv6 address instead",
            options.host
        );
        write_ready_file(
            ready_file.as_ref(),
            &serde_json::json!({ "ok": false, "error": msg }),
        );
        return Err(HarnessError::ConfigurationError(msg));
    }

    // TLS flags are refused, never silently ignored: this server speaks plain HTTP only, so
    // accepting the flags and printing an https:// URL would send the launch token and
    // session cookie over the LAN in clear text while claiming encryption. Terminate TLS at
    // a reverse proxy and advertise it with --public-url (the same refusal the memory
    // daemon's --tls-cert/--tls-key already make).
    if options.tls_cert.is_some() || options.tls_key.is_some() {
        let msg = "error: --tls-cert/--tls-key are not supported by this binary: the web \
                   server speaks plain HTTP only; remove the flags and terminate TLS at a \
                   reverse proxy (advertise it with --public-url https://...)"
            .to_string();
        write_ready_file(
            ready_file.as_ref(),
            &serde_json::json!({ "ok": false, "error": msg }),
        );
        return Err(HarnessError::ConfigurationError(msg));
    }

    let bind_addr = format!("{}:{}", bracketed_host(&options.host), options.port);
    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            let msg = format!("failed to bind web server to {}: {}", bind_addr, e);
            write_ready_file(
                ready_file.as_ref(),
                &serde_json::json!({ "ok": false, "error": msg }),
            );
            return Err(HarnessError::Io(msg));
        }
    };

    let local_addr = listener
        .local_addr()
        .map_err(|e| HarnessError::Io(format!("failed to get listener address: {}", e)))?;
    let bound_port = local_addr.port();

    // The session cookie gets `Secure` only when the advertised URL is HTTPS (a
    // proxy-terminated --public-url); on a plain-HTTP bind, `Secure` would stop the
    // browser sending it back at all.
    let secure_cookies = options.public_url.as_deref().is_some_and(|url| {
        url.trim_start()
            .to_ascii_lowercase()
            .starts_with("https://")
    });

    let state = match WebState::new(
        config,
        options.host.clone(),
        options.trusted_hosts.clone(),
        options.static_token.clone(),
        secure_cookies,
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            write_ready_file(
                ready_file.as_ref(),
                &serde_json::json!({ "ok": false, "error": e.to_string() }),
            );
            return Err(e);
        }
    };

    // The shared local token is written by every daemon into its own runtime dir
    // (derived from sessions_db). Daemons with different runtime dirs (tests) never
    // clobber each other; a same-dir second daemon owns the token by definition.
    {
        if let Some(runtime_dir) = state.config.read().await.paths.sessions_db.parent() {
            let _ = std::fs::create_dir_all(runtime_dir);
            let token_path = runtime_dir.join("web-local-token");
            let _ = harness_core::fsutil::write_private(
                &token_path,
                state.auth.local_cli_token().as_bytes(),
            );
        }
    }

    // Advertised root URL. Always http here: TLS flags are refused above, so an https
    // advertised URL can only come from a --public-url in front of a TLS-terminating proxy.
    let advertised_url = options
        .public_url
        .clone()
        .unwrap_or_else(|| format!("http://{}:{}", bracketed_host(&options.host), bound_port));
    let advertised_url = advertised_url.trim_end_matches('/').to_string();

    // Set LUNA_WEB_URL environment variable for child tasks/processes
    std::env::set_var("LUNA_WEB_URL", &advertised_url);

    // Warning for plain HTTP on non-loopback
    if !is_loopback_host(&options.host) && !secure_cookies {
        println!(
            "{} listening on {} over plain HTTP; restrict this port to a trusted proxy or network",
            "luna web:".yellow().bold(),
            options.host
        );
    }

    let launch_url = format!("{}/?token={}", advertised_url, state.auth.launch_token);
    println!("{} {}", "luna web:".green().bold(), launch_url);

    // Prune any abandoned empty sessions from previous runs
    let _ = state.store.prune_empty_sessions(None).await;

    // Start background scheduler loop so due automations execute automatically while luna web runs
    const SCHEDULER_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
    let sched_handler = state.cancellable_schedule_delivery_handler();
    let _scheduler_handle = state.scheduler.clone().spawn_loop_cancellable(
        sched_handler,
        SCHEDULER_POLL_INTERVAL,
        state.shutdown_token.clone(),
    );

    // Periodic idle-resource sweep: drops idle session runtimes, unloads the shared
    // MemoryStore cache after 60s of inactivity, shrinks SQLite's page cache, and trims
    // freed glibc heap pages back to the OS.
    {
        let eviction_state = state.clone();
        let shutdown = state.shutdown_token.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = tick.tick() => eviction_state.sweep_idle_resources().await,
                }
            }
        });
    }

    let router = create_router(state.clone());

    // Signal readiness after bind, state initialization, and router setup are complete.
    write_ready_file(
        ready_file.as_ref(),
        &serde_json::json!({
            "ok": true,
            "url": launch_url,
            "port": bound_port,
        }),
    );

    // Browser handoff in background task so axum::serve starts accepting requests immediately
    let under_ssh = std::env::var("SSH_CONNECTION").is_ok()
        || std::env::var("SSH_CLIENT").is_ok()
        || std::env::var("SSH_TTY").is_ok();

    if !options.no_open && !under_ssh {
        println!("luna web: opening the default browser; pass --no-open to disable");
        let url = launch_url.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if let Err(err) = open::that_detached(&url) {
                tracing::warn!("could not open default browser: {}", err);
            }
        });
    }

    let serve_state = state.clone();
    let shutdown_signal = async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut term = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async { match term.as_mut() { Some(s) => { let _ = s.recv().await; }, None => std::future::pending::<()>().await } } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        // SessionEnd hooks run on the daemon agents (web-only): every live
        // session gets its teardown event before the server exits, mirroring
        // the old local driver's session_end bracket.
        let sessions: Vec<_> = serve_state
            .sessions
            .lock()
            .await
            .values()
            .cloned()
            .collect();
        for handle in sessions {
            let rt = handle.runtime.lock().await;
            let ag = rt.agent.lock().await;
            if let Err(error) = ag
                .emit_hook_event(harness_core::HookEvent::SessionEnd, None)
                .await
            {
                tracing::warn!("session_end hook refused: {}", error);
            }
        }
        serve_state.shutdown_token.cancel();
    };

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal)
        .await
        .map_err(|e| HarnessError::Io(format!("web server error: {}", e)))?;

    crate::browser::close_all(&state.browser).await;

    Ok(())
}
