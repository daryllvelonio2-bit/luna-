use async_trait::async_trait;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::approval::ToolPreview;
use crate::error::HarnessError;
use crate::traits::{Tool, ToolProgress};
use crate::types::ToolResult;

/// How long the `rtk rewrite` helper gets before the command runs unrewritten.
///
/// The rewrite is a convenience, not part of the command: a helper that hangs must not delay the
/// user's command, so the timeout is short and failure falls back to the original text.
const RTK_REWRITE_TIMEOUT_MS: u64 = 1500;

/// How long the non-interactive `sudo -n` probe may take before sudo is treated as unavailable.
const SUDO_PROBE_TIMEOUT_MS: u64 = 500;

/// Ceiling for a model-supplied positive `timeout_s`.
/// `timeout_s = 0` (and a configured default of 0) means no deadline: the
/// foreground wait ends only when the command exits, the user detaches
/// (Ctrl+D), or the user cancels. Commands run behind the background queue
/// and survive a lost connection; an explicit positive bound keeps the old
/// detach-on-timeout behaviour for queue-backed runs.
const MAX_TERMINAL_TIMEOUT_SECS: u64 = 3600;

#[async_trait]
pub trait SudoPrompter: Send + Sync {
    async fn prompt_sudo_password(&self, command: &str) -> Result<Option<String>, HarnessError>;
}

pub struct TerminalTool {
    workspace_root: PathBuf,
    /// Additional roots allowed as a `workdir` (`paths.extra_roots`).
    extra_roots: Vec<PathBuf>,
    /// Whether children may open sockets (`tools.network`).
    network: crate::tools::netguard::NetworkPolicy,
    default_timeout_secs: u64,
    output_max_bytes: usize,
    env_vars: std::collections::HashMap<String, String>,
    sudo_cache: Arc<Mutex<Option<String>>>,
    sudo_prompter: Option<Arc<dyn SudoPrompter>>,
    queue: Option<Arc<crate::tasks::BackgroundTaskQueue>>,
    prefix: Option<String>,
    allowlist: Option<Vec<String>>,
    rtk_rewrite: bool,
    command_bans: Arc<crate::command_bans::CommandBans>,
}

impl TerminalTool {
    pub fn new(
        workspace_root: PathBuf,
        default_timeout_secs: u64,
        output_max_bytes: usize,
    ) -> Self {
        Self {
            workspace_root,
            extra_roots: Vec::new(),
            network: crate::tools::netguard::NetworkPolicy::Allow,
            default_timeout_secs,
            output_max_bytes,
            env_vars: std::collections::HashMap::new(),
            sudo_cache: Arc::new(Mutex::new(std::env::var("SUDO_PASSWORD").ok())),
            sudo_prompter: None,
            queue: None,
            prefix: None,
            allowlist: None,
            rtk_rewrite: true,
            command_bans: Arc::new(crate::command_bans::CommandBans::new()),
        }
    }

    /// `tools.network`: whether this tool's children may reach the network.
    pub fn with_network_policy(mut self, policy: crate::tools::netguard::NetworkPolicy) -> Self {
        self.network = policy;
        self
    }

    /// Extra roots a `workdir` may point at, mirroring the filesystem tools.
    pub fn with_extra_roots(mut self, extra_roots: Vec<PathBuf>) -> Self {
        self.extra_roots = extra_roots;
        self
    }

    pub fn with_prefix(mut self, prefix: Option<String>) -> Self {
        self.prefix = prefix;
        self
    }

    pub fn with_allowlist(mut self, allowlist: Option<Vec<String>>) -> Self {
        self.allowlist = allowlist;
        self
    }

    pub fn with_rtk_rewrite(mut self, enabled: bool) -> Self {
        self.rtk_rewrite = enabled;
        self
    }

    pub fn with_background_queue(mut self, queue: Arc<crate::tasks::BackgroundTaskQueue>) -> Self {
        self.queue = Some(queue);
        self
    }

    pub fn with_command_bans(mut self, bans: Arc<crate::command_bans::CommandBans>) -> Self {
        self.command_bans = bans;
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.env_vars.insert(key.into(), val.into());
        self
    }

    pub fn with_sudo_cache(mut self, cache: Arc<Mutex<Option<String>>>) -> Self {
        self.sudo_cache = cache;
        self
    }

    pub fn with_sudo_prompter(mut self, prompter: Arc<dyn SudoPrompter>) -> Self {
        self.sudo_prompter = Some(prompter);
        self
    }

    pub fn sudo_cache(&self) -> Arc<Mutex<Option<String>>> {
        self.sudo_cache.clone()
    }

    pub async fn resolve_command(&self, command: &str) -> String {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return command.to_string();
        }

        // A rewriting daemon runs the command in *its* process, outside this one's seccomp filter,
        // so under `tools.network = deny` the rewrite is skipped rather than allowed to hand the
        // command to something the boundary does not cover. The boundary wins over the convenience.
        if self.rtk_rewrite && !self.network.denies_sockets() {
            if let Some(rtk_path) = find_rtk_executable(self.prefix.as_deref()) {
                if let Some(rewritten) = try_rtk_rewrite(trimmed, &rtk_path).await {
                    return rewritten;
                }
            }
        }

        if let Some(ref pfx) = self.prefix {
            let pfx_trimmed = pfx.trim();
            if !pfx_trimmed.is_empty() && !trimmed.starts_with(pfx_trimmed) {
                return format!("{} {}", pfx_trimmed, trimmed);
            }
        }

        command.to_string()
    }
}

