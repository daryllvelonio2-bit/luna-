//! The launch-time release check and the in-place update.
//!
//! "Is there a new version?" is "is the latest stable GitHub Release (`/releases/latest`)
//! tagged with a semantic version greater than the version compiled into this binary?"
//! The version is `CARGO_PKG_VERSION`, stamped from `version.workspace` at build time.
//! Release tags look like `v0.1.36`; only strictly newer, non-prerelease tags are offered,
//! so a dev build ahead of the latest release is never nagged to downgrade.
//!
//! The check runs in the background once the chat is up: the TUI surfaces a newer release as a
//! notice with `/update` to install it, and `luna update` runs the same check-and-install from
//! the command line. **Update now** downloads that exact release's platform asset, verifies its
//! SHA-256, and swaps it in beside the running binary, with staged progress and a byte-counted
//! bar. The running process keeps its old inode; the next launch starts the new build.
//!
//! Two rules shape the rest: a launch must not wait on the network (the check gives up after
//! [`CHECK_TIMEOUT`] and any failure means no notice), and an install must never corrupt the
//! running binary (the write goes to a sibling and is renamed into place).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use colored::Colorize;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use harness_core::config::{self, Config};

use super::chat::modal::paint_centred;
use super::chat::ui::get_terminal_width;

/// Environment opt-out for the launch check, read alongside `update.check`.
const NO_UPDATE_CHECK_ENV: &str = "LUNA_NO_UPDATE_CHECK";

fn update_check_disabled_by_env() -> bool {
    match std::env::var(NO_UPDATE_CHECK_ENV) {
        Err(_) => false,
        Ok(value) => {
            let value = value.trim();
            !value.is_empty()
                && !value.eq_ignore_ascii_case("0")
                && !value.eq_ignore_ascii_case("false")
        }
    }
}

/// GitHub token for API calls, from the environment only.
///
/// The launch path must never spawn `gh` (a subprocess + credential lookup on every cold
/// start); the public release endpoint needs no token at all, and a token when present
/// only raises the rate limit.
fn env_github_token() -> Option<String> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// A launch check may not feel like a stall. Two seconds is longer than a healthy request and
/// shorter than the point where the user notices the screen has not settled.
const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// Cap for the small JSON/text API bodies this module reads (release metadata, run lists,
/// the remote manifest). `resp.json()`/`resp.text()` accumulate without bound; a wedged or
/// compromised endpoint returning an endless body must not OOM the updater.
const MAX_API_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Read a response body up to `cap` bytes, truncating past it.
async fn read_capped_bytes(
    mut resp: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, reqwest::Error> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len() + chunk.len() > cap {
            break;
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// `read_capped_bytes` + JSON parse, as an `Option` for the `ok()?` call sites.
async fn read_json_capped(resp: reqwest::Response) -> Option<serde_json::Value> {
    let bytes = read_capped_bytes(resp, MAX_API_BODY_BYTES).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}
/// The artifact is tens of megabytes; the download must not inherit the launch timeout.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Hard cap on downloaded and extracted artifact bytes. Both download paths and zip
/// extraction accumulated into an unbounded `Vec`; a huge or hostile asset would OOM-kill
/// the updater mid-install. The cap is far above a real build (tens of megabytes).
const MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// Cache beside `config.yaml`.
const CACHE_FILE: &str = "update-check.json";
const USER_AGENT: &str = "luna-update-check/1.0";
const GITHUB_ACCEPT: &str = "application/vnd.github+json";

/// What a successful check found: a newer stable release.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateStatus {
    /// The running build in `luna --version` form, e.g. `0.1.35 (2b88e792)`.
    pub current_version: String,
    /// The newer release's version, without the `v` prefix, e.g. `0.1.36`.
    pub latest_version: String,
    /// The newer release's tag as published, e.g. `v0.1.36`.
    pub latest_tag: String,
    /// The release's published notes (`body` on the GitHub release), so the
    /// update popup can tell the user what changed without opening a browser.
    pub release_notes: String,
    /// The release page (`html_url`), e.g.
    /// `https://github.com/<repo>/releases/tag/v0.1.36`.
    pub release_url: String,
}

impl UpdateStatus {
    /// What the build in hand calls itself.
    pub fn current_label(&self) -> &str {
        &self.current_version
    }

    /// What the newer build calls itself: its release tag, e.g. `v0.1.36`.
    pub fn latest_label(&self) -> String {
        self.latest_tag.clone()
    }
}

/// The running build as `luna --version` prints it.
pub const CURRENT_DISPLAY: &str = env!("LUNA_VERSION");
/// This binary's package version (`version.workspace` in the root `Cargo.toml`).
/// The launch check compares the latest release tag against this.
const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------------------------------------------------------------- launch check

/// Ask GitHub whether a newer release exists. `None` means "do not show anything":
/// checking is disabled (`update.check = false` or `LUNA_NO_UPDATE_CHECK`), the latest
/// release is not newer than this binary, the user dismissed that release, or the request
/// failed (offline, rate-limited, malformed response — all silent, never a launch stall).
pub async fn check_at_launch(config: &Config) -> Option<UpdateStatus> {
    if !config.update.check || update_check_disabled_by_env() {
        return None;
    }
    let current = parse_version(PACKAGE_VERSION)?;
    let cache = cache_path();
    let now = now_secs();
    let ttl = config.update.check_interval_hours.saturating_mul(60 * 60);
    let previous = read_cache(&cache);

    // Fresh cache: decide locally, no network call. This is also what makes the
    // after-upgrade relaunch silent — `checked_for` changes with the version, and a
    // fresh entry naming this version as latest compares equal, not newer.
    if let Some(entry) = previous
        .as_ref()
        .filter(|entry| cache_entry_is_fresh(entry, now, ttl, PACKAGE_VERSION))
    {
        return status_if_offered(
            &entry.latest_tag,
            entry.skipped.as_deref(),
            current,
            ReleaseDetails {
                notes: entry.release_notes.clone(),
                url: entry.release_url.clone(),
            },
        );
    }

    let skipped = previous.as_ref().and_then(|entry| entry.skipped.clone());
    let previous_etag = previous.as_ref().and_then(|entry| entry.etag.clone());
    let (latest_tag, etag, details) =
        match fetch_latest_release(&config.update, previous_etag.as_deref()).await {
            FetchOutcome::Latest(info) => (
                info.tag,
                info.etag,
                ReleaseDetails {
                    notes: info.notes,
                    url: info.url,
                },
            ),
            FetchOutcome::NotModified => {
                // 304: the cached tag is still current; only the freshness clock moves.
                let tag = previous
                    .as_ref()
                    .map(|entry| entry.latest_tag.clone())
                    .filter(|tag| !tag.is_empty())
                    .unwrap_or_else(current_tag);
                (
                    tag,
                    previous_etag,
                    ReleaseDetails {
                        notes: previous
                            .as_ref()
                            .map(|entry| entry.release_notes.clone())
                            .unwrap_or_default(),
                        url: previous
                            .as_ref()
                            .map(|entry| entry.release_url.clone())
                            .unwrap_or_default(),
                    },
                )
            }
            FetchOutcome::Failed => {
                // Negative cache: record "checked, nothing newer" so a wedged or rate-limited
                // network is not retried on every launch inside the interval.
                (current_tag(), previous_etag, ReleaseDetails::default())
            }
        };
    write_cache(
        &cache,
        &CacheEntry {
            checked_at: now,
            checked_for: PACKAGE_VERSION.to_string(),
            latest_tag: latest_tag.clone(),
            skipped: skipped.clone(),
            etag,
            release_notes: details.notes.clone(),
            release_url: details.url.clone(),
        },
    );
    status_if_offered(&latest_tag, skipped.as_deref(), current, details)
}

/// This release tag for the running version, e.g. `v0.1.35`.
fn current_tag() -> String {
    format!("v{PACKAGE_VERSION}")
}

/// The release's user-facing details, carried from the GitHub response through
/// the cache into [`UpdateStatus`]. `Default` is what a failure or a legacy
/// cache entry yields: no details, and the popup simply offers no expansion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ReleaseDetails {
    notes: String,
    url: String,
}

