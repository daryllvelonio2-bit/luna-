use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

/// A writer over a shared boxed sink: the fmt layer asks its make-writer for a fresh handle
/// per event, and every handle must land in the same underlying file/stdout.
struct SharedWriter(Arc<Mutex<Box<dyn Write + Send>>>);

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.flush()
    }
}

/// Initialize tracing. `env_filter` is the resolved `telemetry.level` config value (a
/// `tracing_subscriber::EnvFilter` directive string); `RUST_LOG` still wins when it is set,
/// because that is the ecosystem-wide env layer.
///
/// When `log_file` is provided (e.g. in interactive chat mode), tracing events are written
/// to the file instead of stdout/stderr so that log lines never interleave with or corrupt
/// the terminal UI. A log file that cannot be opened falls back to a sink, as before.
pub fn init_telemetry(json_format: bool, env_filter: &str, log_file: Option<&Path>) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(env_filter));

    let writer: Box<dyn Write + Send> = match log_file {
        Some(path) => {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                Ok(file) => Box::new(file),
                Err(_) => Box::new(std::io::sink()),
            }
        }
        None => Box::new(std::io::stdout()),
    };
    let shared = Arc::new(Mutex::new(writer));
    let make_writer = move || SharedWriter(shared.clone());

    if json_format {
        tracing_subscriber::registry()
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_writer(make_writer),
            )
            .try_init()
            .ok();
    } else {
        tracing_subscriber::registry()
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .compact()
                    .with_writer(make_writer),
            )
            .try_init()
            .ok();
    }
}
