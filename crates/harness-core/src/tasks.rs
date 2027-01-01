use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::command_bans::CommandBans;
use crate::error::HarnessError;

static JOB_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Finished job logs retained in the jobs dir; older ones are pruned on spawn.
const MAX_RETAINED_JOB_LOGS: usize = 50;

/// Most log bytes `process(action='log')` serves verbatim. Bigger logs are clipped in the middle
/// with a marker instead of loading an unbounded file into the model's context; `read_file` with
/// `offset`/`limit` remains the paginated escape hatch for whole-file inspection.
const MAX_JOB_LOG_SERVE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSummary {
    pub id: String,
    pub command: String,
    pub workdir: String,
    pub status: String,
    pub elapsed_secs: u64,
    pub log_path: String,
    #[serde(default)]
    pub is_daemon: bool,
}

/// Finished-job metadata persisted beside its log so the Tasks panel can keep
/// showing a session's history after the runtime is reopened or Luna restarts.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredJob {
    id: String,
    command: String,
    workdir: String,
    status: String,
    elapsed_secs: u64,
    log_path: String,
    #[serde(default)]
    is_daemon: bool,
    #[serde(default)]
    session_id: Option<String>,
}

fn read_stored_jobs(jobs_dir: &Path) -> Vec<StoredJob> {
    let Ok(entries) = std::fs::read_dir(jobs_dir) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<StoredJob>(&bytes) else {
            continue;
        };
        records.push(record);
    }
    records.sort_by(|a, b| b.id.cmp(&a.id));
    records
}

fn stored_job_summary(record: StoredJob) -> JobSummary {
    JobSummary {
        id: record.id,
        command: record.command,
        workdir: record.workdir,
        status: record.status,
        elapsed_secs: record.elapsed_secs,
        log_path: record.log_path,
        is_daemon: record.is_daemon,
    }
}

/// Finished jobs recorded for `session_id`, even when that session is not
/// active in this process (used when opening an old session's Tasks tab).
pub fn list_persisted_jobs(jobs_dir: &Path, session_id: &str) -> Vec<JobSummary> {
    read_stored_jobs(jobs_dir)
        .into_iter()
        .filter(|record| record.session_id.as_deref() == Some(session_id))
        .map(stored_job_summary)
        .collect()
}

fn highest_job_number(jobs_dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(jobs_dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("log" | "json")
            ) {
                return None;
            }
            let stem = path.file_stem().and_then(|s| s.to_str())?;
            let hex = stem.strip_prefix("job_")?;
            u64::from_str_radix(hex, 16).ok()
        })
        .max()
        .unwrap_or(0)
}