/// Force one fresh check, ignoring the cache, the dismissal, and the opt-outs.
/// Used by the settings row's **Check for updates** button: explicit consent
/// to look, with the result surfaced even when nothing is newer.
pub async fn force_check(config: &Config) -> Result<Option<UpdateStatus>, String> {
    forced_status(config).await
}

/// The status to show for `latest_tag`, or `None` when the release is not strictly
/// newer than the running version or the user already dismissed it (dismissal holds
/// until a release greater than the dismissed one exists).
fn status_if_offered(
    latest_tag: &str,
    skipped: Option<&str>,
    current: (u64, u64, u64),
    details: ReleaseDetails,
) -> Option<UpdateStatus> {
    let latest = parse_version(latest_tag)?;
    if latest <= current {
        return None;
    }
    if let Some(skipped_tag) = skipped {
        if skipped_tag == latest_tag {
            return None;
        }
        if let Some(skipped_version) = parse_version(skipped_tag) {
            if latest <= skipped_version {
                return None;
            }
        }
    }
    Some(UpdateStatus {
        current_version: CURRENT_DISPLAY.to_string(),
        latest_version: latest_tag
            .strip_prefix(['v', 'V'])
            .unwrap_or(latest_tag)
            .to_string(),
        latest_tag: latest_tag.to_string(),
        release_notes: details.notes,
        release_url: details.url,
    })
}

/// Dismiss the currently cached newer release (`/update dismiss`).
///
/// Writes `skipped = latest_tag` to the cache next to `config.yaml` and returns the
/// dismissed tag. Returns `None` when no newer release is cached.
pub fn dismiss_update() -> Option<String> {
    let cache = cache_path();
    let mut entry = read_cache(&cache)?;
    let tag = entry.latest_tag.clone();
    if !is_newer_release(PACKAGE_VERSION, &tag) {
        return None;
    }
    entry.skipped = Some(tag.clone());
    write_cache(&cache, &entry);
    Some(tag)
}

/// Dismiss a specific release tag shown in the TUI (`/update dismiss`).
///
/// Same cache write as [`dismiss_update`], keyed to the tag the notice displayed so a
/// cache refreshed in the background cannot redirect the dismissal at another release.
pub fn dismiss_update_tag(tag: &str) -> Option<String> {
    if !is_newer_release(PACKAGE_VERSION, tag) {
        return None;
    }
    let cache = cache_path();
    let mut entry = read_cache(&cache).unwrap_or_default();
    entry.skipped = Some(tag.to_string());
    write_cache(&cache, &entry);
    Some(tag.to_string())
}

// ---------------------------------------------------------------- progress

/// The install steps, in the order the modal reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Preparing,
    Locating,
    Downloading,
    Extracting,
    Installing,
    Done,
}

/// The stages shown as a checklist. `Done` is a terminal marker, not a row.
const STAGES: [Stage; 5] = [
    Stage::Preparing,
    Stage::Locating,
    Stage::Downloading,
    Stage::Extracting,
    Stage::Installing,
];

impl Stage {
    fn rank(self) -> usize {
        match self {
            Stage::Preparing => 0,
            Stage::Locating => 1,
            Stage::Downloading => 2,
            Stage::Extracting => 3,
            Stage::Installing => 4,
            Stage::Done => 5,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Stage::Preparing => "Preparing the update",
            Stage::Locating => "Finding the release build",
            Stage::Downloading => "Downloading the build",
            Stage::Extracting => "Extracting the binary",
            Stage::Installing => "Installing beside the running copy",
            Stage::Done => "Done",
        }
    }
}

#[derive(Debug, Clone)]
struct ProgressState {
    stage: Stage,
    downloaded: u64,
    total: Option<u64>,
    /// Advances once per painted frame; only the spinner and the indeterminate bar read it.
    tick: usize,
}

#[derive(Debug, Clone)]
struct ProgressHeader {
    current: String,
    latest: String,
}