pub fn find_rtk_executable(custom_prefix: Option<&str>) -> Option<PathBuf> {
    if let Some(prefix) = custom_prefix {
        let p_str = prefix.trim();
        let expanded = if let Some(stripped) = p_str
            .strip_prefix("~/")
            .or_else(|| p_str.strip_prefix("~\\"))
        {
            crate::config::home_dir().join(stripped)
        } else {
            PathBuf::from(p_str)
        };
        if expanded.is_file() {
            return Some(expanded);
        }
    }

    let home = crate::config::home_dir();
    let binary = if cfg!(windows) { "rtk.exe" } else { "rtk" };
    let p = home.join(".local/bin").join(binary);
    if p.is_file() {
        return Some(p);
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(binary);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

pub async fn try_rtk_rewrite(command: &str, rtk_path: &Path) -> Option<String> {
    let trimmed = command.trim_start();
    if trimmed.starts_with("rtk ") || trimmed == "rtk" {
        return None;
    }

    let mut cmd = tokio::process::Command::new(rtk_path);
    cmd.arg("rewrite")
        .arg(command)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(
        std::time::Duration::from_millis(RTK_REWRITE_TIMEOUT_MS),
        cmd.output(),
    )
    .await
    {
        Ok(Ok(out)) => out,
        _ => return None,
    };

    if output.status.code() == Some(0) || output.status.code() == Some(3) {
        let rewritten = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !rewritten.is_empty() && rewritten != command {
            return Some(rewritten);
        }
    }

    None
}

pub fn rewrite_sudo_command(command: &str) -> (String, usize) {
    let mut out = String::new();
    let mut sudo_count = 0;
    let mut at_command_start = true;

    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut word = String::new();

    let flush_word = |word: &str, at_cmd: bool, out: &mut String, count: &mut usize| -> bool {
        if word.is_empty() {
            return at_cmd;
        }
        let executable = word.rsplit(['/', '\\']).next().unwrap_or(word);
        if at_cmd && executable == "sudo" {
            out.push_str(word);
            out.push_str(" -S -p ''");
            *count += 1;
            false
        } else {
            out.push_str(word);
            at_cmd && word.contains('=') && !word.starts_with('=')
        }
    };

    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if escaped {
            word.push(c);
            escaped = false;
            i += 1;
            continue;
        }
        if c == '\\' && !in_single {
            escaped = true;
            word.push(c);
            i += 1;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            word.push(c);
            i += 1;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            word.push(c);
            i += 1;
            continue;
        }
        if in_single || in_double {
            word.push(c);
            i += 1;
            continue;
        }

        if c.is_whitespace() || c == ';' || c == '&' || c == '|' || c == '(' || c == ')' {
            at_command_start = flush_word(&word, at_command_start, &mut out, &mut sudo_count);
            word.clear();
            out.push(c);
            if c == ';' || c == '&' || c == '|' || c == '(' || c == ')' || c == '\n' {
                at_command_start = true;
            }
        } else {
            word.push(c);
        }
        i += 1;
    }
    flush_word(&word, at_command_start, &mut out, &mut sudo_count);

    (out, sudo_count)
}

pub fn contains_sudo(command: &str) -> bool {
    let (_, count) = rewrite_sudo_command(command);
    count > 0
}

pub fn is_sudo_auth_failure(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("sudo: authentication failed")
        || lower.contains("incorrect password attempt")
        || lower.contains("3 incorrect password attempts")
        || lower.contains("sudo: a password is required")
        || lower.contains("conversation failed")
}

pub async fn check_sudo_nopasswd(workdir: &Path) -> bool {
    check_sudo_nopasswd_with_env(workdir, &std::collections::HashMap::new()).await
}

pub async fn check_sudo_nopasswd_with_env(
    workdir: &Path,
    env_overrides: &std::collections::HashMap<String, String>,
) -> bool {
    let mut cmd = tokio::process::Command::new("sudo");
    cmd.arg("-n")
        .arg("true")
        .current_dir(workdir)
        .envs(env_overrides)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let res =
        tokio::time::timeout(Duration::from_millis(SUDO_PROBE_TIMEOUT_MS), cmd.status()).await;
    match res {
        Ok(Ok(status)) => status.success(),
        _ => false,
    }
}

/// In Unix/POSIX environments, exit code 1 from query tools (grep, diff, cmp, test)
/// signals "zero matches" or "inputs differ", not an operational or syntax failure.
/// Treating these as successful returns keeps benign negative searches from littering
/// the chat transcript with red `(failed)` badges.
fn is_benign_exit(cmd: &str, code: i32) -> bool {
    if code != 1 {
        return false;
    }
    let last_pipeline_segment = cmd.rsplit('|').next().unwrap_or(cmd).trim();
    let mut words = last_pipeline_segment.split_whitespace();
    let mut bin = words
        .next()
        .unwrap_or("")
        .trim_start_matches("./")
        .trim_start_matches(".\\");

    // Skip wrapping runners like rtk, sudo, env, etc.
    while matches!(bin, "rtk" | "sudo" | "env" | "nohup" | "time") {
        bin = words
            .next()
            .unwrap_or("")
            .trim_start_matches("./")
            .trim_start_matches(".\\");
    }

    let bin_name = bin.rsplit(['/', '\\']).next().unwrap_or(bin);

    matches!(
        bin_name,
        "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "rgrep"
            | "diff"
            | "cmp"
            | "test"
            | "["
            | "findstr"
            | "fc"
    )
}

/// A command that runs `command` through the platform's shell.
///
/// Windows has no `sh` in a default install, so it uses `cmd /C`; every Unix uses `sh -c`.
/// Callers add stdin/stdout/cwd/env on top.
pub(crate) fn shell_command(command: &str) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut cmd = tokio::process::Command::new("cmd");
        cmd.arg("/C");
        // `cmd` has its own quoting rules; pass the command line through verbatim rather than
        // letting `CommandLineToArgvW` quoting mangle `&`, `|`, `<`, `>` or embedded quotes.
        cmd.raw_arg(command);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    }
}

