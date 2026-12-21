//! Choosing the platform adapter.

use std::sync::Arc;

use harness_desktop::adapter::DesktopAdapter;
use harness_desktop::DesktopEngine;

/// The desktop engine for this platform.
pub fn engine() -> Arc<DesktopEngine> {
    Arc::new(DesktopEngine::new(adapter()))
}

/// The adapter for the platform this build runs on.
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
fn adapter() -> Arc<dyn DesktopAdapter> {
    Arc::new(harness_desktop_linux::LinuxDesktopAdapter::new())
}

/// The Shiina aarch64/Alpine/musl sandbox has no AT-SPI accessibility bus or
/// session D-Bus, so desktop observation/control is honestly unavailable there
/// instead of failing obscurely at runtime.
#[cfg(all(target_os = "linux", target_env = "musl"))]
fn adapter() -> Arc<dyn DesktopAdapter> {
    Arc::new(harness_desktop::adapter::UnsupportedAdapter::new(
        "linux-musl (Shiina sandbox: no AT-SPI/D-Bus session bus)",
    ))
}

/// The adapter for a platform with no implementation yet.
#[cfg(not(target_os = "linux"))]
fn adapter() -> Arc<dyn DesktopAdapter> {
    Arc::new(harness_desktop::adapter::UnsupportedAdapter::new(
        std::env::consts::OS,
    ))
}