impl ProgressHeader {
    fn new(status: &UpdateStatus) -> Self {
        Self {
            current: status.current_label().to_string(),
            latest: status.latest_label(),
        }
    }
}

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const PAINT_INTERVAL: Duration = Duration::from_millis(90);

/// Repaints the progress box while an install runs.
///
/// Painting lives on its own thread so the spinner keeps moving through steps that are one blocking
/// call (zip extraction, the final rename). The state mutex is held across the whole
/// render-and-write, which keeps two painters from emitting halves of a box out of order.
struct ProgressUi {
    state: Arc<Mutex<ProgressState>>,
    stop: Arc<AtomicBool>,
    header: ProgressHeader,
    painter: Option<JoinHandle<()>>,
}

impl ProgressUi {
    fn start(status: &UpdateStatus) -> Self {
        let state = Arc::new(Mutex::new(ProgressState {
            stage: Stage::Preparing,
            downloaded: 0,
            total: None,
            tick: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let header = ProgressHeader::new(status);

        // The first frame goes out before the first await, so pressing `u` changes the screen at
        // once instead of after the token lookup.
        paint_progress(&header, &state);

        let painter = {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            let header = header.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(PAINT_INTERVAL);
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                    state.tick = state.tick.wrapping_add(1);
                    paint_centred(&render_progress_box(
                        &header,
                        &state,
                        get_terminal_width().saturating_sub(2),
                    ));
                }
            })
        };

        Self {
            state,
            stop,
            header,
            painter: Some(painter),
        }
    }

    fn set_stage(&self, stage: Stage) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.stage = stage;
        if stage == Stage::Downloading {
            state.downloaded = 0;
            state.total = None;
        }
        paint_centred(&render_progress_box(
            &self.header,
            &state,
            get_terminal_width().saturating_sub(2),
        ));
    }

    fn set_bytes(&self, downloaded: u64, total: Option<u64>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.downloaded = downloaded;
        state.total = total;
    }

    /// Stop the animator and wait for its last frame, so no paint can race the result box.
    fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(painter) = self.painter.take() {
            let _ = painter.join();
        }
    }
}

fn paint_progress(header: &ProgressHeader, state: &Mutex<ProgressState>) {
    let state = state.lock().unwrap_or_else(|e| e.into_inner());
    paint_centred(&render_progress_box(
        header,
        &state,
        get_terminal_width().saturating_sub(2),
    ));
}

fn render_progress_box(header: &ProgressHeader, state: &ProgressState, width: usize) -> String {
    let total = width.clamp(32, 76);
    let title = "Updating Luna".bold();
    let mut lines = Vec::new();
    lines.push(format!(
        "╭─ {} {}╮",
        title,
        "─".repeat(total.saturating_sub(visible_len(&title) + 5))
    ));

    lines.push(box_blank(total));
    lines.push(box_row(
        total,
        &format!(
            " {} → {}",
            header.current.bold(),
            header.latest.cyan().bold()
        ),
    ));
    lines.push(box_blank(total));

    let panel = match state.stage {
        Stage::Downloading => "Download",
        Stage::Done => "Complete",
        _ => "Progress",
    };
    lines.push(box_inner_top(total, panel));
    lines.push(box_inner_row(total, &progress_line(total, state)));
    lines.push(box_inner_bottom(total));
    lines.push(box_blank(total));

    for stage in STAGES {
        let done = state.stage == Stage::Done || stage.rank() < state.stage.rank();
        let current = stage == state.stage;
        let mark = if done {
            "✔".green().bold().to_string()
        } else if current {
            SPINNER[state.tick % SPINNER.len()]
                .cyan()
                .bold()
                .to_string()
        } else {
            "·".dimmed().to_string()
        };
        let label = if current && !done {
            stage.label().bold().to_string()
        } else if done {
            stage.label().to_string()
        } else {
            stage.label().dimmed().to_string()
        };
        lines.push(box_row(total, &format!(" {} {}", mark, label)));
    }

    lines.push(format!("╰{}╯", "─".repeat(total.saturating_sub(2))));
    lines.join("\n") + "\n"
}

/// The bar panel: a determinate bar while bytes are arriving, an indeterminate sweep otherwise.
fn progress_line(total: usize, state: &ProgressState) -> String {
    let inner = total.saturating_sub(10);
    let percent = state
        .total
        .filter(|total| *total > 0)
        .map(|total| ((state.downloaded.min(total) as u128 * 100) / total as u128) as usize);

    let meta = if state.stage == Stage::Downloading {
        match (percent, inner) {
            (Some(percent), width) if width >= 44 => match state.total {
                Some(total) => format!(
                    "{percent:>3}%  {} / {}",
                    human_bytes(state.downloaded),
                    human_bytes(total)
                ),
                None => format!("{percent:>3}%  {}", human_bytes(state.downloaded)),
            },
            (Some(percent), width) if width >= 28 => {
                format!("{percent:>3}%  {}", human_bytes(state.downloaded))
            }
            (Some(percent), _) => format!("{percent:>3}%"),
            (None, width) if width >= 28 => human_bytes(state.downloaded),
            _ => "…".to_string(),
        }
    } else {
        state.stage.label().to_string()
    };

    let gap = if meta.is_empty() { 0 } else { 2 };
    let bar_width = inner.saturating_sub(visible_len(&meta) + gap).max(6);
    let bar = render_bar(
        bar_width,
        (state.stage == Stage::Downloading)
            .then_some(percent)
            .flatten(),
        state.tick,
        state.stage == Stage::Done,
    );
    format!("{bar}{}{meta}", " ".repeat(gap))
}