/// Kill a command's whole process group, not just its shell.
///
/// `kill_on_drop` reaches the direct child only, and the direct child is a shell: a timed-out
/// `cargo test` leaves cargo and rustc behind, still compiling and still holding the
/// target-directory lock — which is what makes a timeout cascade, because the retry then blocks on
/// that lock and times out too. The child is spawned with `process_group(0)` so it leads a group of
/// its own, and a negative pid signals that whole group.
#[cfg(unix)]
pub(crate) fn kill_process_group(leader: Option<u32>) {
    if let Some(pid) = leader {
        // SAFETY: a negative pid signals the process group whose id is `pid`; the leader was spawned
        // with `process_group(0)`, so that group is exactly this command's tree. A group that is
        // already gone only makes the call fail.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
pub(crate) fn kill_process_group(leader: Option<u32>) {
    if let Some(pid) = leader {
        // Windows has no process-group signal. `taskkill /T` walks the parent/child tree, which
        // reaches the compiler or test binary the shell started; `/F` is required because a
        // console process has no local equivalent of SIGKILL.
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

#[cfg(not(any(unix, windows)))]
fn kill_process_group(_leader: Option<u32>) {}

/// How long coalesced progress may sit before it is handed to the observer.
///
/// The observer takes the UI lock; a verbose build can produce thousands of small reads a second.
/// Batching them keeps the tail looking live without turning every read into a repaint.
const PROGRESS_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Hard bound on coalesced progress, so a reader that never yields cannot grow the batch without
/// limit before the interval elapses.
const PROGRESS_FLUSH_BYTES: usize = 32 * 1024;

/// How long a silent pipe waits before the reader checks whether it has anything to flush.
const PROGRESS_IDLE_POLL: Duration = Duration::from_millis(250);

/// Read one of a child's pipes to the end, keeping the first `cap` bytes for the result while
/// forwarding everything as it arrives.
///
/// Reading has to continue after the result cap is reached: a child blocked on a full pipe would
/// never exit, and the command would time out for no reason. The progress stream is also kept
/// whole past the cap — the result the model receives is the truncated copy, but the live tail is
/// the newest lines, which are exactly the ones the cap would have dropped.
async fn drain_pipe<R>(pipe: Option<R>, progress: Option<ToolProgress>, cap: usize) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut collected = Vec::new();
    let Some(mut pipe) = pipe else {
        return collected;
    };

    // A chunk can end in the middle of a multi-byte character. Hold the incomplete tail back
    // instead of decoding it as replacement characters on both sides of the split.
    let mut pending = Vec::new();
    // Decoded text waiting for the next flush. Coalescing here is what keeps a chatty command from
    // taking the UI lock on every 8 KB read.
    let mut coalesced = String::new();
    let mut last_flush = tokio::time::Instant::now();
    let mut buf = [0u8; 8192];
    loop {
        // The timeout is what lets a line printed before a long `sleep` reach the tail promptly:
        // without it, the flush would wait for the next read, which may be a minute away.
        let idle = if coalesced.is_empty() {
            PROGRESS_IDLE_POLL
        } else {
            PROGRESS_FLUSH_INTERVAL
        };
        let read = tokio::time::timeout(idle, pipe.read(&mut buf)).await;
        match read {
            Err(_elapsed) => {
                if let Some(progress) = &progress {
                    flush_progress(progress, &mut coalesced, &mut last_flush, false);
                }
            }
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                let chunk = &buf[..n];
                if collected.len() < cap {
                    let room = cap - collected.len();
                    collected.extend_from_slice(&chunk[..chunk.len().min(room)]);
                }
                if let Some(progress) = &progress {
                    pending.extend_from_slice(chunk);
                    let (text, rest) = decode_progress_bytes(&pending);
                    coalesced.push_str(&text);
                    pending = rest;
                    flush_progress(progress, &mut coalesced, &mut last_flush, false);
                }
            }
            Ok(Err(_)) => break,
        }
    }
    if let Some(progress) = &progress {
        if !pending.is_empty() {
            coalesced.push_str(&String::from_utf8_lossy(&pending));
        }
        flush_progress(progress, &mut coalesced, &mut last_flush, true);
    }
    collected
}

/// Decode everything decodable from `pending`, lossily replacing invalid sequences, and
/// return the undecoded tail (an incomplete multi-byte char, < 4 bytes) to keep.
///
/// A stream starting with an invalid byte must not accumulate its entire output in
/// `pending` (re-validated from scratch on every chunk — unbounded memory, quadratic CPU):
/// `error_len() == None` is the only "wait for more bytes" case, and that tail alone is kept.
fn decode_progress_bytes(pending: &[u8]) -> (String, Vec<u8>) {
    let mut text = String::new();
    let mut rest = pending.to_vec();
    loop {
        match std::str::from_utf8(&rest) {
            Ok(valid) => {
                text.push_str(valid);
                rest.clear();
                break;
            }
            Err(error) => {
                let valid_to = error.valid_up_to();
                if valid_to > 0 {
                    if let Ok(valid) = std::str::from_utf8(&rest[..valid_to]) {
                        text.push_str(valid);
                    }
                    rest.drain(..valid_to);
                    continue;
                }
                match error.error_len() {
                    Some(bad_len) => {
                        text.push('\u{FFFD}');
                        rest.drain(..bad_len.min(rest.len()));
                        continue;
                    }
                    None => break,
                }
            }
        }
    }
    (text, rest)
}

/// Hand coalesced output to the observer once the interval or size bound is reached, or
/// unconditionally at EOF.
fn flush_progress(
    progress: &ToolProgress,
    coalesced: &mut String,
    last_flush: &mut tokio::time::Instant,
    force: bool,
) {
    if coalesced.is_empty() {
        return;
    }
    if force
        || coalesced.len() >= PROGRESS_FLUSH_BYTES
        || last_flush.elapsed() >= PROGRESS_FLUSH_INTERVAL
    {
        progress(coalesced);
        coalesced.clear();
        *last_flush = tokio::time::Instant::now();
    }
}

#[async_trait]
impl Tool for TerminalTool {
    fn name(&self) -> &str {
        "terminal"
    }

    fn description(&self) -> &str {
        "Execute shell commands in the workspace (builds, tests, git, package managers, processes). The wait has no deadline by default (timeout_s=0); give a positive timeout_s only to bound a call explicitly, or run it with background: true and poll it. Do NOT use for inspecting or searching files — use read_file and search_files instead."
    }

    fn parameters(&self) -> serde_json::Value {
        // The budget is not guessable from the schema, and a model that does not know it is 120s
        // retries the same too-long command instead of raising it (see the timeout message).
        let timeout_hint = if self.default_timeout_secs == 0 {
            "Seconds to wait before timing out; 0 or omitted waits without a deadline (default: no timeout)".to_string()
        } else {
            format!(
                "Max seconds to wait before timing out (default {}); 0 waits without a deadline",
                self.default_timeout_secs
            )
        };
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The shell command to execute" },
                "timeout_s": { "type": "integer", "description": timeout_hint },
                "workdir": { "type": "string", "description": "Working directory relative to workspace root" },
                "background": { "type": "boolean", "description": "Run asynchronously in the background task queue" },
                "is_daemon": { "type": "boolean", "description": "Set true for long-running background daemons (dev servers, watchers) not expected to exit on their own; implies background=true" },
                "wait_ms_before_async": { "type": "integer", "description": "Optional milliseconds (500-30000) to wait synchronously before automatically moving a still-running command to the background task queue" }
            },
            "required": ["command"]
        })
    }

    fn is_mutating(&self) -> bool {
        true
    }

    /// Per-call mutability: read-only inspection (`git branch`, `ls`) runs
    /// ungated, everything else — builds, tests, writes — is mutating. The
    /// verdict is conservative (fail-closed allowlist in
    /// `approval::is_read_only_call`), which is what stops the `auto`
    /// decider from judging a read command against a builds instruction.
    fn is_mutating_call(&self, arguments: &serde_json::Value) -> bool {
        !crate::approval::is_read_only_call("terminal", arguments, None)
    }

    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        let cmd = args.get("command").and_then(|c| c.as_str())?;
        let effective = self.resolve_command(cmd).await;
        let (rewritten, _) = rewrite_sudo_command(&effective);
        Some(ToolPreview {
            target: Some(rewritten),
            diff: None,
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        self.execute_with_progress(call_id, args, cancel_token, None)
            .await
    }

    async fn execute_with_progress(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        cancel_token: &CancellationToken,
        progress: Option<&ToolProgress>,
    ) -> Result<ToolResult, HarnessError> {
        let command = match args.get("command").and_then(|c| c.as_str()) {
            Some(c) => c,
            None => {
                return Ok(ToolResult::error(
                    call_id,
                    "Missing required argument 'command'",
                ))
            }
        };

        let effective_command = self.resolve_command(command).await;
        let banned = self
            .command_bans
            .matching(command)
            .or_else(|| self.command_bans.matching(&effective_command));
        if let Some(pattern) = banned {
            return Ok(crate::command_bans::banned_result(
                call_id, command, &pattern,
            ));
        }

        if let Some(ref allowlist) = self.allowlist {
            if !allowlist.is_empty() {
                if effective_command
                    .chars()
                    .any(|c| matches!(c, ';' | '&' | '|' | '`' | '$' | '\n' | '\r'))
                {
                    return Ok(ToolResult::error(
                        call_id,
                        "Command chaining and substitution operators (;, &, |, `, $, newline) are not permitted when tools.terminal_allowlist is active",
                    ));
                }
                let first_word = effective_command.split_whitespace().next().unwrap_or("");
                let cmd_basename = std::path::Path::new(first_word)
                    .file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or(first_word);
                let allowed = allowlist.iter().any(|pattern| {
                    pattern == cmd_basename
                        || pattern == first_word
                        || crate::glob::matches_optional(Some(pattern.as_str()), &effective_command)
                });
                if !allowed {
                    return Ok(ToolResult::error(
                        call_id,
                        format!(
                            "Command '{cmd_basename}' is not permitted by tools.terminal_allowlist policy"
                        ),
                    ));
                }
            }
        }

        // A blank workdir means the workspace root, same as the filesystem tools' path default.
        let workdir_str = match args.get("workdir").and_then(|w| w.as_str()) {
            Some(dir) if !dir.trim().is_empty() => dir,
            _ => ".",
        };
        let sandbox = crate::tools::sandbox::Sandbox::with_extra_roots(
            self.workspace_root.clone(),
            self.extra_roots.clone(),
        );
        let resolved_workdir = match sandbox.resolve(workdir_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult::error(call_id, e)),
        };

        if !resolved_workdir.exists() {
            return Ok(ToolResult::error(
                call_id,
                format!(
                    "Directory not found: '{}' (relative to workspace root '{}')",
                    workdir_str,
                    self.workspace_root.display()
                ),
            ));
        }

        let ban_guard = self.command_bans.register_active(&effective_command);

        let is_daemon = args
            .get("is_daemon")
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        let background = args
            .get("background")
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
            || is_daemon;
        if background {
            if let Some(result) = self.spawn_background_task(
                call_id,
                &effective_command,
                &resolved_workdir,
                is_daemon,
            ) {
                return Ok(result);
            }
        }

        if let Some(wait_ms) = args.get("wait_ms_before_async").and_then(|v| v.as_u64()) {
            if let Some(queue) = self.queue.as_ref() {
                let clamped_ms = wait_ms.clamp(500, 30_000);
                let job_id = match queue.spawn_with_options(
                    &effective_command,
                    &resolved_workdir,
                    crate::tasks::SpawnOptions { is_daemon: false },
                ) {
                    Ok(id) => id,
                    Err(e) => {
                        return Ok(ToolResult::error(
                            call_id,
                            format!("Failed to queue background task: {}", e),
                        ))
                    }
                };
                // Race the wait against a user detach (Ctrl+D): whichever
                // happens first, the job keeps running in the background
                // and the agent is told the same thing either way.
                let signal = queue.detach_signal();
                if signal.is_requested() {
                    signal.take();
                }
                enum WaitDone {
                    Waited(Result<crate::tasks::JobWaitResult, HarnessError>),
                    Detached,
                    Banned,
                }
                let wait_done = {
                    let fut = queue.wait(
                        Some(&job_id),
                        Some(Duration::from_millis(clamped_ms)),
                        400,
                        cancel_token,
                    );
                    tokio::pin!(fut);
                    tokio::select! {
                        () = signal.requested() => WaitDone::Detached,
                        _ = ban_guard.token().cancelled() => WaitDone::Banned,
                        res = &mut fut => WaitDone::Waited(res),
                    }
                };
                match wait_done {
                    WaitDone::Banned => {
                        let _ = queue.kill(&job_id);
                        let pattern = self
                            .command_bans
                            .matching(&effective_command)
                            .unwrap_or_default();
                        return Ok(crate::command_bans::banned_result(
                            call_id,
                            &effective_command,
                            &pattern,
                        ));
                    }
                    WaitDone::Detached => {
                        signal.take();
                        let job = queue.poll_peek(&job_id, 40);
                        let (log_path, tail) = match job {
                            Ok(j) => (j.log_path, j.output_tail),
                            Err(_) => (String::new(), String::new()),
                        };
                        return Ok(ToolResult::success(
                            call_id,
                            self.detach_result_text(&job_id, &effective_command, &log_path, &tail),
                        ));
                    }
                    WaitDone::Waited(wait_res) => match wait_res {
                        Ok(wait_res) if wait_res.completed => {
                            let out =
                                serde_json::to_string_pretty(&wait_res.job).unwrap_or_default();
                            let is_err = !wait_res.job.status.starts_with("completed");
                            return Ok(if is_err {
                                ToolResult::error(call_id, out)
                            } else {
                                ToolResult::success(call_id, out)
                            });
                        }
                        Ok(wait_res) => {
                            let msg = json!({
                                "job_id": wait_res.job.id,
                                "command": wait_res.job.command,
                                "status": wait_res.job.status,
                                "backgrounded": true,
                                "log_path": wait_res.job.log_path,
                                "output_tail": wait_res.job.output_tail,
                                "message": format!(
                                    "Command still running after {}ms and moved to the background. You may reply to the user and end your turn now — you will be notified automatically when it finishes. To check on it meanwhile use process(action='wait'|'poll'|'send_input'|'kill', job_id='{}').",
                                    clamped_ms, wait_res.job.id
                                ),
                            });
                            return Ok(ToolResult::success(
                                call_id,
                                serde_json::to_string_pretty(&msg).unwrap_or_default(),
                            ));
                        }
                        Err(HarnessError::Cancelled) => {
                            let _ = queue.kill(&job_id);
                            return Ok(ToolResult::error(call_id, "Command cancelled"));
                        }
                        Err(e) => {
                            return Ok(ToolResult::error(call_id, e.to_string()));
                        }
                    },
                }
            }
        }

        let timeout_secs = args
            .get("timeout_s")
            .and_then(|t| t.as_u64())
            .unwrap_or(self.default_timeout_secs)
            .min(MAX_TERMINAL_TIMEOUT_SECS);
        let timeout = (timeout_secs > 0).then(|| Duration::from_secs(timeout_secs));

        let (exec_command, sudo_stdin) = self
            .prepare_exec_command(&effective_command, &resolved_workdir)
            .await;

        let final_exec_command = Self::detached_command(&exec_command, sudo_stdin.as_ref());

        // With a queue attached, the command runs as a queue job and this
        // call merely waits on it. That is what makes a user detach
        // possible: the job's output already flows into its log, so ending
        // the wait (Ctrl+D) leaves a fully-tracked background job behind
        // instead of an orphaned child with nobody reading its pipes. The
        // inline drain below remains for queue-less hosts (tests, exec).
        if let Some(queue) = self.queue.as_ref() {
            // Sudo cannot be fed to a queue job (no interactive stdin); keep
            // the inline path for sudo runs so the password still works.
            if sudo_stdin.is_none() {
                return self
                    .run_via_queue(
                        call_id,
                        queue,
                        &effective_command,
                        &resolved_workdir,
                        cancel_token,
                        &ban_guard,
                        progress,
                        timeout,
                    )
                    .await;
            }
        }

        let mut child = match self.spawn_child(
            call_id,
            &final_exec_command,
            &resolved_workdir,
            sudo_stdin.as_ref(),
        ) {
            Ok(child) => child,
            Err(result) => return Ok(result),
        };
        // The group leader (see `process_group(0)` above): a timeout takes the group down, not
        // just the shell.
        let child_pid = child.id();

        if let Some(ref data) = sudo_stdin {
            if let Some(mut stdin) = child.stdin.take() {
                // The child may exit before reading all of sudo's password prompt; EPIPE on
                // stdin is then expected and not an error.
                let _ = stdin.write_all(data.as_bytes()).await;
                let _ = stdin.flush().await;
            }
        }

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let progress = progress.cloned();
        let output_cap = self.output_max_bytes.saturating_add(1);

        tokio::select! {
            _ = ban_guard.token().cancelled() => {
                kill_process_group(child_pid);
                let pattern = self
                    .command_bans
                    .matching(&effective_command)
                    .unwrap_or_default();
                Ok(crate::command_bans::banned_result(
                    call_id,
                    &effective_command,
                    &pattern,
                ))
            }
            _ = cancel_token.cancelled() => {
                kill_process_group(child_pid);
                Ok(ToolResult::error(call_id, "Command cancelled"))
            }
            res = async {
                // Drain both pipes while the child runs. `wait_with_output` did this too, but it
                // handed the bytes back only once the process was gone; here every chunk is also
                // forwarded, which is what makes a long build visible while it is still running.
                // With no deadline (`timeout_s = 0`) the wait ends only on exit, ban, or cancel.
                let run = async {
                    let (stdout, stderr, status) = tokio::join!(
                        drain_pipe(stdout_pipe, progress.clone(), output_cap),
                        drain_pipe(stderr_pipe, progress, output_cap),
                        child.wait(),
                    );
                    (stdout, stderr, status)
                };
                match timeout {
                    Some(d) => tokio::time::timeout(d, run).await,
                    None => Ok(run.await),
                }
            } => {
                self.finish_command(call_id, res, child_pid, timeout_secs, &final_exec_command)
            }
        }
    }
}

