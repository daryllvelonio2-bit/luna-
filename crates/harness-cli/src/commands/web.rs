//! Web command: launch the Luna web server and browser interface (`luna web`).
//!
//! By default `luna web` detaches cleanly into its own session (`setsid`) so
//! closing the launching terminal keeps the web server running. Pass
//! `--foreground` (`-f`) to stay attached to the terminal, `--status` to check
//! a running background instance, or `--stop` to shut it down.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use clap::Args;
use colored::Colorize;
use harness_core::{Config, HarnessError};
use harness_web::{open_browser_detached, run_web_server, WebServerOptions};
use serde::{Deserialize, Serialize};

/// Grace window for a SIGTERM'd web server to exit on its own before SIGKILL: long enough for a
/// clean tokio shutdown, short enough that `luna web --restart` feels instant.
#[cfg(unix)]
const TERMINATE_GRACE_SECS: u64 = 3;
/// Liveness poll while waiting out the terminate grace window.
#[cfg(unix)]
const TERMINATE_POLL_MS: u64 = 50;
/// Startup budget for a freshly spawned background `luna web` to write its ready file: the
/// server binds, migrates, and prints on first paint, which is the slow path.
const READY_TIMEOUT_SECS: u64 = 15;
/// Ready-file poll cadence during startup: well under human notice, negligible disk load.
const READY_POLL_MS: u64 = 25;

#[derive(Args, Debug, Clone)]
pub struct WebCommand {
    /// Host to bind to (e.g. 127.0.0.1; wildcards like 0.0.0.0 are refused for security)
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,

    /// Port to listen on (default: 3080)
    #[arg(short, long, default_value_t = 3080)]
    pub port: u16,

    /// Do not automatically open the default browser at startup
    #[arg(long)]
    pub no_open: bool,

    /// Advertised canonical public URL (e.g. https://luna.example.com/)
    #[arg(long)]
    pub public_url: Option<String>,

    /// Additional trusted host headers for remote proxy access
    #[arg(long = "trusted-host", value_name = "HOST")]
    pub trusted_hosts: Vec<String>,

    /// Path to TLS certificate chain PEM file
    #[arg(long = "tls-cert")]
    pub tls_cert: Option<PathBuf>,

    /// Path to TLS private key PEM file
    #[arg(long = "tls-key")]
    pub tls_key: Option<PathBuf>,

    /// Static auth token; if omitted, a secure one-time token is auto-generated
    #[arg(long)]
    pub token: Option<String>,

    /// Run in the foreground instead of detaching into the background
    #[arg(short, long)]
    pub foreground: bool,

    /// Stop the background Luna web server if running
    #[arg(long)]
    pub stop: bool,

    /// Show status of the background Luna web server
    #[arg(long)]
    pub status: bool,

    /// Internal flag used by the detached background worker process
    #[arg(long, hide = true)]
    pub daemon_child: bool,

    /// Internal readiness file written by the detached worker after binding
    #[arg(long, hide = true)]
    pub ready_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WebServerState {
    pub(crate) pid: u32,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) launch_url: String,
    pub(crate) log_path: PathBuf,
    #[serde(default)]
    pub(crate) exe_path: Option<String>,
    #[serde(default)]
    pub(crate) exe_mtime_ns: Option<u128>,
}

#[derive(Debug, Deserialize)]
struct ReadyPayload {
    ok: bool,
    url: Option<String>,
    port: Option<u16>,
    error: Option<String>,
}

pub(crate) fn runtime_dir(config: &Config) -> PathBuf {
    config
        .paths
        .sessions_db
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(harness_core::config::home_dir)
}

pub(crate) fn state_file_path(config: &Config) -> PathBuf {
    runtime_dir(config).join("web-server.json")
}

fn log_file_path(config: &Config) -> PathBuf {
    runtime_dir(config).join("web.log")
}

pub(crate) fn read_state(path: &Path) -> Option<WebServerState> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_state(path: &Path, state: &WebServerState) -> Result<(), HarnessError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| HarnessError::Io(e.to_string()))?;
    }
    let body = serde_json::to_string_pretty(state).map_err(|e| HarnessError::Io(e.to_string()))?;
    // The state file carries the launch URL and its one-time token: owner-only, or any
    // local user can exchange the token before the owner clicks the link.
    harness_core::fsutil::write_private(path, body.as_bytes())
        .map_err(|e| HarnessError::Io(e.to_string()))?;
    Ok(())
}