fn render_bar(width: usize, percent: Option<usize>, tick: usize, complete: bool) -> String {
    let width = width.max(1);
    if complete {
        return "█".repeat(width).green().bold().to_string();
    }
    match percent {
        Some(percent) => {
            let filled = (width * percent.min(100)) / 100;
            format!(
                "{}{}",
                "█".repeat(filled).cyan().bold(),
                "░".repeat(width - filled).dimmed()
            )
        }
        None => {
            // A block that sweeps left to right, so a step without a byte count still moves.
            let span = (width / 3).max(3).min(width);
            let position = (tick * 2) % (width + span);
            let mut bar = String::with_capacity(width);
            for cell in 0..width {
                let filled = cell < position && cell + span >= position;
                bar.push(if filled { '█' } else { '░' });
            }
            bar.cyan().bold().to_string()
        }
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn visible_len(text: &str) -> usize {
    dialoguer::console::strip_ansi_codes(text).chars().count()
}

fn truncate_visible(text: &str, room: usize) -> String {
    if visible_len(text) <= room {
        return text.to_string();
    }
    let plain = dialoguer::console::strip_ansi_codes(text);
    let cut: String = plain.chars().take(room.saturating_sub(1)).collect();
    format!("{cut}…")
}

fn box_row(total: usize, content: &str) -> String {
    let max = total.saturating_sub(4);
    let truncated = truncate_visible(content, max);
    let pad = max.saturating_sub(visible_len(&truncated));
    format!("│ {}{} │", truncated, " ".repeat(pad))
}

fn box_blank(total: usize) -> String {
    box_row(total, "")
}

fn box_inner_top(total: usize, label: &str) -> String {
    let dashes = total.saturating_sub(visible_len(label) + 11);
    box_row(
        total,
        &format!(" ┌─ {} {}┐ ", label.cyan(), "─".repeat(dashes)),
    )
}

fn box_inner_row(total: usize, content: &str) -> String {
    let max_inner = total.saturating_sub(10);
    let truncated = truncate_visible(content, max_inner);
    let pad = max_inner.saturating_sub(visible_len(&truncated));
    box_row(total, &format!(" │ {}{} │ ", truncated, " ".repeat(pad)))
}

fn box_inner_bottom(total: usize) -> String {
    box_row(
        total,
        &format!(" └{}┘ ", "─".repeat(total.saturating_sub(8))),
    )
}

// ---------------------------------------------------------------- install

/// Download one small text asset (a `.sha256` file) from a release, capped.
async fn download_small_text(client: &reqwest::Client, url: &str) -> Option<String> {
    let mut req = client.get(url).header("User-Agent", USER_AGENT);
    if let Some(tok) = env_github_token() {
        req = req.bearer_auth(tok);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = read_capped_bytes(resp, 64 * 1024).await.ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Download the platform asset of the exact release the check offered.
///
/// Fetches `/releases/tags/{tag}` for `status.latest_tag` — never blind
/// `/releases/latest` — so the binary installed is the one the notice promised. The
/// checksum comes from the release's `<asset>.sha256` sidecar when published (the
/// release workflow publishes one per binary), falling back to the asset's API
/// `digest`; a present checksum that does not match aborts the install.
async fn download_release_asset(
    config: &Config,
    status: &UpdateStatus,
    progress: Option<&ProgressUi>,
) -> Result<Option<Vec<u8>>, String> {
    let client = reqwest::Client::builder()
        .timeout(INSTALL_TIMEOUT)
        .build()
        .map_err(|e| format!("client error: {e}"))?;

    let release_url = format!(
        "https://api.github.com/repos/{}/releases/tags/{}",
        config.update.repo, status.latest_tag
    );
    let mut req = client
        .get(&release_url)
        .header("Accept", GITHUB_ACCEPT)
        .header("User-Agent", USER_AGENT);
    if let Some(tok) = env_github_token() {
        req = req.bearer_auth(tok);
    }

    let response = match req.send().await {
        Ok(res) if res.status().is_success() => res,
        _ => return Ok(None),
    };

    let body: serde_json::Value = match read_json_capped(response).await {
        Some(b) => b,
        None => return Ok(None),
    };

    let assets = match body.get("assets").and_then(|a| a.as_array()) {
        Some(a) => a,
        None => return Ok(None),
    };

    // Exactly the asset names the release workflow publishes. macOS publishes none, so
    // macOS correctly finds nothing instead of matching a name that cannot exist.
    let target_names: &[&str] = if cfg!(target_os = "windows") {
        &["luna-windows-x86_64.exe"]
    } else if cfg!(target_os = "macos") {
        &[]
    } else {
        &["luna-linux-x86_64"]
    };

    let mut download_url = None;
    let mut expected_digest: Option<String> = None;
    let mut checksum_url: Option<String> = None;
    for target in target_names {
        if let Some(asset) = assets.iter().find(|a| {
            a.get("name")
                .and_then(|n| n.as_str())
                .is_some_and(|name| name == *target)
        }) {
            if let Some(url) = asset.get("browser_download_url").and_then(|u| u.as_str()) {
                download_url = Some(url.to_string());
                // The release API publishes a per-asset SHA-256 `digest`
                // ("sha256:<hex>"); keep it to verify the download below.
                expected_digest = asset
                    .get("digest")
                    .and_then(|digest| digest.as_str())
                    .map(str::to_string);
                // Preferred: the `<asset>.sha256` sidecar the workflow publishes
                // (`<hex>  <name>`), fetched before the binary so a mismatch in the
                // sidecar itself fails fast.
                let sidecar_name = format!("{target}.sha256");
                checksum_url = assets
                    .iter()
                    .find(|a| {
                        a.get("name")
                            .and_then(|n| n.as_str())
                            .is_some_and(|name| name == sidecar_name)
                    })
                    .and_then(|a| a.get("browser_download_url"))
                    .and_then(|u| u.as_str())
                    .map(str::to_string);
                break;
            }
        }
    }

    let Some(download_url) = download_url else {
        return Ok(None);
    };

    if let Some(sidecar_url) = &checksum_url {
        if let Some(text) = download_small_text(&client, sidecar_url).await {
            if let Some(hex) = text.split_whitespace().next() {
                if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    expected_digest = Some(format!("sha256:{hex}"));
                }
            }
        }
    }

    if let Some(p) = progress {
        p.set_stage(Stage::Downloading);
    }

    let mut dl_req = client.get(&download_url).header("User-Agent", USER_AGENT);
    if let Some(tok) = env_github_token() {
        dl_req = dl_req.bearer_auth(tok);
    }
    let mut dl_res = dl_req
        .send()
        .await
        .map_err(|e| format!("could not download release asset: {e}"))?
        .error_for_status()
        .map_err(|e| format!("release asset download failed: {e}"))?;

    let total = dl_res.content_length();
    if total.is_some_and(|size| size > MAX_ARTIFACT_BYTES) {
        return Err(format!(
            "release asset is {total:?} bytes, over the {MAX_ARTIFACT_BYTES}-byte limit; refusing to download it"
        ));
    }
    if let Some(p) = progress {
        p.set_bytes(0, total);
    }
    let mut downloaded: u64 = 0;
    let mut bytes = Vec::with_capacity(total.unwrap_or(0).min(MAX_ARTIFACT_BYTES) as usize);
    while let Some(chunk) = dl_res
        .chunk()
        .await
        .map_err(|e| format!("could not read release asset bytes: {e}"))?
    {
        downloaded += chunk.len() as u64;
        if downloaded > MAX_ARTIFACT_BYTES {
            return Err(format!(
                "release asset exceeded the {MAX_ARTIFACT_BYTES}-byte limit; aborting the download"
            ));
        }
        bytes.extend_from_slice(&chunk);
        if let Some(p) = progress {
            p.set_bytes(downloaded, total);
        }
    }

    verify_sha256_digest(&bytes, expected_digest.as_deref())?;
    Ok(Some(bytes))
}

/// Download the offered release's asset and replace the running binary with it.
///
/// The write is staged beside the target and renamed into place, so a failed download or a full
/// disk leaves the current binary untouched. The running process keeps the old inode and the next
/// launch gets the new one. Every step reports through `progress`, which owns the modal screen.
async fn install(
    status: &UpdateStatus,
    config: &Config,
    progress: Option<&ProgressUi>,
) -> Result<PathBuf, String> {
    if let Some(p) = progress {
        p.set_stage(Stage::Preparing);
        p.set_stage(Stage::Locating);
    }

    let bytes = download_release_asset(config, status, progress)
        .await?
        .ok_or_else(|| {
            format!(
                "release {} has no luna binary asset for this platform",
                status.latest_tag
            )
        })?;

    if let Some(p) = progress {
        p.set_stage(Stage::Extracting);
    }
    let binary = extract_binary(&bytes)?;

    if let Some(p) = progress {
        p.set_stage(Stage::Installing);
    }
    let installed_path = install_binary(&binary)?;
    // Cache the installed release as this version's own check result, so the relaunch
    // after restart compares equal (not newer) and stays silent without a network call.
    let path = cache_path();
    let mut entry = read_cache(&path).unwrap_or_default();
    entry.checked_at = now_secs();
    entry.checked_for = status.latest_version.clone();
    entry.latest_tag = status.latest_tag.clone();
    if entry.skipped.as_deref() == Some(status.latest_tag.as_str()) {
        entry.skipped = None;
    }
    write_cache(&path, &entry);
    Ok(installed_path)
}

/// Forced status for `luna update --force` / `/update` re-runs: fetch the latest release
/// bypassing the cache, the dismissal, and the opt-outs (an explicit command is consent).
/// Equal versions reinstall; a downgrade (dev build ahead of the release) is refused.
async fn forced_status(config: &Config) -> Result<Option<UpdateStatus>, String> {
    match fetch_latest_release(&config.update, None).await {
        FetchOutcome::Latest(info) => {
            let Some(latest) = parse_version(&info.tag) else {
                return Ok(None);
            };
            let Some(current) = parse_version(PACKAGE_VERSION) else {
                return Ok(None);
            };
            if latest < current {
                return Ok(None);
            }
            Ok(Some(UpdateStatus {
                current_version: CURRENT_DISPLAY.to_string(),
                latest_version: info
                    .tag
                    .strip_prefix(['v', 'V'])
                    .unwrap_or(&info.tag)
                    .to_string(),
                latest_tag: info.tag,
                release_notes: info.notes,
                release_url: info.url,
            }))
        }
        _ => Err("Could not fetch latest release info from GitHub.".to_string()),
    }
}

/// Run an update headlessly (e.g. from `/update` slash command).
pub async fn run_update_headless(
    config: &Config,
    force: bool,
) -> Result<Option<(String, String)>, String> {
    let status = if force {
        forced_status(config).await?
    } else {
        check_at_launch(config).await
    };

    let Some(status) = status else {
        return Ok(None);
    };

    let from = status.current_label().to_string();
    let to = status.latest_label();
    install(&status, config, None).await?;
    Ok(Some((from, to)))
}

/// Run update check and install from the command line (`luna update`).
pub async fn run_update_cli(config: &Config, force: bool) -> Result<(), String> {
    println!(
        "{} Checking for updates from {}...",
        "•".cyan(),
        config.update.repo
    );
    let status = if force {
        forced_status(config).await?
    } else {
        check_at_launch(config).await
    };

    let Some(status) = status else {
        println!(
            "{} Luna is already up to date ({}).",
            "✔".green().bold(),
            CURRENT_DISPLAY
        );
        return Ok(());
    };

    println!(
        "{} New version available: {} → {}",
        "•".cyan(),
        status.current_label(),
        status.latest_label().bold()
    );
    let progress = ProgressUi::start(&status);
    let result = install(&status, config, Some(&progress)).await;
    progress.finish();

    match result {
        Ok(path) => {
            println!(
                "{} Successfully updated to {} at {}! Please restart luna.",
                "✔".green().bold(),
                status.latest_label(),
                path.display()
            );
            Ok(())
        }
        Err(err) => {
            eprintln!("{} Update failed: {}", "✖".red().bold(), err);
            Err(err)
        }
    }
}

/// Verify `bytes` against the release API's `sha256:<hex>` digest, when one was published.
///
/// HTTPS already authenticates the origin; the digest additionally
/// guards against a corrupted or swapped asset becoming the installed binary. An absent
/// digest, or one in an unrecognized format, is not an error — older releases publish none.
fn verify_sha256_digest(bytes: &[u8], digest: Option<&str>) -> Result<(), String> {
    let Some(digest) = digest else {
        return Ok(());
    };
    let Some(expected) = digest.trim().strip_prefix("sha256:") else {
        return Ok(());
    };
    let expected = expected.trim();
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(());
    }
    use sha2::Digest;
    let actual: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(format!(
            "downloaded asset failed its SHA-256 check (expected {expected}, got {actual}); refusing to install it"
        ))
    }
}

fn extract_binary(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.starts_with(b"\x7fELF") || bytes.starts_with(b"MZ") {
        return Ok(bytes.to_vec());
    }
    let cursor = std::io::Cursor::new(bytes);
    if let Ok(mut archive) = ZipArchive::new(cursor) {
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|error| format!("could not read artifact entry: {error}"))?;
            let name = entry.name().to_string();
            if name == "luna"
                || name.ends_with("/luna")
                || name == "luna.exe"
                || name.ends_with("/luna.exe")
            {
                if entry.size() > MAX_ARTIFACT_BYTES {
                    return Err(format!(
                        "the luna binary in the artifact is {} bytes, over the {MAX_ARTIFACT_BYTES}-byte limit",
                        entry.size()
                    ));
                }
                let mut out = Vec::new();
                entry
                    .by_ref()
                    .take(MAX_ARTIFACT_BYTES + 1)
                    .read_to_end(&mut out)
                    .map_err(|error| format!("could not read the luna binary: {error}"))?;
                if out.len() as u64 > MAX_ARTIFACT_BYTES {
                    return Err(format!(
                        "the luna binary in the artifact exceeded the {MAX_ARTIFACT_BYTES}-byte limit"
                    ));
                }
                return Ok(out);
            }
        }
    }
    Err("the artifact did not contain a luna binary".to_string())
}