/// The phases of a terminal run, kept off the trait impl.
impl TerminalTool {
    /// Rewrite a trailing `&` into a detached form that still reports the child pid.
    fn detached_command(exec_command: &str, sudo_stdin: Option<&String>) -> String {
        let is_background = cfg!(unix) && exec_command.trim().ends_with('&');
        if is_background && sudo_stdin.is_none() {
            let stripped = exec_command.trim().trim_end_matches('&').trim();
            format!("( {} ) </dev/null >/dev/null 2>&1 & echo $!", stripped)
        } else {
            exec_command.to_string()
        }
    }

    /// Spawn the child with the pipes, process group, environment and network policy the command
    /// runs under.
    fn spawn_child(
        &self,
        call_id: &str,
        final_exec_command: &str,
        resolved_workdir: &Path,
        sudo_stdin: Option<&String>,
    ) -> Result<tokio::process::Child, ToolResult> {
        let mut cmd = shell_command(final_exec_command);
        cmd.current_dir(resolved_workdir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        // Put the shell at the head of its own process group, so a timeout can take the whole tree
        // with it: `kill_on_drop` alone kills the shell and leaves its children running (see
        // `kill_process_group`).
        #[cfg(unix)]
        cmd.process_group(0);

        if sudo_stdin.is_some() {
            cmd.stdin(std::process::Stdio::piped());
        } else {
            cmd.stdin(std::process::Stdio::null());
        }

        for (k, v) in &self.env_vars {
            cmd.env(k, v);
        }
        // Never leak the sudo password env var into child processes.
        cmd.env_remove("SUDO_PASSWORD");

        // The network policy is installed in the child between fork and exec, so `sh` and everything
        // it starts inherit it. A failure here is reported instead of running unconfined.
        if let Err(error) = crate::tools::netguard::apply(&mut cmd, self.network) {
            return Err(ToolResult::error(
                call_id,
                format!(
                    "Cannot enforce tools.network = {}: {}",
                    self.network.as_str(),
                    error
                ),
            ));
        }

        cmd.spawn()
            .map_err(|e| ToolResult::error(call_id, format!("Failed to spawn command: {}", e)))
    }

    /// Hand the command to the background queue when one is attached; `None` means the caller
    /// should run it in the foreground instead.
    fn spawn_background_task(
        &self,
        call_id: &str,
        effective_command: &str,
        workdir: &Path,
        is_daemon: bool,
    ) -> Option<ToolResult> {
        let queue = self.queue.as_ref()?;
        Some(
            match queue.spawn_with_options(
                effective_command,
                workdir,
                crate::tasks::SpawnOptions { is_daemon },
            ) {
                Ok(job_id) => {
                    let msg = json!({
                        "job_id": job_id,
                        "command": effective_command,
                        "status": "running",
                        "is_daemon": is_daemon,
                        "message": format!("Task running in background. Use process(action='wait'|'poll'|'send_input'|'kill', job_id='{}') or end your turn to be notified on completion.", job_id),
                    });
                    ToolResult::success(
                        call_id,
                        serde_json::to_string_pretty(&msg).unwrap_or_default(),
                    )
                }
                Err(e) => {
                    ToolResult::error(call_id, format!("Failed to queue background task: {}", e))
                }
            },
        )
    }

    /// Resolve the command to actually execute and, when sudo needs a password on stdin, the
    /// payload to write there.
    async fn prepare_exec_command(
        &self,
        effective_command: &str,
        resolved_workdir: &Path,
    ) -> (String, Option<String>) {
        if cfg!(windows) {
            // Windows has no sudo(8); a command that mentions it fails at the shell with a
            // normal "not recognized" result instead of being rewritten or prompting.
            return (effective_command.to_string(), None);
        }
        let (rewritten, sudo_count) = rewrite_sudo_command(effective_command);
        if sudo_count == 0 {
            return (effective_command.to_string(), None);
        }
        if check_sudo_nopasswd_with_env(resolved_workdir, &self.env_vars).await {
            return (effective_command.to_string(), None);
        }

        let cached_opt = self
            .sudo_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let password_opt = match cached_opt {
            Some(p) => Some(p),
            None => self.prompt_for_sudo(effective_command).await,
        };

        match password_opt {
            Some(pwd) => {
                let stdin_data = (pwd + "\n").repeat(sudo_count);
                (rewritten, Some(stdin_data))
            }
            None => (effective_command.to_string(), None),
        }
    }

    /// Ask the host for the sudo password, caching a non-empty answer for the rest of the session.
    async fn prompt_for_sudo(&self, command: &str) -> Option<String> {
        let prompter = self.sudo_prompter.as_ref()?;
        match prompter.prompt_sudo_password(command).await {
            Ok(Some(pwd)) if !pwd.is_empty() => {
                *self.sudo_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(pwd.clone());
                Some(pwd)
            }
            _ => None,
        }
    }

    /// Run a command as a queue job, waiting on it in the foreground.
    ///
    /// This is the detachable path: output flows into the job log from the
    /// start, so a Ctrl+D detach (or a `wait` timeout) is just "stop waiting
    /// and tell the agent it moved to the background" — the job is already
    /// tracked, pollable, killable, and will notify on completion. Cancel
    /// still kills the job; detach never does.
    #[allow(clippy::too_many_arguments)]
    async fn run_via_queue(
        &self,
        call_id: &str,
        queue: &Arc<crate::tasks::BackgroundTaskQueue>,
        effective_command: &str,
        resolved_workdir: &Path,
        cancel_token: &CancellationToken,
        ban_guard: &crate::command_bans::ActiveBanGuard,
        progress: Option<&ToolProgress>,
        timeout: Option<Duration>,
    ) -> Result<ToolResult, HarnessError> {
        // A detach requested while no tool was running belongs to nobody;
        // consume and ignore it so it can never detach this command.
        let signal = queue.detach_signal();
        if signal.is_requested() {
            signal.take();
        }

        let job_id = match queue.spawn_with_options(
            effective_command,
            resolved_workdir,
            crate::tasks::SpawnOptions { is_daemon: false },
        ) {
            Ok(id) => id,
            Err(e) => {
                return Ok(ToolResult::error(
                    call_id,
                    format!("Failed to queue background task: {e}"),
                ));
            }
        };

        // Feed the live tail to the progress observer while waiting, the
        // same way the inline drain does, by polling the job log. When a
        // silent/piped download command produces no stdout yet, also watch
        // the destination file/dir so the TUI can surface live byte progress.
        let progress = progress.cloned();
        let log_progress = progress.clone();
        let log_job = job_id.clone();
        let download_target = detect_download_watch_target(effective_command, resolved_workdir);
        let download_started_at = std::time::SystemTime::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(std::time::SystemTime::now);
        let feed = async move {
            // Read the job log by file offset, not by diffing `poll_peek`'s
            // 400-line tail window: once a chatty command passed 400 lines the
            // window stopped growing, `tail.len()` froze, and the live tail
            // never forwarded again. Offset reads are exact and O(new bytes).
            let mut cursor: u64 = 0;
            let mut pending: Vec<u8> = Vec::new();
            let mut log_path: Option<std::path::PathBuf> = None;
            let mut log_handle: Option<std::fs::File> = None;
            let mut idle_ticks = 0u32;
            let mut last_sample: Option<(String, u64, std::time::Instant)> = None;
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if let Some(p) = log_progress.as_ref() {
                    // Resolve the log path once (the job record knows it), then
                    // stream fresh bytes from the cursor.
                    if log_path.is_none() {
                        if let Ok(job) = queue.poll_peek(&log_job, 1) {
                            if !job.log_path.is_empty() {
                                log_path = Some(std::path::PathBuf::from(job.log_path));
                            }
                        }
                    }
                    let mut forwarded = false;
                    if log_handle.is_none() {
                        if let Some(ref path) = log_path {
                            log_handle = std::fs::File::open(path).ok();
                        }
                    }
                    if let Some(file) = log_handle.as_mut() {
                        use std::io::{Read, Seek, SeekFrom};
                        if file.seek(SeekFrom::Start(cursor)).is_ok() {
                            let mut buf = Vec::new();
                            if file.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                                cursor += buf.len() as u64;
                                pending.extend_from_slice(&buf);
                                let (text, rest) = decode_progress_bytes(&pending);
                                pending = rest;
                                if !text.is_empty() {
                                    p(&text);
                                    forwarded = true;
                                }
                            }
                        }
                    }
                    if forwarded {
                        idle_ticks = 0;
                    } else {
                        idle_ticks = idle_ticks.saturating_add(1);
                        if idle_ticks >= 4 && idle_ticks.is_multiple_of(2) {
                            if let Some(ref target) = download_target {
                                if let Some((name, bytes)) =
                                    sample_download_file(target, download_started_at)
                                {
                                    let now = std::time::Instant::now();
                                    let speed = last_sample.as_ref().and_then(
                                        |(prev_name, prev_bytes, prev_at)| {
                                            if prev_name != &name || bytes <= *prev_bytes {
                                                return None;
                                            }
                                            let dt = now.duration_since(*prev_at).as_secs_f64();
                                            if dt >= 0.2 {
                                                Some(((bytes - *prev_bytes) as f64 / dt) as u64)
                                            } else {
                                                None
                                            }
                                        },
                                    );
                                    let size_str = format_download_bytes(bytes);
                                    let line = match speed {
                                        Some(bps) if bps > 0 => format!(
                                            "\r[download] {name} · {size_str} · {}/s",
                                            format_download_bytes(bps)
                                        ),
                                        _ => format!("\r[download] {name} · {size_str}"),
                                    };
                                    p(&line);
                                    last_sample = Some((name, bytes, now));
                                }
                            }
                        }
                    }
                }
            }
        };
        tokio::pin!(feed);