fn write_stored_job(path: &Path, record: &StoredJob) {
    let Ok(bytes) = serde_json::to_vec_pretty(record) else {
        return;
    };
    if let Err(error) = std::fs::write(path, bytes) {
        tracing::warn!(path = %path.display(), %error, "failed to persist background job metadata");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobPollResult {
    pub id: String,
    pub command: String,
    pub status: String,
    pub elapsed_secs: u64,
    pub log_path: String,
    pub output_tail: String,
    /// True when this job's output was already delivered to the model exactly
    /// once (via an earlier wait/poll retrieval or a completion notice), so
    /// `output_tail` is intentionally empty — re-reading the log would only
    /// duplicate context.
    #[serde(default)]
    pub already_delivered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobWaitResult {
    pub completed: bool,
    pub timed_out: bool,
    pub job: JobPollResult,
}

/// Result of `process(action='log')`: the whole job log instead of only its tail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobLogResult {
    pub id: String,
    pub command: String,
    pub status: String,
    pub elapsed_secs: u64,
    pub log_path: String,
    pub content: String,
    /// True when the log exceeded [`MAX_JOB_LOG_SERVE_BYTES`] and its middle was clipped.
    pub truncated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    pub is_daemon: bool,
}

/// A one-shot "move the running tool to the background" signal shared between
/// the host (the TUI key handler) and the tools it registered.
///
/// The host owns one signal per session and hands a clone to every terminal
/// tool; the tool races it against cancel/commit. `request` is edge-triggered:
/// a request that lands while no tool is running is dropped (`take` clears the
/// flag), so a stray keypress can never detach the *next* command.
#[derive(Clone, Default)]
pub struct DetachSignal {
    pending: Arc<tokio::sync::Notify>,
    requested: Arc<std::sync::atomic::AtomicBool>,
}

impl DetachSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the currently-running terminal tool to detach to the background.
    /// Returns `true` when a request was recorded (the caller cannot know
    /// whether a tool is actually running — the tool decides on consume).
    pub fn request(&self) -> bool {
        self.requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.pending.notify_waiters();
        true
    }

    /// Whether a detach has been requested and not yet consumed.
    pub fn is_requested(&self) -> bool {
        self.requested.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Clear a recorded request without acting on it (idle-key no-op).
    pub fn take(&self) -> bool {
        self.requested
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Resolves when a detach is requested. Race-safe: the flag is checked
    /// against the notified future registration, so a request between the
    /// check and the await is never lost.
    pub async fn requested(&self) {
        loop {
            let notified = self.pending.notified();
            if self.is_requested() {
                return;
            }
            notified.await;
        }
    }
}

/// A background job that has stopped, pushed to the host instead of waiting to be polled.
///
/// The tail is read once, at completion, so the host can hand the model the end of the log
/// without another round trip. `status` is the same string `process poll` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobCompletion {
    pub id: String,
    pub command: String,
    pub status: String,
    pub elapsed_secs: u64,
    pub log_path: String,
    pub output_tail: String,
    /// The session that started the job. A host with more than one session (the TUI's tabs)
    /// reports the completion to this session, not to whichever one is on screen when the job
    /// stops.
    pub session_id: Option<String>,
}

/// Called exactly once per background job, from the task that reaped it.
pub type JobCompletionNotifier = Arc<dyn Fn(JobCompletion) + Send + Sync>;

struct InternalJob {
    id: String,
    command: String,
    workdir: PathBuf,
    status: Arc<Mutex<String>>,
    started_at: Instant,
    log_path: PathBuf,
    is_daemon: bool,
    /// Shared with the spawned task: whoever finishes first (a kill or the process itself) takes
    /// the sender, so a job that already stopped can never be reported as killed afterwards.
    kill_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    stdin_tx: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    done_notify: Arc<Notify>,
    session_id: Option<String>,
}

/// Everything the spawned task needs to announce exactly one completion.
struct JobRun {
    cmd_str: String,
    workdir: PathBuf,
    network: crate::tools::netguard::NetworkPolicy,
    status: Arc<Mutex<String>>,
    kill_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    stdin_tx: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    done_notify: Arc<Notify>,
    any_done_notify: Arc<Notify>,
    notifier: Arc<Mutex<Option<JobCompletionNotifier>>>,
    notify_id: String,
    notify_command: String,
    notify_log: PathBuf,
    notify_session: Option<String>,
    is_daemon: bool,
    started_at: Instant,
}

impl JobRun {
    /// Set the final status and, if anyone is listening, deliver the completion event. Called once
    /// per job, from whichever path stopped it.
    fn finish(&self, new_status: String) {
        {
            let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
            *st = new_status.clone();
        }
        // The job has stopped: a later `kill` or `send_input` is a no-op / closed.
        let _ = self
            .kill_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let _ = self
            .stdin_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.done_notify.notify_waiters();
        self.any_done_notify.notify_waiters();
        let elapsed_secs = self.started_at.elapsed().as_secs();
        let record = StoredJob {
            id: self.notify_id.clone(),
            command: self.notify_command.clone(),
            workdir: self.workdir.to_string_lossy().to_string(),
            status: new_status.clone(),
            elapsed_secs,
            log_path: self.notify_log.to_string_lossy().to_string(),
            is_daemon: self.is_daemon,
            session_id: self.notify_session.clone(),
        };
        write_stored_job(&self.notify_log.with_extension("json"), &record);
        let callback = self
            .notifier
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(callback) = callback {
            callback(JobCompletion {
                id: self.notify_id.clone(),
                command: self.notify_command.clone(),
                status: new_status,
                elapsed_secs,
                log_path: self.notify_log.to_string_lossy().to_string(),
                output_tail: read_tail(&self.notify_log, 40),
                session_id: self.notify_session.clone(),
            });
        }
    }

    async fn run(
        self,
        kill_rx: oneshot::Receiver<()>,
        mut stdin_rx: mpsc::UnboundedReceiver<String>,
        log_file: File,
    ) {
        // Every exit path — a refused spawn, a kill, a natural exit — lands here exactly once.
        // Setting the status and announcing the completion together is what keeps `process
        // poll` and the host's notification from disagreeing about whether a job is done.
        let stdout = log_file
            .try_clone()
            .map(std::process::Stdio::from)
            .unwrap_or_else(|_| std::process::Stdio::null());
        let mut cmd = crate::tools::shell::shell_command(&self.cmd_str);
        cmd.current_dir(&self.workdir)
            .stdin(std::process::Stdio::piped())
            .stdout(stdout)
            .stderr(log_file)
            // Never leak the cached sudo password into a background child.
            .env_remove("SUDO_PASSWORD");

        // Lead a fresh process group so a kill takes the whole tree with it, not just the shell.
        #[cfg(unix)]
        cmd.process_group(0);

        if let Err(error) = crate::tools::netguard::apply(&mut cmd, self.network) {
            self.finish(format!(
                "failed to spawn: cannot enforce tools.network = {}: {error}",
                self.network.as_str()
            ));
            return;
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.finish(format!("failed to spawn: {}", e));
                return;
            }
        };

        if let Some(mut child_stdin) = child.stdin.take() {
            tokio::spawn(async move {
                while let Some(chunk) = stdin_rx.recv().await {
                    if child_stdin.write_all(chunk.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = child_stdin.flush().await;
                }
            });
        }

        tokio::select! {
            _ = kill_rx => {
                // Kill the whole process group first: the direct child is a shell and its
                // descendants would otherwise survive a reported kill.
                crate::tools::shell::kill_process_group(child.id());
                let _ = child.kill().await;
                self.finish("killed".to_string());
            }
            res = child.wait() => {
                let status = match res {
                    Ok(status) => {
                        if status.success() {
                            "completed (exit 0)".to_string()
                        } else {
                            format!("failed (exit {})", status.code().unwrap_or(-1))
                        }
                    }
                    Err(e) => format!("error: {}", e),
                };
                self.finish(status);
            }
        }
    }
}

#[derive(Clone)]
pub struct BackgroundTaskQueue {
    jobs_dir: PathBuf,
    jobs: Arc<Mutex<HashMap<String, InternalJob>>>,
    /// Optional sink for completion events. `None` keeps the queue poll-only, which is what
    /// subagents and tests get.
    completion_notifier: Arc<Mutex<Option<JobCompletionNotifier>>>,
    /// Job ids whose completion output has already been delivered to the model
    /// exactly once — claimed either by a wait/poll retrieval (`poll`) or by
    /// the host's completion notifier (`claim_completion_delivery`). Whoever
    /// claims first wins; every later path returns a pointer, never the tail
    /// again. This is what stops a finished job's output from entering the
    /// context two or three times (poll result + persisted notice + steer).
    delivered: Arc<Mutex<std::collections::HashSet<String>>>,
    any_done_notify: Arc<Notify>,
    /// `tools.network`: a backgrounded command is still a command the agent started, so it gets
    /// the same boundary rather than escaping it by adding `&`.
    network: crate::tools::netguard::NetworkPolicy,
    session_id: Option<String>,
    /// Session-scoped command bans shared with the terminal tool. A queued
    /// job outlives the tool call that spawned it (background/detach), so the
    /// per-call ban guard cannot stop it — the queue checks the same list at
    /// spawn time and kills matching running jobs when a ban lands.
    command_bans: Option<Arc<CommandBans>>,
    /// Shared with every terminal tool built on this queue: the host requests
    /// a detach here (Ctrl+D) and the running tool consumes it.
    detach_signal: DetachSignal,
}

impl BackgroundTaskQueue {
    pub fn new(jobs_dir: PathBuf) -> Self {
        if let Err(error) = std::fs::create_dir_all(&jobs_dir) {
            // Constructor cannot fail; the spawn path re-checks and reports with full context.
            tracing::warn!("cannot create jobs dir '{}': {error}", jobs_dir.display());
        }
        let highest = highest_job_number(&jobs_dir);
        if highest > 0 {
            JOB_COUNTER.fetch_max(highest + 1, Ordering::Relaxed);
        }
        Self {
            jobs_dir,
            jobs: Arc::new(Mutex::new(HashMap::new())),
            completion_notifier: Arc::new(Mutex::new(None)),
            delivered: Arc::new(Mutex::new(std::collections::HashSet::new())),
            any_done_notify: Arc::new(Notify::new()),
            network: crate::tools::netguard::NetworkPolicy::Allow,
            session_id: None,
            command_bans: None,
            detach_signal: DetachSignal::new(),
        }
    }

    /// Scope this queue to an explicit session ID.
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        let sid = session_id.into();
        self.session_id = if sid.trim().is_empty() {
            None
        } else {
            Some(sid)
        };
        self
    }

    /// Current session scoping, if any.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Install the callback that wakes the host when a job stops.
    ///
    /// Set after construction because the host owns the channel the callback sends on; the queue
    /// itself must stay usable (and poll-only) when no one is listening.
    pub fn set_completion_notifier(&self, notifier: JobCompletionNotifier) {
        *self
            .completion_notifier
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(notifier);
    }

    /// Apply `tools.network` to every job this queue spawns.
    pub fn with_network_policy(mut self, policy: crate::tools::netguard::NetworkPolicy) -> Self {
        self.network = policy;
        self
    }

    /// Share the session's command-ban list with this queue: banned commands
    /// are refused at spawn, and a ban landing later kills matching running
    /// jobs (the per-call guard only covers the foreground wait).
    pub fn with_command_bans(mut self, bans: Arc<CommandBans>) -> Self {
        self.command_bans = Some(bans);
        self
    }

    /// The ban pattern matching `command`, when this queue enforces bans.
    pub fn banned_pattern(&self, command: &str) -> Option<String> {
        self.command_bans
            .as_ref()
            .and_then(|bans| bans.matching(command))
    }

    /// Kill every running job whose command matches `pattern`. Called when a
    /// ban lands so detached/background jobs stop too, not just the
    /// foreground wait. Returns the killed job ids.
    pub fn kill_matching(&self, pattern: &str) -> Vec<String> {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return Vec::new();
        }
        let ids: Vec<String> = {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.values()
                .filter(|job| {
                    job.command.contains(pattern)
                        && matches!(
                            &*job.status.lock().unwrap_or_else(|e| e.into_inner()),
                            s if s == "running"
                        )
                })
                .map(|job| job.id.clone())
                .collect()
        };
        let mut killed = Vec::new();
        for id in &ids {
            if matches!(self.kill(id), Ok(true)) {
                killed.push(id.clone());
            }
        }
        killed
    }

    /// Create the jobs directory if needed and open a fresh log file for `log_path`.
    fn open_log(&self, log_path: &Path) -> Result<File, HarnessError> {
        if let Err(error) = std::fs::create_dir_all(&self.jobs_dir) {
            return Err(HarnessError::Io(format!(
                "Failed to create jobs directory '{}': {}",
                self.jobs_dir.display(),
                error
            )));
        }
        File::create(log_path).map_err(|e| {
            HarnessError::Io(format!(
                "Failed to create background log file '{}': {}",
                log_path.display(),
                e
            ))
        })
    }

    /// Delete finished job logs beyond the newest [`MAX_RETAINED_JOB_LOGS`].
    ///
    /// Job output lands in `jobs_dir/<id>.log` and nothing ever removed it (checkpoints and
    /// delegate records are pruned; job logs were not), so the directory grew without bound
    /// for as long as the harness ran. Logs of jobs still in the map — running or not yet
    /// reaped — are never candidates.
    fn prune_finished_logs(&self) {
        let running: HashSet<PathBuf> = self
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|job| job.log_path.clone())
            .collect();
        let Ok(entries) = std::fs::read_dir(&self.jobs_dir) else {
            return;
        };
        let mut logs: Vec<(PathBuf, std::time::SystemTime)> = entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
            .filter(|entry| !running.contains(&entry.path()))
            .filter_map(|entry| {
                entry
                    .metadata()
                    .ok()
                    .and_then(|meta| meta.modified().ok())
                    .map(|modified| (entry.path(), modified))
            })
            .collect();
        logs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
        for (path, _) in logs.iter().skip(MAX_RETAINED_JOB_LOGS) {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(path.with_extension("json"));
        }
    }

    pub fn spawn(&self, command: &str, workdir: &Path) -> Result<String, HarnessError> {
        self.spawn_with_options(command, workdir, SpawnOptions::default())
    }

    pub fn spawn_with_options(
        &self,
        command: &str,
        workdir: &Path,
        options: SpawnOptions,
    ) -> Result<String, HarnessError> {
        if let Some(pattern) = self.banned_pattern(command) {
            return Err(HarnessError::ToolExecutionFailed {
                tool: "terminal".to_string(),
                reason: format!(
                    "Command blocked: the user banned commands matching `{pattern}` for this session. Refused command: `{}`.",
                    command.trim()
                ),
            });
        }
        // Never reuse an id whose log or metadata already exists on disk: the
        // counter resets per process, and finished jobs must survive restarts.
        let id = loop {
            let num = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = format!("job_{:06x}", num);
            let log = self.jobs_dir.join(format!("{}.log", candidate));
            let meta = self.jobs_dir.join(format!("{}.json", candidate));
            if !log.exists() && !meta.exists() {
                break candidate;
            }
        };
        let log_path = self.jobs_dir.join(format!("{}.log", id));

        self.prune_finished_logs();
        let log_file = self.open_log(&log_path)?;

        let (kill_tx, kill_rx) = oneshot::channel();
        let (stdin_tx, stdin_rx) = mpsc::unbounded_channel();
        let status = Arc::new(Mutex::new("running".to_string()));
        let started_at = Instant::now();
        let kill_tx = Arc::new(Mutex::new(Some(kill_tx)));
        let stdin_tx = Arc::new(Mutex::new(Some(stdin_tx)));
        let done_notify = Arc::new(Notify::new());

        // Register before spawning: a command that exits instantly must be findable by `process`
        // the moment its completion event reaches the host, not a scheduler tick later.
        //
        // The job belongs to the session that started it. The task-local is the session of the
        // turn this call ran in — it is right even when the user has since moved to another
        // session — and the queue's own scope covers the hosts that have no turn.
        let session_id = crate::session_context::current().or_else(|| self.session_id.clone());
        let internal = InternalJob {
            id: id.clone(),
            command: command.to_string(),
            workdir: workdir.to_path_buf(),
            status: status.clone(),
            started_at,
            log_path: log_path.clone(),
            is_daemon: options.is_daemon,
            kill_tx: kill_tx.clone(),
            stdin_tx: stdin_tx.clone(),
            done_notify: done_notify.clone(),
            session_id: session_id.clone(),
        };
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), internal);

        let run = JobRun {
            cmd_str: command.to_string(),
            workdir: workdir.to_path_buf(),
            network: self.network,
            status,
            kill_tx,
            stdin_tx,
            done_notify,
            any_done_notify: self.any_done_notify.clone(),
            notifier: self.completion_notifier.clone(),
            notify_id: id.clone(),
            notify_command: command.to_string(),
            notify_log: log_path,
            notify_session: session_id,
            is_daemon: options.is_daemon,
            started_at,
        };

        tokio::spawn(run.run(kill_rx, stdin_rx, log_file));

        info!(id = %id, command = %command, is_daemon = options.is_daemon, "Spawned background task");
        Ok(id)
    }

    /// The detach signal associated with this queue: terminal tools built on
    /// this queue watch it, the host requests a detach through it (Ctrl+D).
    pub fn detach_signal(&self) -> DetachSignal {
        self.detach_signal.clone()
    }

    /// Ask the currently-running terminal tool to detach to the background.
    /// Edge-triggered: with nothing running, the request is consumed by the
    /// next tool start check and has no effect.
    pub fn request_detach(&self) {
        self.detach_signal.request();
    }

    fn session_matches(&self, job_session: Option<&str>) -> bool {
        match (self.session_id.as_deref(), job_session) {
            (Some(expected), Some(actual)) => expected == actual,
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    fn persisted_jobs(&self) -> Vec<StoredJob> {
        read_stored_jobs(&self.jobs_dir)
            .into_iter()
            .filter(|record| self.session_matches(record.session_id.as_deref()))
            .collect()
    }

    fn find_persisted_job(&self, id: &str) -> Option<StoredJob> {
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return None;
        }
        let bytes = std::fs::read(self.jobs_dir.join(format!("{id}.json"))).ok()?;
        let record: StoredJob = serde_json::from_slice(&bytes).ok()?;
        if !self.session_matches(record.session_id.as_deref()) {
            return None;
        }
        Some(record)
    }

    pub fn list(&self) -> Vec<JobSummary> {
        let mut list: Vec<JobSummary> = {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.values()
                .filter(|j| self.session_matches(j.session_id.as_deref()))
                .map(|j| JobSummary {
                    id: j.id.clone(),
                    command: j.command.clone(),
                    workdir: j.workdir.to_string_lossy().to_string(),
                    status: j.status.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                    elapsed_secs: j.started_at.elapsed().as_secs(),
                    log_path: j.log_path.to_string_lossy().to_string(),
                    is_daemon: j.is_daemon,
                })
                .collect()
        };
        let mut seen: HashSet<String> = list.iter().map(|j| j.id.clone()).collect();
        for record in self.persisted_jobs() {
            if seen.insert(record.id.clone()) {
                list.push(stored_job_summary(record));
            }
        }
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list
    }

    /// Returns `true` if any non-daemon background job owned by this session is still running.
    pub fn has_running_foreground_jobs(&self) -> bool {
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.values().any(|j| {
            let matches_session = match (&self.session_id, &j.session_id) {
                (Some(expected), Some(actual)) => expected == actual,
                (Some(_), None) => false,
                (None, _) => true,
            };
            matches_session
                && !j.is_daemon
                && j.status.lock().unwrap_or_else(|e| e.into_inner()).as_str() == "running"
        })
    }

    /// How many non-daemon shell jobs owned by this session are still active.
    pub fn list_active_shell_count(&self) -> usize {
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.values()
            .filter(|j| {
                let matches_session = match (&self.session_id, &j.session_id) {
                    (Some(expected), Some(actual)) => expected == actual,
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                matches_session
                    && !j.is_daemon
                    && matches!(
                        j.status.lock().unwrap_or_else(|e| e.into_inner()).as_str(),
                        "running" | "pending" | "queued" | "in_progress"
                    )
            })
            .count()
    }

    /// Atomically claim exactly-once delivery of a finished job's output for
    /// the completion notifier. Returns `true` when the caller won the claim
    /// (notifier should deliver its notice); `false` when the output was
    /// already delivered (e.g. the model retrieved it via wait/poll first) and
    /// the notifier must stay silent — no persisted notice, no steer, no wake.
    pub fn claim_completion_delivery(&self, id: &str) -> bool {
        self.delivered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string())
    }

    /// Whether a finished job's output has already been delivered exactly once.
    pub fn completion_already_delivered(&self, id: &str) -> bool {
        self.delivered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }

    /// Model-facing poll: when the job has finished, this retrieval claims
    /// delivery — the first completed poll/wait returns the output tail, later
    /// ones return `already_delivered` with an empty tail so the same output
    /// never enters the context twice.
    pub fn poll(&self, id: &str, tail_lines: usize) -> Result<JobPollResult, HarnessError> {
        self.poll_inner(id, tail_lines, true)
    }

    /// Non-claiming poll for internal/UI observers (progress feeds, detach
    /// snapshots, the web jobs API): always returns the current tail and never
    /// consumes the one delivery a model-facing retrieval or the completion
    /// notifier may still make.
    pub fn poll_peek(&self, id: &str, tail_lines: usize) -> Result<JobPollResult, HarnessError> {
        self.poll_inner(id, tail_lines, false)
    }

    fn poll_inner(
        &self,
        id: &str,
        tail_lines: usize,
        claim: bool,
    ) -> Result<JobPollResult, HarnessError> {
        let live = {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.get(id)
                .filter(|j| self.session_matches(j.session_id.as_deref()))
                .map(|job| {
                    let status = job.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    (
                        job.command.clone(),
                        status,
                        job.started_at.elapsed().as_secs(),
                        job.log_path.clone(),
                    )
                })
        };
        let (command, status, elapsed_secs, log_path) = match live {
            Some(found) => found,
            None => {
                let record = self.find_persisted_job(id).ok_or_else(|| {
                    HarnessError::ToolExecutionFailed {
                        tool: "process".to_string(),
                        reason: format!("Background job '{}' not found", id),
                    }
                })?;
                (
                    record.command,
                    record.status,
                    record.elapsed_secs,
                    PathBuf::from(record.log_path),
                )
            }
        };

        // Exactly-once delivery: a claiming poll of a finished job either wins
        // the claim (and returns the tail — the one copy the model gets) or
        // loses it (output already delivered via an earlier retrieval or the
        // completion notice) and returns an empty tail with the flag set.
        let already_delivered = if claim && status != "running" {
            !self.claim_completion_delivery(id)
        } else {
            self.completion_already_delivered(id)
        };
        let output_tail = if already_delivered && claim {
            String::new()
        } else {
            read_tail(&log_path, tail_lines.max(1))
        };

        Ok(JobPollResult {
            id: id.to_string(),
            command,
            status,
            elapsed_secs,
            log_path: log_path.to_string_lossy().to_string(),
            output_tail,
            already_delivered,
        })
    }

    /// Model-facing full-log retrieval: returns the entire output file for a job (running or
    /// finished) instead of only a tail, bounded by [`MAX_JOB_LOG_SERVE_BYTES`]. Does not touch
    /// the exactly-once delivery claim: reading a log is inspection, not a poll.
    pub fn read_log(&self, id: &str) -> Result<JobLogResult, HarnessError> {
        let live = {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.get(id)
                .filter(|j| self.session_matches(j.session_id.as_deref()))
                .map(|job| {
                    let status = job.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    (
                        job.command.clone(),
                        status,
                        job.started_at.elapsed().as_secs(),
                        job.log_path.clone(),
                    )
                })
        };
        let (command, status, elapsed_secs, log_path) = match live {
            Some(found) => found,
            None => {
                let record = self.find_persisted_job(id).ok_or_else(|| {
                    HarnessError::ToolExecutionFailed {
                        tool: "process".to_string(),
                        reason: format!("Background job '{}' not found", id),
                    }
                })?;
                (
                    record.command,
                    record.status,
                    record.elapsed_secs,
                    PathBuf::from(record.log_path),
                )
            }
        };

        let (content, truncated) = read_full_log(&log_path);
        Ok(JobLogResult {
            id: id.to_string(),
            command,
            status,
            elapsed_secs,
            log_path: log_path.to_string_lossy().to_string(),
            content,
            truncated,
        })
    }

    pub fn kill(&self, id: &str) -> Result<bool, HarnessError> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = jobs.get_mut(id) {
            if let Some(ref expected) = self.session_id {
                if job.session_id.as_ref() != Some(expected) {
                    return Err(HarnessError::ToolExecutionFailed {
                        tool: "process".to_string(),
                        reason: format!("Background job '{}' not found", id),
                    });
                }
            }
            let sender = job.kill_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(tx) = sender {
                let _ = tx.send(());
                *job.status.lock().unwrap_or_else(|e| e.into_inner()) = "killed".to_string();
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Send input to a running background job's stdin.
    pub fn send_input(&self, id: &str, input: &str) -> Result<(), HarnessError> {
        let sender = {
            let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let job = jobs
                .get(id)
                .filter(|j| match (&self.session_id, &j.session_id) {
                    (Some(expected), Some(actual)) => expected == actual,
                    (Some(_), None) => false,
                    (None, _) => true,
                })
                .ok_or_else(|| HarnessError::ToolExecutionFailed {
                    tool: "process".to_string(),
                    reason: format!("Background job '{}' not found", id),
                })?;
            let tx = job
                .stdin_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            tx
        };
        let Some(tx) = sender else {
            return Err(HarnessError::ToolExecutionFailed {
                tool: "process".to_string(),
                reason: format!("Background job '{}' is no longer running", id),
            });
        };
        tx.send(input.to_string())
            .map_err(|_| HarnessError::ToolExecutionFailed {
                tool: "process".to_string(),
                reason: format!("Background job '{}' stdin pipe is closed", id),
            })
    }

    /// Wait for a specific job (or any running job in this session if `id` is `None`) to finish,
    /// bounded by `timeout` and `cancel_token`.
    pub async fn wait(
        &self,
        id: Option<&str>,
        timeout: Option<std::time::Duration>,
        tail_lines: usize,
        cancel_token: &CancellationToken,
    ) -> Result<JobWaitResult, HarnessError> {
        let deadline = timeout.map(|d| tokio::time::Instant::now() + d);

        if let Some(target_id) = id {
            let (done_notify, initial_status) = {
                let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                let job = jobs
                    .get(target_id)
                    .filter(|j| match (&self.session_id, &j.session_id) {
                        (Some(expected), Some(actual)) => expected == actual,
                        (Some(_), None) => false,
                        (None, _) => true,
                    })
                    .ok_or_else(|| HarnessError::ToolExecutionFailed {
                        tool: "process".to_string(),
                        reason: format!("Background job '{}' not found", target_id),
                    })?;
                let st = job.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
                (job.done_notify.clone(), st)
            };

            if initial_status != "running" {
                return Ok(JobWaitResult {
                    completed: true,
                    timed_out: false,
                    job: self.poll(target_id, tail_lines)?,
                });
            }

            loop {
                // Register the Notified future BEFORE re-checking status to avoid missing a
                // wakeup that lands between the status check and `.await`.
                let notified = done_notify.notified();
                let current_status = {
                    let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                    jobs.get(target_id)
                        .map(|j| j.status.lock().unwrap_or_else(|e| e.into_inner()).clone())
                        .unwrap_or_else(|| "unknown".to_string())
                };
                if current_status != "running" {
                    return Ok(JobWaitResult {
                        completed: true,
                        timed_out: false,
                        job: self.poll(target_id, tail_lines)?,
                    });
                }

                let sleep_fut = async {
                    match deadline {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                };

                tokio::select! {
                    _ = cancel_token.cancelled() => {
                        return Err(HarnessError::Cancelled);
                    }
                    _ = notified => {}
                    _ = sleep_fut => {
                        let job = self.poll(target_id, tail_lines)?;
                        let completed = job.status != "running";
                        return Ok(JobWaitResult {
                            completed,
                            timed_out: !completed,
                            job,
                        });
                    }
                }
            }
        } else {
            // Wait for any running job in this session to complete.
            let mut watched_running: Vec<String> = self
                .list()
                .into_iter()
                .filter(|j| j.status == "running")
                .map(|j| j.id)
                .collect();
            if watched_running.is_empty() {
                return Err(HarnessError::ToolExecutionFailed {
                    tool: "process".to_string(),
                    reason: "No running background jobs to wait for".to_string(),
                });
            }
            watched_running.sort();

            loop {
                let notified = self.any_done_notify.notified();
                let current_jobs = self.list();
                if let Some(finished) = current_jobs
                    .iter()
                    .find(|j| watched_running.contains(&j.id) && j.status != "running")
                {
                    return Ok(JobWaitResult {
                        completed: true,
                        timed_out: false,
                        job: self.poll(&finished.id, tail_lines)?,
                    });
                }

                let sleep_fut = async {
                    match deadline {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                };

                tokio::select! {
                    _ = cancel_token.cancelled() => {
                        return Err(HarnessError::Cancelled);
                    }
                    _ = notified => {}
                    _ = sleep_fut => {
                        let target = watched_running.first().cloned().unwrap_or_default();
                        let job = self.poll(&target, tail_lines)?;
                        let completed = job.status != "running";
                        return Ok(JobWaitResult {
                            completed,
                            timed_out: !completed,
                            job,
                        });
                    }
                }
            }
        }
    }
}

fn read_full_log(path: &Path) -> (String, bool) {
    let Ok(bytes) = std::fs::read(path) else {
        return (String::new(), false);
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if text.len() <= MAX_JOB_LOG_SERVE_BYTES {
        return (text, false);
    }
    let marker = format!(
        "\n\n[log clipped from {} bytes to {}; full file: {}]\n\n",
        text.len(),
        MAX_JOB_LOG_SERVE_BYTES,
        path.display()
    );
    (
        crate::tools::clip_middle(&text, MAX_JOB_LOG_SERVE_BYTES, &marker),
        true,
    )
}

fn read_tail(path: &Path, count: usize) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return String::new();
    };

    // Read backwards in chunks until the requested number of lines is behind us. A completion
    // event is pushed automatically, so this must stay proportional to the tail, not to a build
    // log that may be hundreds of megabytes.
    const CHUNK: u64 = 16 * 1024;
    // Byte cap as well as a line cap: a log with fewer than `count` newlines in total (one
    // 500 MB line from a minified blob) would otherwise be read in full to return `count`
    // lines. Scanning stops after this many bytes from the end of the file.
    const MAX_SCAN_BYTES: u64 = 1024 * 1024;
    let mut pos = len;
    let mut buf: Vec<u8> = Vec::new();
    let mut newlines = 0usize;
    let mut scanned: u64 = 0;
    while pos > 0 && newlines <= count && scanned < MAX_SCAN_BYTES {
        let read_size = CHUNK.min(pos).min(MAX_SCAN_BYTES - scanned);
        scanned += read_size;
        pos -= read_size;
        if file.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let mut chunk = vec![0u8; read_size as usize];
        if file.read_exact(&mut chunk).is_err() {
            break;
        }
        newlines += chunk.iter().filter(|&&byte| byte == b'\n').count();
        chunk.extend_from_slice(&buf);
        buf = chunk;
    }

    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(count);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn test_queue() -> (tempfile::TempDir, BackgroundTaskQueue) {
        let dir = tempfile::tempdir().expect("temp dir");
        let queue = BackgroundTaskQueue::new(dir.path().join("jobs"));
        (dir, queue)
    }

    #[tokio::test]
    async fn a_finished_job_announces_its_status_and_tail() {
        let (_dir, queue) = test_queue();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        queue.set_completion_notifier(Arc::new(move |completion| {
            let _ = tx.send(completion);
        }));

        let id = queue
            .spawn("echo luna-job-done", Path::new("."))
            .expect("spawn");
        let completion = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("completion event")
            .expect("notifier fired");

        assert_eq!(completion.id, id);
        assert_eq!(completion.status, "completed (exit 0)");
        assert!(
            completion.output_tail.contains("luna-job-done"),
            "tail: {:?}",
            completion.output_tail
        );
        // The event and `process poll` describe the same finished job.
        let polled = queue.poll(&id, 40).expect("poll");
        assert_eq!(polled.status, "completed (exit 0)");
        assert!(polled.output_tail.contains("luna-job-done"));
    }

    /// Regression: a foreground `terminal` run delivered through the queue's
    /// claiming `wait`/`poll` must lose the notifier's exactly-once claim, so
    /// the host forwarder stays silent (no `[background job finished]` card,
    /// no notice, no wake). A job the model never waited on still claims.
    #[tokio::test]
    async fn foreground_wait_claims_delivery_detached_job_still_claims() {
        let (_dir, queue) = test_queue();

        // Foreground shape: spawn then claiming wait (what `run_via_queue`
        // and the `wait_ms_before_async` completed path already do).
        let fg_id = queue.spawn("echo fg-done", Path::new(".")).expect("spawn");
        let waited = queue
            .wait(
                Some(&fg_id),
                Some(Duration::from_secs(10)),
                40,
                &CancellationToken::new(),
            )
            .await
            .expect("wait");
        assert!(waited.completed, "foreground wait must complete");
        assert!(
            waited.job.output_tail.contains("fg-done"),
            "foreground wait must deliver the output: {:?}",
            waited.job.output_tail
        );
        assert!(
            !queue.claim_completion_delivery(&fg_id),
            "foreground-delivered job must lose the notifier claim"
        );
        assert!(queue.completion_already_delivered(&fg_id));

        // Repeat poll is `already_delivered` with an empty tail — the output
        // must never be delivered a second time.
        let repeat = queue.poll(&fg_id, 40).expect("repeat poll");
        assert!(repeat.already_delivered);
        assert!(repeat.output_tail.is_empty());

        // Detached/background shape: nobody waited, so the notifier wins.
        let bg_id = queue.spawn("echo bg-done", Path::new(".")).expect("spawn");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let peeked = queue.poll_peek(&bg_id, 40).expect("peek");
            if peeked.status.starts_with("completed") {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "job never completed"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            queue.claim_completion_delivery(&bg_id),
            "undelivered background job must still claim — detach/background notifications stay"
        );
    }

    /// The job belongs to the session that started it: a completion handed to another session
    /// wakes the wrong conversation, so the session travels with the job.
    #[tokio::test]
    async fn a_job_carries_the_session_that_started_it() {
        let (_dir, queue) = test_queue();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        queue.set_completion_notifier(Arc::new(move |completion| {
            let _ = tx.send(completion);
        }));

        let id = crate::session_context::scope("session-a", None, async {
            queue.spawn("echo scoped", Path::new(".")).expect("spawn")
        })
        .await;

        let completion = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("completion event")
            .expect("notifier fired");
        assert_eq!(completion.id, id);
        assert_eq!(completion.session_id.as_deref(), Some("session-a"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_killed_job_announces_once_and_cannot_be_killed_again() {
        let (_dir, queue) = test_queue();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        queue.set_completion_notifier(Arc::new(move |completion| {
            let _ = tx.send(completion);
        }));

        let id = queue.spawn("sleep 30", Path::new(".")).expect("spawn");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(queue.kill(&id).expect("kill"));

        let completion = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("completion event")
            .expect("notifier fired");
        assert_eq!(completion.id, id);
        assert_eq!(completion.status, "killed");
        assert!(
            rx.try_recv().is_err(),
            "a completion must fire exactly once"
        );
        assert!(
            !queue.kill(&id).expect("second kill"),
            "a stopped job is no longer killable"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_killed_job_takes_its_grandchildren_with_it() {
        let (_dir, queue) = test_queue();
        let id = queue
            .spawn("sleep 60 & echo grandchild:$!; wait", Path::new("."))
            .expect("spawn");

        // Wait until the shell has printed the grandchild pid.
        let mut grandchild = None;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let Ok(polled) = queue.poll(&id, 40) else {
                continue;
            };
            if let Some(pid) = polled
                .output_tail
                .lines()
                .find_map(|line| line.strip_prefix("grandchild:"))
                .and_then(|pid| pid.trim().parse::<i32>().ok())
            {
                grandchild = Some(pid);
                break;
            }
        }
        let grandchild = grandchild.expect("grandchild pid");

        assert!(queue.kill(&id).expect("kill"));
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Signal 0 probes existence without sending anything.
        let alive = unsafe { libc::kill(grandchild, 0) == 0 };
        assert!(!alive, "grandchild {grandchild} survived the job kill");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_background_job_does_not_inherit_the_sudo_password() {
        // SAFETY: tests in this crate run in one process; this only adds an env var that every
        // background command is expected to strip, so it cannot change another test's result.
        std::env::set_var("SUDO_PASSWORD", "luna-test-sentinel");
        let (_dir, queue) = test_queue();
        let id = queue
            .spawn(
                "if [ -z \"${SUDO_PASSWORD:-}\" ]; then echo absent; else echo leaked; fi",
                Path::new("."),
            )
            .expect("spawn");
        std::env::remove_var("SUDO_PASSWORD");

        let mut tail = String::new();
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let Ok(polled) = queue.poll(&id, 40) else {
                continue;
            };
            if polled.status.starts_with("completed") {
                tail = polled.output_tail;
                break;
            }
        }
        assert!(tail.contains("absent"), "tail: {tail:?}");
        assert!(!tail.contains("leaked"), "tail: {tail:?}");
    }

    #[test]
    fn the_tail_is_the_last_lines_of_a_large_log() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("big.log");
        let body: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, body).expect("write log");
        assert_eq!(read_tail(&path, 3), "line 4997\nline 4998\nline 4999");

        // A file without a trailing newline still yields exactly the requested lines.
        std::fs::write(&path, "a\nb\nc").expect("write log");
        assert_eq!(read_tail(&path, 2), "b\nc");
    }

    #[tokio::test]
    async fn a_queue_without_a_notifier_still_completes() {
        let (_dir, queue) = test_queue();
        let id = queue
            .spawn("echo no-listener", Path::new("."))
            .expect("spawn");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let polled = queue.poll(&id, 40).expect("poll");
            if polled.status.starts_with("completed") {
                assert!(polled.output_tail.contains("no-listener"));
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "job never completed: {}",
                polled.status
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn queue_scopes_jobs_by_session_id() {
        let dir = tempfile::tempdir().expect("temp dir");
        let q_base = BackgroundTaskQueue::new(dir.path().join("jobs"));
        let q_session_a = q_base.clone().with_session_id("session_a");
        let q_session_b = q_base.clone().with_session_id("session_b");

        let job_a = q_session_a.spawn("echo job_a", Path::new(".")).unwrap();
        let job_b = q_session_b.spawn("echo job_b", Path::new(".")).unwrap();

        // session_a sees only its own job
        let list_a = q_session_a.list();
        assert_eq!(list_a.len(), 1);
        assert_eq!(list_a[0].id, job_a);

        // session_b sees only its own job
        let list_b = q_session_b.list();
        assert_eq!(list_b.len(), 1);
        assert_eq!(list_b[0].id, job_b);

        // session_a cannot poll or kill session_b's job
        assert!(q_session_a.poll(&job_b, 10).is_err());
        assert!(q_session_a.kill(&job_b).is_err());

        // unscoped queue sees both
        assert_eq!(q_base.list().len(), 2);
    }

    #[test]
    fn a_banned_command_is_refused_at_spawn() {
        let dir = tempfile::tempdir().expect("temp dir");
        let bans = Arc::new(CommandBans::new());
        bans.ban("npm install");
        let queue = BackgroundTaskQueue::new(dir.path().join("jobs")).with_command_bans(bans);
        let err = queue
            .spawn("npm install left-pad", dir.path())
            .expect_err("banned command must be refused");
        assert!(
            err.to_string().contains("banned"),
            "error should name the ban: {err}"
        );
        assert!(queue.list().is_empty(), "no job may be registered");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn banning_kills_a_matching_detached_job_but_not_others() {
        let dir = tempfile::tempdir().expect("temp dir");
        let bans = Arc::new(CommandBans::new());
        let queue = Arc::new(
            BackgroundTaskQueue::new(dir.path().join("jobs")).with_command_bans(bans.clone()),
        );
        bans.register_queue(&queue);

        let victim = queue
            .spawn("sleep 30 # ban-victim", Path::new("."))
            .expect("spawn");
        let bystander = queue
            .spawn("sleep 30 # keep-running", Path::new("."))
            .expect("spawn");
        tokio::time::sleep(Duration::from_millis(100)).await;

        bans.ban("ban-victim");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let polled = queue.poll_peek(&victim, 10).expect("poll victim");
            if polled.status == "killed" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "banned job never stopped: {}",
                polled.status
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let bystander_status = queue
            .poll_peek(&bystander, 10)
            .expect("poll bystander")
            .status;
        assert_eq!(bystander_status, "running", "unrelated job must survive");
        assert!(queue.kill(&bystander).expect("cleanup kill"));
    }
}