fn install_binary(binary: &[u8]) -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("cannot find the running luna binary: {error}"))?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let name = exe
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "luna".to_string());
    let staging = exe.with_file_name(format!("{name}.new"));

    std::fs::write(&staging, binary)
        .map_err(|error| format!("could not write {}: {error}", staging.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("could not make the new build executable: {error}"))?;
    }
    replace_binary(&exe, &staging)?;
    Ok(exe)
}

#[cfg(unix)]
fn replace_binary(target: &Path, staging: &Path) -> Result<(), String> {
    std::fs::rename(staging, target)
        .map_err(|error| format!("could not replace {}: {error}", target.display()))
}

#[cfg(windows)]
fn replace_binary(target: &Path, staging: &Path) -> Result<(), String> {
    // A running executable cannot be overwritten on Windows, but it can be renamed aside.
    let old = target.with_extension("old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(target, &old)
        .map_err(|error| format!("could not move the old build aside: {error}"))?;
    if let Err(error) = std::fs::rename(staging, target) {
        // Roll back: a failed second rename (antivirus lock, permissions) must not leave
        // the install with no `luna` at all and only the `.old` behind.
        let _ = std::fs::rename(&old, target);
        return Err(format!("could not install the new build: {error}"));
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

// ---------------------------------------------------------------- GitHub and cache

/// Parse a release tag or bare version into `(major, minor, patch)`.
///
/// Accepts `v0.1.36`, `V0.1.36`, and `0.1.36`. Anything else — prerelease suffixes
/// (`0.1.36-rc1`), missing components, non-numeric parts — is rejected so a malformed
/// or pre-release tag can never be offered as a stable update.
pub(crate) fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let tag = tag.trim();
    let bare = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    let mut parts = bare.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// True when `latest_tag` names a release strictly newer than `current`.
pub(crate) fn is_newer_release(current: &str, latest_tag: &str) -> bool {
    match (parse_version(current), parse_version(latest_tag)) {
        (Some(cur), Some(latest)) => latest > cur,
        _ => false,
    }
}

/// What the newest release is, in the terms the check and the cache need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LatestRelease {
    pub(crate) tag: String,
    pub(crate) etag: Option<String>,
    /// The release's published notes (`body`); empty when the release has none.
    pub(crate) notes: String,
    /// The release page (`html_url`); empty when the payload carries none.
    pub(crate) url: String,
}

/// Outcome of asking GitHub for the latest release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FetchOutcome {
    /// A release answered (200).
    Latest(LatestRelease),
    /// 304: the cached response is unchanged; the caller refreshes freshness only.
    NotModified,
    /// Anything else: offline, timeout, rate-limited, malformed. Silent by design.
    Failed,
}

/// Extract the tag from a `/releases/latest` body, when it is a stable release.
///
/// GitHub's `/latest` endpoint already excludes drafts and prereleases, but the
/// flags are checked anyway: a hand-built or future-shaped payload must not slip a
/// prerelease (`v0.2.0-rc1`) or draft into the stable channel. `target_commitish`
/// is deliberately ignored — for `v0.1.33` it is the branch name `main`, which is
/// why the old check rejected the only real release.
#[cfg(test)]
pub(crate) fn parse_latest_release(body: &serde_json::Value) -> Option<String> {
    parse_latest_release_info(body).map(|info| info.tag)
}

/// The full stable-release payload: tag, published notes, and page URL.
///
/// Notes and URL default to empty when absent (an older-shaped payload), so a
/// notes-less release still parses and the popup just omits the expansion.
pub(crate) fn parse_latest_release_info(body: &serde_json::Value) -> Option<LatestRelease> {
    if body.get("prerelease").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }
    if body.get("draft").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }
    let tag = body.get("tag_name")?.as_str()?.trim();
    parse_version(tag)?;
    Some(LatestRelease {
        tag: tag.to_string(),
        etag: None,
        notes: body
            .get("body")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        url: body
            .get("html_url")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

/// Ask GitHub for the latest stable release. Anonymous by design.
///
/// A fresh install has no GitHub token, no `gh` login, and no config file yet, so
/// this request must work unauthenticated: the repository is public and
/// `/releases/latest` answers without credentials. A token from the environment
/// (`GITHUB_TOKEN`/`GH_TOKEN`) is attached when present only to raise the rate
/// limit; its absence is never an error. The 6-hour cache plus `If-None-Match`
/// keep anonymous calls far below GitHub's 60 requests/hour/IP allowance, and any
/// failure (including 403 rate-limiting) is a silent negative cache entry.
async fn fetch_latest_release(
    settings: &config::UpdateSettings,
    if_none_match: Option<&str>,
) -> FetchOutcome {
    let client = match reqwest::Client::builder().timeout(CHECK_TIMEOUT).build() {
        Ok(client) => client,
        Err(_) => return FetchOutcome::Failed,
    };
    let url = format!(
        "https://api.github.com/repos/{}/releases/latest",
        settings.repo
    );
    let mut req = client
        .get(&url)
        .header("Accept", GITHUB_ACCEPT)
        .header("User-Agent", USER_AGENT);
    if let Some(etag) = if_none_match.filter(|etag| !etag.is_empty()) {
        req = req.header("If-None-Match", etag);
    }
    if let Some(token) = env_github_token() {
        req = req.bearer_auth(token);
    }
    let resp = match tokio::time::timeout(CHECK_TIMEOUT, req.send()).await {
        Ok(Ok(resp)) => resp,
        _ => return FetchOutcome::Failed,
    };
    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        return FetchOutcome::NotModified;
    }
    if !resp.status().is_success() {
        return FetchOutcome::Failed;
    }
    let etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let Some(body) = read_json_capped(resp).await else {
        return FetchOutcome::Failed;
    };
    match parse_latest_release_info(&body) {
        Some(mut info) => {
            info.etag = etag;
            FetchOutcome::Latest(info)
        }
        None => FetchOutcome::Failed,
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct CacheEntry {
    /// Unix seconds when GitHub answered. `u64` because a clock before the epoch is not a reason
    /// to fail a launch.
    #[serde(default)]
    pub(crate) checked_at: u64,
    /// The package version that wrote this cache entry; a new binary invalidates it.
    #[serde(default)]
    pub(crate) checked_for: String,
    /// Latest release tag as GitHub reported it, e.g. `v0.1.36`. Empty on a legacy
    /// entry written by the old commit-based check, which is therefore never fresh.
    #[serde(default)]
    pub(crate) latest_tag: String,
    /// A release tag the user asked not to be reminded about again (`/update dismiss`).
    #[serde(default)]
    pub(crate) skipped: Option<String>,
    /// Response validator for the conditional request; a 304 refreshes `checked_at`
    /// without counting against the anonymous rate limit.
    #[serde(default)]
    pub(crate) etag: Option<String>,
    /// The latest release's published notes, cached so a fresh-cache launch can
    /// still fill the popup's expansion without a network round trip.
    #[serde(default)]
    pub(crate) release_notes: String,
    /// The latest release's page URL, cached alongside the notes.
    #[serde(default)]
    pub(crate) release_url: String,
}

pub(crate) fn cache_entry_is_fresh(
    entry: &CacheEntry,
    now: u64,
    ttl: u64,
    current_version: &str,
) -> bool {
    !entry.latest_tag.is_empty()
        && !current_version.is_empty()
        && entry.checked_for == current_version
        && now.saturating_sub(entry.checked_at) < ttl
}

fn cache_path() -> PathBuf {
    config::config_file_path()
        .parent()
        .map(|dir| dir.join(CACHE_FILE))
        .unwrap_or_else(|| PathBuf::from(CACHE_FILE))
}

fn read_cache(path: &Path) -> Option<CacheEntry> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_cache(path: &Path, entry: &CacheEntry) {
    // A fresh device may not have its config directory created yet; the check must
    // still be able to record its result rather than re-asking on every launch.
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    if let Ok(raw) = serde_json::to_string(entry) {
        if let Err(error) = std::fs::write(path, raw) {
            tracing::warn!("could not update the update-check cache: {error}");
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> UpdateStatus {
        UpdateStatus {
            current_version: "0.1.35 (11111111)".to_string(),
            latest_version: "0.1.36".to_string(),
            latest_tag: "v0.1.36".to_string(),
            release_notes: "Fixed the settings popup.".to_string(),
            release_url: "https://github.com/example/luna/releases/tag/v0.1.36".to_string(),
        }
    }

    #[test]
    fn version_tags_parse_and_malformed_ones_do_not() {
        assert_eq!(parse_version("v0.1.36"), Some((0, 1, 36)));
        assert_eq!(parse_version("V1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.1.36"), Some((0, 1, 36)));
        assert_eq!(parse_version("  v0.1.36  "), Some((0, 1, 36)));
        assert_eq!(parse_version("v0.1"), None);
        assert_eq!(parse_version("v0.1.36-rc1"), None);
        assert_eq!(parse_version("v0.1.36.1"), None);
        assert_eq!(parse_version("main"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("v0.1.x"), None);
    }

    #[test]
    fn only_strictly_newer_releases_are_offered() {
        let current = parse_version("0.1.35").expect("current");
        let details = ReleaseDetails::default();
        assert!(status_if_offered("v0.1.36", None, current, details.clone()).is_some());
        assert!(status_if_offered("v0.2.0", None, current, details.clone()).is_some());
        assert!(status_if_offered("v1.0.0", None, current, details.clone()).is_some());
        assert!(status_if_offered("v0.1.35", None, current, details.clone()).is_none());
        assert!(status_if_offered("v0.1.33", None, current, details.clone()).is_none());
        assert!(status_if_offered("v0.1.36-rc1", None, current, details.clone()).is_none());
        assert!(status_if_offered("main", None, current, details.clone()).is_none());
        assert!(status_if_offered("", None, current, details).is_none());
    }

    #[test]
    fn a_dismissed_release_stays_silent_until_a_newer_one_exists() {
        let current = parse_version("0.1.35").expect("current");
        let details = ReleaseDetails::default();
        assert!(status_if_offered("v0.1.36", Some("v0.1.36"), current, details.clone()).is_none());
        assert!(status_if_offered("v0.1.36", Some("0.1.36"), current, details.clone()).is_none());
        assert!(status_if_offered("v0.1.37", Some("v0.1.36"), current, details.clone()).is_some());
        assert!(status_if_offered("v0.1.36", Some("v0.1.35"), current, details).is_some());
    }

    #[test]
    fn prerelease_and_draft_payloads_are_never_stable_releases() {
        let stable = serde_json::json!({
            "tag_name": "v0.1.36",
            "prerelease": false,
            "draft": false,
            "target_commitish": "main"
        });
        assert_eq!(parse_latest_release(&stable), Some("v0.1.36".to_string()));

        let prerelease = serde_json::json!({
            "tag_name": "v0.2.0-rc1",
            "prerelease": true,
            "draft": false
        });
        assert_eq!(parse_latest_release(&prerelease), None);

        let draft = serde_json::json!({
            "tag_name": "v0.1.36",
            "prerelease": false,
            "draft": true
        });
        assert_eq!(parse_latest_release(&draft), None);

        let no_tag = serde_json::json!({ "prerelease": false, "draft": false });
        assert_eq!(parse_latest_release(&no_tag), None);

        let with_notes = serde_json::json!({
            "tag_name": "v0.1.37",
            "prerelease": false,
            "draft": false,
            "body": "## What's changed\n- faster boot",
            "html_url": "https://github.com/example/luna/releases/tag/v0.1.37"
        });
        let info = parse_latest_release_info(&with_notes).expect("stable release info");
        assert_eq!(info.tag, "v0.1.37");
        assert!(info.notes.contains("faster boot"));
        assert!(info.url.ends_with("/v0.1.37"));
        let offered = status_if_offered(
            &info.tag,
            None,
            parse_version("0.1.36").expect("current"),
            ReleaseDetails {
                notes: info.notes.clone(),
                url: info.url.clone(),
            },
        )
        .expect("newer release offered");
        assert_eq!(offered.latest_tag, "v0.1.37");
        assert_eq!(offered.release_notes, info.notes);
        assert_eq!(offered.release_url, info.url);
    }

    #[test]
    fn cache_freshness_is_keyed_to_the_running_version() {
        let legacy = CacheEntry {
            checked_at: 1_000,
            checked_for: "678037df".to_string(),
            latest_tag: String::new(),
            ..Default::default()
        };
        assert!(!cache_entry_is_fresh(&legacy, 1_100, 21_600, "0.1.35"));

        let same_version = CacheEntry {
            checked_at: 1_000,
            checked_for: "0.1.35".to_string(),
            latest_tag: "v0.1.35".to_string(),
            ..Default::default()
        };
        assert!(cache_entry_is_fresh(&same_version, 1_100, 21_600, "0.1.35"));
        assert!(!cache_entry_is_fresh(
            &same_version,
            25_000,
            21_600,
            "0.1.35"
        ));
        assert!(!cache_entry_is_fresh(
            &same_version,
            1_100,
            21_600,
            "0.1.36"
        ));
        assert!(!cache_entry_is_fresh(&same_version, 1_100, 21_600, ""));
    }

    #[test]
    fn is_newer_release_compares_numeric_versions() {
        assert!(is_newer_release("0.1.35", "v0.1.36"));
        assert!(is_newer_release("0.1.35", "v0.2.0"));
        assert!(!is_newer_release("0.1.35", "v0.1.35"));
        assert!(!is_newer_release("0.1.35", "v0.1.33"));
        assert!(!is_newer_release("0.1.35", "main"));
    }

    fn progress(stage: Stage, downloaded: u64, total: Option<u64>) -> ProgressState {
        ProgressState {
            stage,
            downloaded,
            total,
            tick: 7,
        }
    }

    fn plain(frame: &str) -> String {
        dialoguer::console::strip_ansi_codes(frame).into_owned()
    }

    fn rows(frame: &str) -> Vec<usize> {
        frame
            .lines()
            .map(|line| dialoguer::console::strip_ansi_codes(line).chars().count())
            .collect()
    }

    #[test]
    fn the_progress_box_shows_percent_and_bytes_when_the_total_is_known() {
        let header = ProgressHeader::new(&status());
        let frame = render_progress_box(
            &header,
            &progress(Stage::Downloading, 1024 * 1024, Some(4 * 1024 * 1024)),
            76,
        );
        let frame = plain(&frame);

        assert!(frame.contains("25%"), "{frame}");
        assert!(frame.contains("1.0 MB"), "{frame}");
        assert!(frame.contains("4.0 MB"), "{frame}");
        for stage in STAGES {
            assert!(
                frame.contains(stage.label()),
                "missing {}: {frame}",
                stage.label()
            );
        }
    }

    #[test]
    fn the_progress_box_animates_stages_without_a_byte_count() {
        let header = ProgressHeader::new(&status());
        let first = render_progress_box(&header, &progress(Stage::Extracting, 0, None), 76);
        let second = render_progress_box(
            &header,
            &ProgressState {
                tick: 9,
                ..progress(Stage::Extracting, 0, None)
            },
            76,
        );
        assert!(plain(&first).contains("Extracting the binary"));
        assert_ne!(plain(&first), plain(&second), "the indeterminate bar moves");
    }

    #[test]
    fn every_progress_row_has_the_same_width() {
        let header = ProgressHeader::new(&status());
        for width in [20, 32, 44, 76, 120] {
            for state in [
                progress(Stage::Preparing, 0, None),
                progress(Stage::Downloading, 512 * 1024, Some(2 * 1024 * 1024)),
                progress(Stage::Downloading, 999, None),
                progress(Stage::Extracting, 0, None),
                progress(Stage::Done, 0, None),
            ] {
                let widths = rows(&render_progress_box(&header, &state, width));
                assert!(
                    widths.iter().all(|value| *value == widths[0]),
                    "widths at width={width}, stage={:?}: {widths:?}",
                    state.stage
                );
                assert!(widths[0] <= width.clamp(32, 76));
            }
        }
    }

    #[test]
    fn human_bytes_stays_readable() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1024), "1.0 KB");
        assert_eq!(human_bytes(3 * 1024 * 1024), "3.0 MB");
    }
}
