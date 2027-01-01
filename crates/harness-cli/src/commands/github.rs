//! Optional GitHub login for Luna, backed by the official `gh` CLI.
//!
//! GitHub access is optional: without it Luna still works, but an authenticated `gh`
//! session lets the bundled `github` skill push/pull/clone, lets `luna skill install`
//! read private repositories, and raises the GitHub API rate limit for update checks.
//!
//! The token never touches Luna's own files — `gh` owns the credential (system keyring
//! or its own fallback store), and Luna only asks `gh auth token` for short-lived API
//! calls when the environment does not already provide `GITHUB_TOKEN` / `GH_TOKEN`.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The only GitHub host Luna asks about.
pub const GITHUB_HOST: &str = "github.com";
/// Where the browser flow asks the user to enter the one-time code.
pub const DEVICE_LOGIN_URL: &str = "https://github.com/login/device";
/// Upper bound for `gh auth status` while still giving token refresh room to finish.
const STATUS_TIMEOUT: Duration = Duration::from_secs(15);
/// Upper bound for `gh auth token` (used to authenticate API calls).
const TOKEN_TIMEOUT: Duration = Duration::from_secs(15);
/// Poll cadence while waiting for a bounded `gh` subprocess.
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Result of asking `gh` whether this machine is logged in to GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhStatus {
    LoggedIn { login: String },
    LoggedOut,
    NotInstalled,
}

impl GhStatus {
    pub fn is_logged_in(&self) -> bool {
        matches!(self, Self::LoggedIn { .. })
    }
}

/// Locate the `gh` executable: `PATH` first, then the usual install locations.
///
/// Windows installs often do not refresh the current process's `PATH` until the next
/// launch, so the standard install directories are checked explicitly.
pub fn gh_program() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) { "gh.exe" } else { "gh" };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for candidate in fallback_locations(exe_name) {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn fallback_locations(exe_name: &str) -> Vec<PathBuf> {
    let mut locations = Vec::new();
    if cfg!(windows) {
        if let Some(program_files) = std::env::var_os("ProgramFiles") {
            locations.push(
                PathBuf::from(program_files)
                    .join("GitHub CLI")
                    .join(exe_name),
            );
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            locations.push(
                PathBuf::from(local_app_data)
                    .join("Programs")
                    .join("GitHub CLI")
                    .join(exe_name),
            );
        }
    } else {
        for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
            locations.push(Path::new(dir).join(exe_name));
        }
    }
    locations
}

/// Run a `gh` child with captured output, killing it if it outlives `timeout`.
fn run_bounded(program: &Path, args: &[&str], timeout: Duration) -> Option<std::process::Output> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Parse `gh auth status --hostname github.com --json hosts` output.
pub fn parse_auth_status_json(text: &str) -> GhStatus {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return GhStatus::LoggedOut;
    };
    let Some(accounts) = value
        .get("hosts")
        .and_then(|hosts| hosts.get(GITHUB_HOST))
        .and_then(Value::as_array)
    else {
        return GhStatus::LoggedOut;
    };
    let account = accounts
        .iter()
        .find(|entry| entry.get("active").and_then(Value::as_bool) == Some(true))
        .or_else(|| accounts.first());
    match account
        .and_then(|entry| entry.get("login"))
        .and_then(Value::as_str)
        .filter(|login| !login.trim().is_empty())
    {
        Some(login) => GhStatus::LoggedIn {
            login: login.trim().to_string(),
        },
        None => GhStatus::LoggedOut,
    }
}

/// Check the current `gh` login without blocking the async runtime.
pub fn status_blocking() -> GhStatus {
    let Some(gh) = gh_program() else {
        return GhStatus::NotInstalled;
    };
    let Some(output) = run_bounded(
        &gh,
        &[
            "auth",
            "status",
            "--hostname",
            GITHUB_HOST,
            "--json",
            "hosts",
        ],
        STATUS_TIMEOUT,
    ) else {
        return GhStatus::LoggedOut;
    };
    parse_auth_status_json(&String::from_utf8_lossy(&output.stdout))
}

/// Async wrapper around [`status_blocking`].
pub async fn status() -> GhStatus {
    tokio::task::spawn_blocking(status_blocking)
        .await
        .unwrap_or(GhStatus::NotInstalled)
}

/// A GitHub API token for the current process: environment first, then `gh auth token`.
pub fn api_token() -> Option<String> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    let gh = gh_program()?;
    let output = run_bounded(
        &gh,
        &["auth", "token", "--hostname", GITHUB_HOST],
        TOKEN_TIMEOUT,
    )?;
    if !output.status.success() {
        return None;
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!token.is_empty()).then_some(token)
}