pub(crate) fn current_exe_stamp() -> (Option<String>, Option<u128>) {
    let Ok(exe) = std::env::current_exe() else {
        return (None, None);
    };
    let canonical = exe.canonicalize().unwrap_or(exe);
    let mtime_ns = std::fs::metadata(&canonical)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    (Some(canonical.to_string_lossy().into_owned()), mtime_ns)
}

/// Whether the running `luna web` daemon was launched from an older/replaced binary.
pub(crate) fn is_daemon_stale(st: &WebServerState) -> bool {
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    let (cur_path, cur_mtime) = current_exe_stamp();
    #[cfg(target_os = "linux")]
    if let Ok(proc_exe) = std::fs::read_link(format!("/proc/{}/exe", st.pid)) {
        let proc_str = proc_exe.to_string_lossy();
        if proc_str.ends_with(" (deleted)") {
            return true;
        }
        if let Some(ref cur) = cur_path {
            if proc_str != cur.as_str() {
                return true;
            }
        }
    }
    match (st.exe_mtime_ns, cur_mtime) {
        (None, _) => true,
        (Some(saved), Some(cur)) => saved != cur,
        _ => false,
    }
}

pub(crate) fn write_state_public(
    path: &Path,
    pid: u32,
    host: &str,
    port: u16,
    launch_url: &str,
    log_path: &Path,
) -> Result<(), HarnessError> {
    let (exe_path, exe_mtime_ns) = current_exe_stamp();
    write_state(
        path,
        &WebServerState {
            pid,
            host: host.to_string(),
            port,
            launch_url: launch_url.to_string(),
            log_path: log_path.to_path_buf(),
            exe_path,
            exe_mtime_ns,
        },
    )
}

/// A Windows helper command that never allocates a console window.
#[cfg(windows)]
fn hidden_command(program: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        )
    }
    #[cfg(not(unix))]
    {
        // Windows: no signal-0 probe, so ask the task list whether the pid is there.
        let Ok(output) = hidden_command("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
        else {
            return false;
        };
        String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
    }
}