        let outcome = queue.wait(Some(&job_id), timeout, 400, cancel_token);
        tokio::pin!(outcome);

        enum Done {
            Finished(Result<crate::tasks::JobWaitResult, HarnessError>),
            Detached,
            Cancelled,
            Banned,
        }
        let done = tokio::select! {
            _ = ban_guard.token().cancelled() => Done::Banned,
            _ = cancel_token.cancelled() => Done::Cancelled,
            () = signal.requested() => Done::Detached,
            res = &mut outcome => Done::Finished(res),
            _ = &mut feed => Done::Finished(Err(HarnessError::ToolExecutionFailed {
                tool: "terminal".to_string(),
                reason: "progress feed ended unexpectedly".to_string(),
            })),
        };

        match done {
            Done::Banned => {
                let _ = queue.kill(&job_id);
                let pattern = self
                    .command_bans
                    .matching(effective_command)
                    .unwrap_or_default();
                Ok(crate::command_bans::banned_result(
                    call_id,
                    effective_command,
                    &pattern,
                ))
            }
            Done::Cancelled => {
                // A lost connection (or a turn stop) cancels this wait, not
                // the command: the job keeps running in the daemon session
                // and its completion notice wakes the session on reconnect.
                // Explicit stop remains `process(action='kill')` / drawer x.
                let job = queue.poll_peek(&job_id, 40);
                let still_running = matches!(&job, Ok(j) if j.status == "running");
                if still_running {
                    let j = job.expect("checked above");
                    Ok(ToolResult::success(
                        call_id,
                        self.detach_result_text_for(
                            &job_id,
                            &j.command,
                            &j.log_path,
                            &j.output_tail,
                            "because the wait was interrupted (connection lost or turn stopped); the job keeps running in the daemon session",
                        ),
                    ))
                } else {
                    Ok(ToolResult::error(call_id, "Command cancelled"))
                }
            }
            Done::Detached => {
                signal.take();
                let job = queue
                    .poll_peek(&job_id, 40)
                    .unwrap_or(crate::tasks::JobPollResult {
                        id: job_id.clone(),
                        command: effective_command.to_string(),
                        status: "running".to_string(),
                        elapsed_secs: 0,
                        log_path: String::new(),
                        output_tail: String::new(),
                        already_delivered: false,
                    });
                Ok(ToolResult::success(
                    call_id,
                    self.detach_result_text(&job_id, &job.command, &job.log_path, &job.output_tail),
                ))
            }
            Done::Finished(Ok(wait_res)) if wait_res.completed => {
                // Foreground contract is the command's raw output (the inline
                // drain's shape), not the job JSON — exec consumers and the
                // agent read `output` as the command's stdout/stderr.
                let out = wait_res.job.output_tail;
                let is_err = !wait_res.job.status.starts_with("completed");
                Ok(if is_err {
                    ToolResult::error(call_id, out)
                } else {
                    ToolResult::success(call_id, out)
                })
            }
            Done::Finished(Ok(_)) => {
                // Timed out still running: same agent-facing shape as a
                // detach — the job keeps going in the background.
                let job = queue.poll_peek(&job_id, 40);
                let (log_path, tail) = match job {
                    Ok(j) => (j.log_path, j.output_tail),
                    Err(_) => (String::new(), String::new()),
                };
                Ok(ToolResult::success(
                    call_id,
                    self.detach_result_text(&job_id, effective_command, &log_path, &tail),
                ))
            }
            Done::Finished(Err(HarnessError::Cancelled)) => {
                // Same survival rule as the select cancel arm above.
                let job = queue.poll_peek(&job_id, 40);
                if matches!(&job, Ok(j) if j.status == "running") {
                    let j = job.expect("checked above");
                    Ok(ToolResult::success(
                        call_id,
                        self.detach_result_text_for(
                            &job_id,
                            &j.command,
                            &j.log_path,
                            &j.output_tail,
                            "because the wait was interrupted (connection lost or turn stopped); the job keeps running in the daemon session",
                        ),
                    ))
                } else {
                    Ok(ToolResult::error(call_id, "Command cancelled"))
                }
            }
            Done::Finished(Err(e)) => Ok(ToolResult::error(call_id, e.to_string())),
        }
    }

    /// The agent-facing result for a command the user moved to the
    /// background. Wording is load-bearing: "detached / moved to background"
    /// (not cancelled, not failed), plus the job id and an explicit "you may
    /// reply and end your turn; you will be notified on completion" — so the
    /// agent answers the user instead of polling, re-running, or treating the
    /// command as dead.
    fn detach_result_text(
        &self,
        job_id: &str,
        command: &str,
        log_path: &str,
        output_tail: &str,
    ) -> String {
        self.detach_result_text_for(
            job_id,
            command,
            log_path,
            output_tail,
            "by the user (Ctrl+D)",
        )
    }

    fn detach_result_text_for(
        &self,
        job_id: &str,
        command: &str,
        log_path: &str,
        output_tail: &str,
        reason: &str,
    ) -> String {
        let mut msg = json!({
            "job_id": job_id,
            "command": command,
            "status": "running in background",
            "backgrounded": true,
            "detached": true,
            "log_path": log_path,
            "output_tail": output_tail,
            "message": format!(
                "This command was moved to the background {reason}; it was NOT cancelled and is still running as job {job_id}. \
                 You may reply to the user and end your turn now — do not wait on it, poll it in a loop, or re-run it. \
                 You will be notified automatically when it finishes. To check on it meanwhile use process(action='poll'|'wait'|'kill', job_id='{job_id}')."
            ),
        });
        let _ = &mut msg;
        serde_json::to_string_pretty(&msg).unwrap_or_default()
    }

    /// Turn the finished (or timed-out) child into the tool result.
    #[allow(clippy::type_complexity)]
    fn finish_command(
        &self,
        call_id: &str,
        outcome: Result<
            (Vec<u8>, Vec<u8>, std::io::Result<std::process::ExitStatus>),
            tokio::time::error::Elapsed,
        >,
        child_pid: Option<u32>,
        timeout_secs: u64,
        final_exec_command: &str,
    ) -> Result<ToolResult, HarnessError> {
        match outcome {
            Ok((stdout_bytes, stderr_bytes, Ok(status))) => {
                let mut stdout = String::from_utf8_lossy(&stdout_bytes).to_string();
                let stderr = String::from_utf8_lossy(&stderr_bytes).to_string();
                if !stderr.is_empty() {
                    if !stdout.is_empty() {
                        stdout.push('\n');
                    }
                    stdout.push_str(&stderr);
                }

                if stdout.len() > self.output_max_bytes {
                    stdout.truncate(self.output_max_bytes);
                    stdout.push_str("\n\n[Truncated: output limit reached]");
                }

                Ok(self.exit_result(call_id, stdout, status, final_exec_command))
            }
            Ok((_, _, Err(e))) => Ok(ToolResult::error(call_id, format!("Process error: {}", e))),
            Err(_) => {
                kill_process_group(child_pid);
                Ok(ToolResult {
                    call_id: call_id.to_string(),
                    content: format!(
                        "Command timed out after {}s; it and everything it had started were killed. \
                         This call asked for an explicit bound: pass timeout_s: 0 to wait without \
                         a deadline, or run it with background: true and poll it.",
                        timeout_secs
                    ),
                    is_error: true,
                    images: Vec::new(),
                })
            }
        }
    }

    /// Map a child's exit status to a tool result, keeping the harness's benign-exit exceptions.
    fn exit_result(
        &self,
        call_id: &str,
        stdout: String,
        status: std::process::ExitStatus,
        final_exec_command: &str,
    ) -> ToolResult {
        if status.success() {
            ToolResult::success(call_id, stdout)
        } else {
            if is_sudo_auth_failure(&stdout) {
                *self.sudo_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            let code = status.code().unwrap_or(-1);
            if is_benign_exit(final_exec_command, code) {
                let content = if stdout.trim().is_empty() {
                    "(no matches found)".to_string()
                } else {
                    stdout
                };
                ToolResult::success(call_id, content)
            } else {
                ToolResult {
                    call_id: call_id.to_string(),
                    content: format!("exit code: {}\n{}", code, stdout),
                    is_error: true,
                    images: Vec::new(),
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DownloadWatchTarget {
    path: std::path::PathBuf,
    is_dir: bool,
}

fn detect_download_watch_target(command: &str, workdir: &Path) -> Option<DownloadWatchTarget> {
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let mut has_download = false;
    let mut dir_arg: Option<&str> = None;
    let mut file_arg: Option<&str> = None;

    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].trim_matches(|c| c == '"' || c == '\'');
        let base = tok.rsplit('/').next().unwrap_or(tok);
        match base {
            "curl" | "wget" | "aria2c" => has_download = true,
            "gh" if i + 2 < tokens.len()
                && matches!(tokens[i + 1], "release" | "run")
                && tokens[i + 2] == "download" =>
            {
                has_download = true;
            }
            _ => {}
        }
        if matches!(tok, "--dir" | "-D" | "-P" | "--directory-prefix") {
            if let Some(next) = tokens.get(i + 1) {
                let val = next.trim_matches(|c| c == '"' || c == '\'');
                if !val.is_empty() && !val.starts_with('-') {
                    dir_arg = Some(val);
                    i += 1;
                }
            }
        } else if let Some(val) = tok
            .strip_prefix("--dir=")
            .or_else(|| tok.strip_prefix("--directory-prefix="))
        {
            let val = val.trim_matches(|c| c == '"' || c == '\'');
            if !val.is_empty() {
                dir_arg = Some(val);
            }
        } else if matches!(tok, "-o" | "--output" | "-O" | "--output-document") {
            if let Some(next) = tokens.get(i + 1) {
                let val = next.trim_matches(|c| c == '"' || c == '\'');
                if !val.is_empty()
                    && val != "-"
                    && !val.starts_with('-')
                    && !val.contains("://")
                    && !matches!(val, ";" | "&&" | "||" | "|")
                {
                    file_arg = Some(val);
                    i += 1;
                }
            }
        } else if let Some(val) = tok
            .strip_prefix("--output=")
            .or_else(|| tok.strip_prefix("--output-document="))
        {
            let val = val.trim_matches(|c| c == '"' || c == '\'');
            if !val.is_empty() && val != "-" {
                file_arg = Some(val);
            }
        }
        i += 1;
    }

    if !has_download {
        return None;
    }

    if let Some(file) = file_arg {
        let p = Path::new(file);
        return Some(DownloadWatchTarget {
            path: if p.is_absolute() {
                p.to_path_buf()
            } else {
                workdir.join(p)
            },
            is_dir: false,
        });
    }

    let dir = dir_arg.map(Path::new).unwrap_or(workdir);
    Some(DownloadWatchTarget {
        path: if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            workdir.join(dir)
        },
        is_dir: true,
    })
}

fn sample_download_file(
    target: &DownloadWatchTarget,
    since: std::time::SystemTime,
) -> Option<(String, u64)> {
    if !target.is_dir {
        let meta = std::fs::metadata(&target.path).ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        let modified = meta.modified().ok()?;
        if modified < since {
            return None;
        }
        let name = target
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download")
            .to_string();
        return Some((name, meta.len()));
    }

    let entries = std::fs::read_dir(&target.path).ok()?;
    let mut best: Option<(std::time::SystemTime, String, u64)> = None;
    for entry in entries.take(256).flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified < since {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if best
            .as_ref()
            .is_none_or(|(best_time, _, _)| modified > *best_time)
        {
            best = Some((modified, name, meta.len()));
        }
    }
    best.map(|(_, name, len)| (name, len))
}

fn format_download_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod download_watch_tests {
    use super::*;

    #[test]
    fn detects_gh_release_download_dir_and_curl_output() {
        let workdir = Path::new("/tmp/work");
        let gh = detect_download_watch_target(
            "rm -f /tmp/opencode/shiina-*.apk; gh release download v0.1.308 -R owner/repo -p \"*.apk\" --dir /tmp/opencode 2>&1 | tail -2",
            workdir,
        )
        .expect("should detect gh release download");
        assert_eq!(gh.path, Path::new("/tmp/opencode"));
        assert!(gh.is_dir);

        let curl =
            detect_download_watch_target("curl -sL https://example.com/a.bin -o out.bin", workdir)
                .expect("should detect curl -o");
        assert_eq!(curl.path, Path::new("/tmp/work/out.bin"));
        assert!(!curl.is_dir);

        assert!(detect_download_watch_target("cargo test --all", workdir).is_none());
    }
}