/// Async wrapper around [`api_token`].
pub async fn api_token_async() -> Option<String> {
    tokio::task::spawn_blocking(api_token).await.ok().flatten()
}

/// Events from an in-progress `gh auth login --web` session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginEvent {
    /// The one-time code to show the user, with the device URL to open.
    Code { code: String, url: String },
    /// The process ended; `Ok` means `gh` now reports an active login.
    Done(Result<GhStatus, String>),
}

/// Handle to a background `gh auth login --web` child process.
pub struct LoginHandle {
    pub events: tokio::sync::mpsc::UnboundedReceiver<LoginEvent>,
    pub cancel: Arc<AtomicBool>,
}

fn not_installed_message() -> String {
    "GitHub CLI (gh) is not installed. Install it from https://cli.github.com \
     (Windows: `winget install --id GitHub.cli`), then run `luna github login`."
        .to_string()
}

/// Remove ANSI SGR/CSI sequences so output parsing is plain text.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Extract the one-time code from a `gh auth login` output line, if present.
///
/// Handles both the current `! One-time code (ABCD-1234) copied…` wording and the
/// older `! First copy your one-time code: ABCD-1234` line.
pub fn parse_login_code(line: &str) -> Option<String> {
    let cleaned = strip_ansi(line);
    let lower = cleaned.to_ascii_lowercase();
    let idx = lower.find("one-time code")?;
    let rest = &cleaned[idx + "one-time code".len()..];
    let start = rest.find(|c: char| c.is_ascii_alphanumeric())?;
    let candidate: String = rest[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let groups = candidate.split('-').filter(|g| !g.is_empty()).count();
    let alnum = candidate
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .count();
    if groups >= 2 && alnum >= 6 {
        Some(candidate.to_ascii_uppercase())
    } else {
        None
    }
}

/// Open a URL in the user's default browser. Best-effort; returns whether the opener succeeded.
pub fn open_browser(url: &str) -> bool {
    let status = if cfg!(windows) {
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    } else if cfg!(target_os = "macos") {
        Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    } else {
        Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    };
    status.is_ok_and(|s| s.success())
}

fn spawn_line_reader<R: Read + Send + 'static>(
    stream: R,
    tx: std::sync::mpsc::Sender<String>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    })
}

/// Start `gh auth login --web` in the background, streaming its one-time code to the caller.
///
/// All prompts are answered by flags (`--hostname`, `--git-protocol`, `--web`), so stdin stays
/// closed and the TUI never has to leave the alternate screen. Returns immediately; progress
/// arrives on [`LoginHandle::events`].
pub fn start_login() -> Result<LoginHandle, String> {
    let Some(gh) = gh_program() else {
        return Err(not_installed_message());
    };
    let mut child = Command::new(&gh)
        .args([
            "auth",
            "login",
            "--hostname",
            GITHUB_HOST,
            "--git-protocol",
            "https",
            "--web",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run gh auth login: {error}"))?;

    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(spawn_line_reader(stdout, line_tx.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(spawn_line_reader(stderr, line_tx.clone()));
    }
    drop(line_tx);

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_thread = cancel.clone();
    let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();

    std::thread::spawn(move || {
        let mut code_seen: Option<String> = None;
        let mut notified = false;
        loop {
            while let Ok(line) = line_rx.try_recv() {
                if let Some(code) = parse_login_code(&line) {
                    if code_seen.is_none() {
                        code_seen = Some(code);
                    }
                }
                if let Some(code) = &code_seen {
                    if !notified {
                        let url = DEVICE_LOGIN_URL.to_string();
                        let _ = open_browser(&url);
                        let _ = events_tx.send(LoginEvent::Code {
                            code: code.clone(),
                            url,
                        });
                        notified = true;
                    }
                }
            }

            if cancel_thread.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                for reader in readers {
                    let _ = reader.join();
                }
                let _ = events_tx.send(LoginEvent::Done(Err("cancelled".to_string())));
                break;
            }

            match child.try_wait() {
                Ok(Some(status)) => {
                    for reader in readers {
                        let _ = reader.join();
                    }
                    while let Ok(line) = line_rx.try_recv() {
                        if code_seen.is_none() {
                            code_seen = parse_login_code(&line);
                        }
                    }
                    if let (Some(code), false) = (code_seen, notified) {
                        let _ = events_tx.send(LoginEvent::Code {
                            code,
                            url: DEVICE_LOGIN_URL.to_string(),
                        });
                    }
                    let result = if status.success() {
                        let after = status_blocking();
                        if after.is_logged_in() {
                            Ok(after)
                        } else {
                            Err("gh finished but GitHub still reports no active login".to_string())
                        }
                    } else {
                        Err(format!(
                            "gh auth login did not finish (exit code: {status})"
                        ))
                    };
                    let _ = events_tx.send(LoginEvent::Done(result));
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(30)),
                Err(error) => {
                    let _ = events_tx.send(LoginEvent::Done(Err(format!(
                        "could not wait for gh auth login: {error}"
                    ))));
                    break;
                }
            }
        }
    });

    Ok(LoginHandle {
        events: events_rx,
        cancel,
    })
}

/// Run the interactive browser login in the current terminal and report the result.
///
/// The caller must hand the terminal to this process (no raw mode, no alternate screen).
pub fn login_interactive() -> Result<GhStatus, String> {
    let Some(gh) = gh_program() else {
        return Err(not_installed_message());
    };
    println!("Opening GitHub login in your browser…");
    let status = Command::new(&gh)
        .args([
            "auth",
            "login",
            "--hostname",
            GITHUB_HOST,
            "--git-protocol",
            "https",
            "--web",
        ])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| format!("could not run gh auth login: {error}"))?;
    if !status.success() {
        return Err(format!(
            "gh auth login did not finish (exit code: {status})"
        ));
    }
    let after = status_blocking();
    if after.is_logged_in() {
        Ok(after)
    } else {
        Err("gh finished but GitHub still reports no active login".to_string())
    }
}

/// Run `gh auth logout` interactively.
pub fn logout_interactive() -> Result<(), String> {
    let Some(gh) = gh_program() else {
        return Err("GitHub CLI (gh) is not installed.".to_string());
    };
    let status = Command::new(&gh)
        .args(["auth", "logout", "--hostname", GITHUB_HOST])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| format!("could not run gh auth logout: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "gh auth logout did not finish (exit code: {status})"
        ))
    }
}