/// Whether `pid` still belongs to a `luna web` daemon child.
///
/// A PID in a stale state file is just a number the OS may have reused for the owner's
/// editor or build; signalling it blind would kill an unrelated process. The daemon
/// child always carries `--daemon-child`, which is the identity we check (Linux
/// `/proc/<pid>/cmdline`, `ps` on other Unix, the image name on Windows).
pub(crate) fn pid_is_luna_web(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) {
            let args: Vec<String> = raw
                .split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect();
            if !args.is_empty() {
                return args.iter().any(|arg| arg == "--daemon-child");
            }
        }
    }
    #[cfg(unix)]
    {
        if let Ok(output) = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "args="])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            return text.contains("--daemon-child");
        }
        false
    }
    #[cfg(windows)]
    {
        let Ok(output) = hidden_command("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
        else {
            return false;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        text.split_whitespace()
            .next()
            .is_some_and(|image| image.eq_ignore_ascii_case("luna.exe"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

pub(crate) fn stop_pid(pid: u32) -> bool {
    if !is_pid_alive(pid) {
        return false;
    }
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(TERMINATE_GRACE_SECS);
        while Instant::now() < deadline {
            if !is_pid_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(TERMINATE_POLL_MS));
        }
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        true
    }
    #[cfg(not(unix))]
    {
        // Windows: no SIGTERM/SIGKILL pair, so `/F` is the force stop and there is nothing
        // gentler that still ends a detached `luna web`.
        hidden_command("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }
}

fn under_ssh() -> bool {
    std::env::var("SSH_CONNECTION").is_ok()
        || std::env::var("SSH_CLIENT").is_ok()
        || std::env::var("SSH_TTY").is_ok()
}

fn maybe_open_browser(url: &str, no_open: bool) {
    if !no_open && !under_ssh() {
        println!("luna web: opening the default browser; pass --no-open to disable");
        if let Err(err) = open_browser_detached(url) {
            tracing::warn!("could not open default browser: {}", err);
        }
    }
}

/// Spawn a detached background daemon command without leaking the parent's
/// piped stdio handles on Windows (which otherwise keeps `Command::output()`,
/// shells, and `luna exec --json | jq` hanging until the daemon exits).
pub(crate) fn spawn_detached_command(cmd: &mut Command) -> std::io::Result<std::process::Child> {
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
        cmd.spawn()
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const STD_INPUT_HANDLE: u32 = -10i32 as u32;
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        const STD_ERROR_HANDLE: u32 = -12i32 as u32;
        const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
        const INVALID_HANDLE_VALUE: isize = -1;

        extern "system" {
            fn GetStdHandle(n_std_handle: u32) -> *mut std::ffi::c_void;
            fn GetHandleInformation(h_object: *mut std::ffi::c_void, lpdw_flags: *mut u32) -> i32;
            fn SetHandleInformation(
                h_object: *mut std::ffi::c_void,
                dw_mask: u32,
                dw_flags: u32,
            ) -> i32;
        }

        static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        let _guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut saved: Vec<(*mut std::ffi::c_void, u32)> = Vec::with_capacity(3);
        for std_id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            unsafe {
                let handle = GetStdHandle(std_id);
                if handle.is_null() || handle as isize == INVALID_HANDLE_VALUE {
                    continue;
                }
                let mut flags: u32 = 0;
                if GetHandleInformation(handle, &mut flags) != 0
                    && (flags & HANDLE_FLAG_INHERIT) != 0
                {
                    saved.push((handle, flags));
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
        let result = cmd.spawn();
        for (handle, flags) in saved {
            unsafe {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, flags & HANDLE_FLAG_INHERIT);
            }
        }
        result
    }
    #[cfg(not(any(unix, windows)))]
    {
        cmd.spawn()
    }
}

fn spawn_detached_web(cmd: &WebCommand, config: &Config) -> Result<(), HarnessError> {
    let state_path = state_file_path(config);
    let log_path = log_file_path(config);

    // If an existing background instance is already alive on the same host & port (and no
    // explicit new static token was requested), surface its URL instead of failing bind.
    if cmd.token.is_none() {
        if let Some(existing) = read_state(&state_path) {
            if pid_is_luna_web(existing.pid)
                && existing.host == cmd.host
                && existing.port == cmd.port
            {
                println!(
                    "{} {} (already running, pid {})",
                    "luna web:".green().bold(),
                    existing.launch_url,
                    existing.pid
                );
                maybe_open_browser(&existing.launch_url, cmd.no_open);
                return Ok(());
            }
        }
    }

    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| HarnessError::Io(e.to_string()))?;
    }
    // Daemon mode redirects the child's stdout here, and the child prints the launch
    // URL with its token: owner-only like the state file.
    let mut log_options = std::fs::OpenOptions::new();
    log_options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_options.mode(0o600);
    }
    let log_out = log_options.open(&log_path).map_err(|e| {
        HarnessError::Io(format!(
            "failed to open web log '{}': {}",
            log_path.display(),
            e
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&log_path, std::fs::Permissions::from_mode(0o600));
    }
    let log_err = log_out
        .try_clone()
        .map_err(|e| HarnessError::Io(format!("failed to clone web log handle: {}", e)))?;

    // Unpredictable name in the shared temp dir: a predictable one (pid only) lets another
    // local user pre-create or squat the file and feed the launcher a forged ready payload.
    let ready_path = std::env::temp_dir().join(format!(
        "luna-web-ready-{}.json",
        uuid::Uuid::new_v4().simple()
    ));
    let _ = std::fs::remove_file(&ready_path);

    let exe = std::env::current_exe().map_err(|e| HarnessError::Io(e.to_string()))?;
    let mut child_cmd = Command::new(exe);
    child_cmd
        .arg("web")
        .arg("--daemon-child")
        .arg("--no-open")
        .arg("--host")
        .arg(&cmd.host)
        .arg("--port")
        .arg(cmd.port.to_string())
        .arg("--ready-file")
        .arg(&ready_path);

    if let Some(public_url) = &cmd.public_url {
        child_cmd.arg("--public-url").arg(public_url);
    }
    for th in &cmd.trusted_hosts {
        child_cmd.arg("--trusted-host").arg(th);
    }
    if let Some(cert) = &cmd.tls_cert {
        child_cmd.arg("--tls-cert").arg(cert);
    }
    if let Some(key) = &cmd.tls_key {
        child_cmd.arg("--tls-key").arg(key);
    }
    if let Some(token) = &cmd.token {
        child_cmd.arg("--token").arg(token);
    }

    child_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err));

    let mut child = spawn_detached_command(&mut child_cmd)
        .map_err(|e| HarnessError::Io(format!("failed to start background luna web: {}", e)))?;

    let deadline = Instant::now() + Duration::from_secs(READY_TIMEOUT_SECS);
    loop {
        if let Ok(raw) = std::fs::read_to_string(&ready_path) {
            if let Ok(ready) = serde_json::from_str::<ReadyPayload>(&raw) {
                let _ = std::fs::remove_file(&ready_path);
                if ready.ok {
                    let launch_url = ready.url.unwrap_or_default();
                    let bound_port = ready.port.unwrap_or(cmd.port);
                    let pid = child.id();
                    let (exe_path, exe_mtime_ns) = current_exe_stamp();
                    // Only the default-port daemon publishes the shared state file; a
                    // test daemon on another port must leave the live daemon discoverable.
                    if cmd.port == 3080 {
                        let _ = write_state(
                            &state_path,
                            &WebServerState {
                                pid,
                                host: cmd.host.clone(),
                                port: bound_port,
                                launch_url: launch_url.clone(),
                                log_path: log_path.clone(),
                                exe_path,
                                exe_mtime_ns,
                            },
                        );
                    }
                    println!("{} {}", "luna web:".green().bold(), launch_url);
                    println!(
                        "luna web: running in background (pid {} · log {} · stop with `luna web --stop`)",
                        pid,
                        log_path.display()
                    );
                    maybe_open_browser(&launch_url, cmd.no_open);
                    return Ok(());
                } else {
                    let err_msg = ready
                        .error
                        .unwrap_or_else(|| "luna web failed to start".to_string());
                    return Err(HarnessError::Io(err_msg));
                }
            }
        }

        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(&ready_path);
            let log_tail = std::fs::read_to_string(&log_path)
                .ok()
                .map(|s| {
                    s.lines()
                        .rev()
                        .take(6)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            return Err(HarnessError::Io(format!(
                "luna web exited early ({status}){}",
                if log_tail.trim().is_empty() {
                    String::new()
                } else {
                    format!(":\n{log_tail}")
                }
            )));
        }

        if Instant::now() >= deadline {
            let _ = std::fs::remove_file(&ready_path);
            return Err(HarnessError::Io(format!(
                "timed out waiting for luna web to bind (check {})",
                log_path.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(READY_POLL_MS));
    }
}

pub async fn handle_web_command(cmd: WebCommand, config: Config) -> Result<(), HarnessError> {
    let state_path = state_file_path(&config);

    if cmd.status {
        match read_state(&state_path) {
            Some(st) if pid_is_luna_web(st.pid) => {
                println!(
                    "luna web: running (pid {} · {} · log {})",
                    st.pid,
                    st.launch_url,
                    st.log_path.display()
                );
            }
            _ => {
                let _ = std::fs::remove_file(&state_path);
                println!("luna web: not running");
            }
        }
        return Ok(());
    }

    if cmd.stop {
        match read_state(&state_path) {
            // Identity first: a reused PID must never be signalled.
            Some(st) if pid_is_luna_web(st.pid) && stop_pid(st.pid) => {
                let _ = std::fs::remove_file(&state_path);
                println!("luna web: stopped (pid {})", st.pid);
            }
            _ => {
                let _ = std::fs::remove_file(&state_path);
                println!("luna web: not running");
            }
        }
        return Ok(());
    }

    if !cmd.foreground && !cmd.daemon_child {
        return spawn_detached_web(&cmd, &config);
    }

    #[cfg(unix)]
    if cmd.daemon_child {
        unsafe {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
        }
    }

    let options = WebServerOptions {
        host: cmd.host,
        port: cmd.port,
        no_open: cmd.no_open,
        public_url: cmd.public_url,
        trusted_hosts: cmd.trusted_hosts,
        tls_cert: cmd.tls_cert,
        tls_key: cmd.tls_key,
        static_token: cmd.token,
        ready_file: cmd.ready_file,
    };

    run_web_server(config, options).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_state_without_exe_stamp_or_with_mismatched_mtime_is_stale() {
        let missing_stamp = WebServerState {
            pid: 0,
            host: "127.0.0.1".to_string(),
            port: 3080,
            launch_url: "http://127.0.0.1:3080".to_string(),
            log_path: PathBuf::from("web.log"),
            exe_path: None,
            exe_mtime_ns: None,
        };
        assert!(is_daemon_stale(&missing_stamp));

        let (cur_path, cur_mtime) = current_exe_stamp();
        let matching = WebServerState {
            pid: 0,
            host: "127.0.0.1".to_string(),
            port: 3080,
            launch_url: "http://127.0.0.1:3080".to_string(),
            log_path: PathBuf::from("web.log"),
            exe_path: cur_path.clone(),
            exe_mtime_ns: cur_mtime,
        };
        assert!(!is_daemon_stale(&matching));

        let mismatched = WebServerState {
            pid: 0,
            host: "127.0.0.1".to_string(),
            port: 3080,
            launch_url: "http://127.0.0.1:3080".to_string(),
            log_path: PathBuf::from("web.log"),
            exe_path: cur_path,
            exe_mtime_ns: cur_mtime.map(|m| m.saturating_sub(1)),
        };
        assert!(is_daemon_stale(&mismatched));
    }
}
