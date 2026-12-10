//! Env-gated startup phase timing.
//!
//! Set `LUNA_STARTUP_TRACE` to a file path (appended to) or `1` (stderr) to get
//! one `+Nms label` line per startup phase. This exists because launch latency
//! regressed silently before: the attended-chat path stacked a synchronous
//! update check, full session/tool/plugin preparation, and TUI state init
//! ahead of the first frame, and nothing measured the seams. It is deliberately
//! independent of `tracing` (no subscriber is installed anymore) so tracing
//! changes can never break or hide it.

use std::io::Write;
use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

/// Stamp the origin every later mark is measured from. Call once, first thing.
pub fn init() {
    let _ = START.set(Instant::now());
}

/// Record that `label` was reached, with milliseconds since [`init`].
pub fn mark(label: &str) {
    let Some(target) = std::env::var_os("LUNA_STARTUP_TRACE") else {
        return;
    };
    let elapsed_ms = START.get().map_or(0, |start| start.elapsed().as_millis());
    let line = format!("[startup +{elapsed_ms}ms] {label}\n");
    if target.is_empty() || target == "1" {
        let _ = write!(std::io::stderr(), "{line}");
    } else {
        let path = std::path::PathBuf::from(target);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = file.write_all(line.as_bytes());
        }
    }
}