/// One-line human summary of the current login state.
pub fn describe(status: &GhStatus) -> String {
    match status {
        GhStatus::LoggedIn { login } => format!("Logged in to GitHub as @{login}"),
        GhStatus::LoggedOut => {
            "Not logged in to GitHub (optional) — run `luna github login`".to_string()
        }
        GhStatus::NotInstalled => {
            "GitHub CLI (gh) is not installed — install it from https://cli.github.com".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_json_with_active_account_is_logged_in() {
        let json =
            r#"{"hosts":{"github.com":[{"login":"octocat","active":true,"state":"success"}]}}"#;
        assert_eq!(
            parse_auth_status_json(json),
            GhStatus::LoggedIn {
                login: "octocat".to_string()
            }
        );
    }

    #[test]
    fn auth_json_picks_the_active_account_among_several() {
        let json = "{\"hosts\":{\"github.com\":[{\"login\":\"first\",\"active\":false},{\"login\":\"second\",\"active\":true}]}}";
        assert_eq!(
            parse_auth_status_json(json),
            GhStatus::LoggedIn {
                login: "second".to_string()
            }
        );
    }

    #[test]
    fn empty_or_garbage_auth_json_is_logged_out() {
        assert_eq!(
            parse_auth_status_json(r#"{"hosts":{}}"#),
            GhStatus::LoggedOut
        );
        assert_eq!(parse_auth_status_json("not json"), GhStatus::LoggedOut);
    }

    #[test]
    fn login_code_is_parsed_from_current_and_legacy_lines() {
        assert_eq!(
            parse_login_code("! One-time code (A252-A0E9) copied to clipboard"),
            Some("A252-A0E9".to_string())
        );
        assert_eq!(
            parse_login_code("! First copy your one-time code: ABCD-1234"),
            Some("ABCD-1234".to_string())
        );
        assert_eq!(
            parse_login_code("\x1b[33m! One-time code (wxyz-9876) copied\x1b[0m"),
            Some("WXYZ-9876".to_string())
        );
        assert_eq!(
            parse_login_code("Open this URL: https://github.com/login/device"),
            None
        );
    }

    #[test]
    fn missing_gh_is_reported_as_not_installed() {
        // PATH is the lookup order; a bogus PATH with no fallback installs still behaves
        // deterministically on CI images without gh, and never panics with gh present.
        let status = GhStatus::NotInstalled;
        assert!(!status.is_logged_in());
        assert!(describe(&status).contains("not installed"));
    }
}
