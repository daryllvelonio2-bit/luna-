//! Per-IP accounting for the Zen free route: how many requests were sent, tokens spent,
//! and whether the free limit was hit, for each public IP (segment) Luna has used.
//!
//! Zen meters the anonymous free tier per network, so "how much did I use before the
//! limit" only makes sense per IP: toggling mobile data mints a fresh IP and a fresh
//! bucket, and the old IP's count must stay frozen as its own history line. This module
//! detects the current public IP (cached, refreshed on failure), keys segments by a
//! sha256 of the address (the raw address is never persisted by the ledger — a hash is
//! enough to group rows, and keeps a home IP out of a usage file that gets shared), and
//! exposes the small store trait the client records through.
//!
//! Counting happens at the provider client, once per *attempt*: a Luna turn with a tool
//! loop fires many requests, and Zen meters requests, not turns. Turn/token totals come
//! from the turn ledger at report time; this store owns the attempt outcomes (sent,
//! succeeded, quota-hit, other failure) that the ledger never sees. The store trait and
//! outcome type live in `harness_core::usage` (the ledger owns the table); this module
//! re-exports them so client code reads `crate::ip_segment::…` uniformly.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

pub use harness_core::usage::{IpAttemptOutcome, IpSegmentStore};

/// The segment key for a public IP: sha256 hex. Grouping only — never reversed.
pub fn segment_key(ip: &str) -> String {
    format!("{:x}", Sha256::digest(ip.trim().as_bytes()))
}

/// Whether an error is Zen's free-limit rejection — the same body shape the client
/// already special-cases. Duplicated here as text matching because the client's helper
/// is private; both matchers key on the stable `FreeUsageLimitError` type name.
pub fn is_quota_hit_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("freeusagelimiterror") || lower.contains("free usage limit")
}

const IP_ECHO_URLS: [&str; 3] = [
    "https://api.ipify.org",
    "https://icanhazip.com",
    "https://checkip.amazonaws.com",
];

const IP_CACHE_TTL: Duration = Duration::from_secs(300);
const IP_DETECT_TIMEOUT_SECS: u64 = 3;

struct CachedIp {
    ip: String,
    detected_at: Instant,
}

static CACHED_IP: OnceLock<Mutex<Option<CachedIp>>> = OnceLock::new();

fn cache() -> &'static Mutex<Option<CachedIp>> {
    CACHED_IP.get_or_init(|| Mutex::new(None))
}

/// The current detected public IP, from the cache when fresh. `None` only before the
/// first successful detection.
pub fn cached_public_ip() -> Option<String> {
    let guard = cache().lock().ok()?;
    let entry = guard.as_ref()?;
    (entry.detected_at.elapsed() < IP_CACHE_TTL).then(|| entry.ip.clone())
}

/// Detect the current public IP: cached value when fresh, otherwise one short lookup
/// (tried endpoints in order, each time-boxed so a dead network cannot stall a turn).
/// On lookup failure the last known address is kept if there is one — grouping by a
/// slightly stale IP beats losing the segment boundary entirely — and `None` is returned
/// only when nothing was ever detected. Force a fresh lookup after a suspected network
/// change with [`refresh_public_ip`].
pub async fn detect_public_ip(http: &reqwest::Client) -> Option<String> {
    if let Some(ip) = cached_public_ip() {
        return Some(ip);
    }
    lookup_public_ip(http).await.or_else(cached_public_ip_stale)
}

fn cached_public_ip_stale() -> Option<String> {
    cache()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|e| e.ip.clone()))
}

/// Drop the cached address and detect again now (the post-data-toggle path: the client
/// calls this after a failure, so the very next attempt lands in the new segment).
pub async fn refresh_public_ip(http: &reqwest::Client) -> Option<String> {
    if let Ok(mut guard) = cache().lock() {
        *guard = None;
    }
    lookup_public_ip(http).await.or_else(cached_public_ip_stale)
}

async fn lookup_public_ip(http: &reqwest::Client) -> Option<String> {
    for url in IP_ECHO_URLS {
        let attempt = tokio::time::timeout(
            Duration::from_secs(IP_DETECT_TIMEOUT_SECS),
            http.get(url).send(),
        )
        .await;
        let Ok(Ok(resp)) = attempt else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(body) = resp.text().await else {
            continue;
        };
        let ip = body.trim().to_string();
        if is_plausible_ip(&ip) {
            if let Ok(mut guard) = cache().lock() {
                *guard = Some(CachedIp {
                    ip: ip.clone(),
                    detected_at: Instant::now(),
                });
            }
            tracing::debug!(ip = %ip, "public IP segment detected");
            return Some(ip);
        }
    }
    None
}

/// A bare IPv4/IPv6 literal, nothing else (echo services sometimes return prose on error).
fn is_plausible_ip(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 45
        && !text.contains(char::is_whitespace)
        && text.parse::<std::net::IpAddr>().is_ok()
}

/// The segment key for the current public IP, detecting it first when needed.
pub async fn current_segment_key(http: &reqwest::Client) -> Option<String> {
    detect_public_ip(http).await.map(|ip| segment_key(&ip))
}

/// The adb-backed [`DataToggle`](harness_core::quota_recovery::DataToggle) for the
/// free-limit recovery: `svc data disable`, wait, `svc data enable`, settle, re-detect
/// the public IP. This is the same mechanism as the user's toggle scripts
/// (`adb -s <serial> shell svc data …`), driven from inside Luna instead of Python.
pub struct AdbDataToggle {
    pub adb_path: String,
    pub device_serial: String,
    pub http: reqwest::Client,
}

/// One attached device from `adb devices`, ready to pick in the bypass setup flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    /// Serial as adb reports it (e.g. `192.168.43.1:5555` or a USB serial).
    pub serial: String,
    /// adb state column (`device`, `unauthorized`, `offline`, …).
    pub state: String,
    /// Whether this serial is an IP:port (connectable over TCP) rather than USB.
    pub tcp: bool,
}

/// Parse `adb devices` output into attached devices. Pure (tested against canned
/// output); the serial is the first whitespace-separated token of each non-header line.
pub fn parse_adb_devices(output: &str) -> Vec<AdbDevice> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?;
            if serial == "List" || serial.is_empty() {
                return None;
            }
            let state = fields.next().unwrap_or("").to_string();
            let tcp = serial.contains(':');
            Some(AdbDevice {
                serial: serial.to_string(),
                state,
                tcp,
            })
        })
        .collect()
}

/// List devices adb currently sees (`adb devices`). Empty when adb is missing/fails —
/// the setup flow then falls back to asking for an address manually.
pub async fn list_adb_devices(adb_path: &str) -> Vec<AdbDevice> {
    let adb = if adb_path.trim().is_empty() {
        "adb".to_string()
    } else {
        adb_path.to_string()
    };
    match tokio::process::Command::new(&adb)
        .arg("devices")
        .output()
        .await
    {
        Ok(out) => parse_adb_devices(&String::from_utf8_lossy(&out.stdout)),
        Err(_) => Vec::new(),
    }
}

/// Read-only details of one device, for the setup confirmation popup: enough for
/// the user to verify Luna found the phone they mean before arming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDeviceInfo {
    pub serial: String,
    /// adb state column (`device`, `unauthorized`, …), or `unknown` when adb
    /// does not currently list the serial.
    pub state: String,
    /// Whether the serial is an `IP:port` TCP endpoint.
    pub tcp: bool,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub mobile_data_on: Option<bool>,
}

async fn adb_shell_text(adb: &str, serial: &str, command: &str) -> Option<String> {
    let out = tokio::process::Command::new(adb)
        .args(["-s", serial, "shell", command])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() || text == "null" {
        None
    } else {
        Some(text)
    }
}

/// Inspect one device over adb (getprop manufacturer/model + mobile-data state).
/// Purely read-only; every field is `None`/`unknown` when adb cannot reach it.
pub async fn adb_inspect_device(adb_path: &str, serial: &str) -> AdbDeviceInfo {
    let adb = if adb_path.trim().is_empty() {
        "adb".to_string()
    } else {
        adb_path.to_string()
    };
    let serial = serial.trim().to_string();
    let listed = list_adb_devices(adb_path)
        .await
        .into_iter()
        .find(|d| d.serial == serial);
    let (state, tcp) = match &listed {
        Some(d) => (d.state.clone(), d.tcp),
        None => ("unknown".to_string(), serial.contains(':')),
    };
    let manufacturer = adb_shell_text(&adb, &serial, "getprop ro.product.manufacturer").await;
    let model = adb_shell_text(&adb, &serial, "getprop ro.product.model").await;
    let mobile_data_on = adb_shell_text(&adb, &serial, "settings get global mobile_data")
        .await
        .map(|v| v.trim() == "1");
    AdbDeviceInfo {
        serial,
        state,
        tcp,
        manufacturer,
        model,
        mobile_data_on,
    }
}

/// Outcome of one `adb connect` attempt for the bypass setup flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbConnectOutcome {
    pub connected: bool,
    pub detail: String,
    /// The `IP:port` serial that connected, when it did (setup persists this).
    pub tcp_serial: Option<String>,
    /// Device manufacturer (`ro.product.manufacturer`) when readable — shown in
    /// the setup confirmation popup so the user verifies the detected phone.
    pub manufacturer: Option<String>,
    /// Device model (`ro.product.model`) when readable.
    pub model: Option<String>,
    /// Mobile-data state at verify time, when readable.
    pub mobile_data_on: Option<bool>,
}

/// Connect to a device over TCP (`adb connect <serial>`), then verify it answers
/// (`adb devices` contains it) and its mobile data state is readable. Free functions
/// (not on [`AdbDataToggle`]) so the daemon setup route needs no toggle instance.
pub async fn adb_connect_and_verify(adb_path: &str, serial: &str) -> AdbConnectOutcome {
    let adb = if adb_path.trim().is_empty() {
        "adb".to_string()
    } else {
        adb_path.to_string()
    };
    let serial = serial.trim();
    if serial.is_empty() {
        return AdbConnectOutcome {
            connected: false,
            detail: "no device address given".to_string(),
            tcp_serial: None,
            manufacturer: None,
            model: None,
            mobile_data_on: None,
        };
    }
    let connect = tokio::process::Command::new(&adb)
        .args(["connect", serial])
        .output()
        .await;
    let connect_out = match connect {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        Err(e) => {
            return AdbConnectOutcome {
                connected: false,
                detail: format!("could not run adb: {e}"),
                tcp_serial: None,
                manufacturer: None,
                model: None,
                mobile_data_on: None,
            }
        }
    };
    let devices = tokio::process::Command::new(&adb)
        .args(["devices"])
        .output()
        .await
        .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
        .unwrap_or_default();
    if !devices.lines().any(|l| l.starts_with(serial)) {
        return AdbConnectOutcome {
            connected: false,
            detail: format!("{serial} did not appear in `adb devices` ({connect_out})"),
            tcp_serial: None,
            manufacturer: None,
            model: None,
            mobile_data_on: None,
        };
    }
    // One read-only probe proves the shell path the toggle will use.
    let probe = tokio::process::Command::new(&adb)
        .args(["-s", serial, "shell", "settings get global mobile_data"])
        .output()
        .await;
    match probe {
        Ok(out) if out.status.success() => {
            let info = adb_inspect_device(adb_path, serial).await;
            AdbConnectOutcome {
                connected: true,
                tcp_serial: Some(serial.to_string()),
                manufacturer: info.manufacturer,
                model: info.model,
                mobile_data_on: info.mobile_data_on,
                detail: format!(
                    "connected to {serial}; mobile_data={}",
                    String::from_utf8_lossy(&out.stdout).trim()
                ),
            }
        }
        Ok(out) => AdbConnectOutcome {
            connected: false,
            tcp_serial: None,
            manufacturer: None,
            model: None,
            mobile_data_on: None,
            detail: format!(
                "{serial} listed but shell probe failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        },
        Err(e) => AdbConnectOutcome {
            connected: false,
            tcp_serial: None,
            manufacturer: None,
            model: None,
            mobile_data_on: None,
            detail: format!("shell probe failed: {e}"),
        },
    }
}

/// Switch the first USB-attached device to TCP/IP mode (`adb -s <usb> tcpip 5555`),
/// read its Wi-Fi address, and `adb connect` to it — the one-time USB→wireless step
/// of the bypass setup, so the user never enables Wireless debugging by hand.
/// Returns the TCP serial on success.
pub async fn adb_enable_tcpip_and_connect(adb_path: &str, port: u16) -> AdbConnectOutcome {
    let adb = if adb_path.trim().is_empty() {
        "adb".to_string()
    } else {
        adb_path.to_string()
    };
    let devices = list_adb_devices(adb_path).await;
    // Already connected over wireless debugging (IP:port, state `device`): verify
    // that endpoint directly instead of demanding a USB cable — Done must work
    // when the phone is already on Wi-Fi ADB.
    if let Some(existing) = devices.iter().find(|d| d.tcp && d.state == "device") {
        let serial = existing.serial.clone();
        let outcome = adb_connect_and_verify(adb_path, &serial).await;
        if outcome.connected {
            return AdbConnectOutcome {
                connected: true,
                tcp_serial: Some(serial.clone()),
                manufacturer: outcome.manufacturer.clone(),
                model: outcome.model.clone(),
                mobile_data_on: outcome.mobile_data_on,
                detail: format!(
                    "already connected over wireless debugging on {serial} ({})",
                    outcome.detail
                ),
            };
        }
    }
    let Some(usb) = devices
        .iter()
        .find(|d| !d.tcp && d.state == "device")
        .or_else(|| devices.first())
    else {
        return AdbConnectOutcome {
            connected: false,
            detail: "no device found by `adb devices` — connect the phone by USB data cable, allow USB debugging, then press Done again".to_string(),
            tcp_serial: None,
            manufacturer: None,
            model: None,
            mobile_data_on: None,
        };
    };
    let usb_serial = usb.serial.clone();

    let tcpip = tokio::process::Command::new(&adb)
        .args(["-s", &usb_serial, "tcpip", &port.to_string()])
        .output()
        .await;
    match &tcpip {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            return AdbConnectOutcome {
                connected: false,
                tcp_serial: None,
                manufacturer: None,
                model: None,
                mobile_data_on: None,
                detail: format!(
                    "`adb tcpip {port}` on {usb_serial} failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            }
        }
        Err(e) => {
            return AdbConnectOutcome {
                connected: false,
                tcp_serial: None,
                manufacturer: None,
                model: None,
                mobile_data_on: None,
                detail: format!("could not run adb tcpip: {e}"),
            }
        }
    }

    // The device's Wi-Fi IPv4 (`ip route get 1.1.1.1` → `src <ip>`), with a wlan0
    // address read as fallback. Bounded retries: the interface may need a moment.
    let mut wifi_ip: Option<String> = None;
    for _ in 0..6 {
        let probe = tokio::process::Command::new(&adb)
            .args([
                "-s",
                &usb_serial,
                "shell",
                "ip route get 1.1.1.1 2>/dev/null | grep -o 'src [0-9.]*' | cut -d' ' -f2",
            ])
            .output()
            .await;
        if let Ok(out) = probe {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if is_plausible_ip(&text) {
                wifi_ip = Some(text);
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let Some(ip) = wifi_ip else {
        return AdbConnectOutcome {
            connected: false,
            tcp_serial: None,
            manufacturer: None,
            model: None,
            mobile_data_on: None,
            detail: format!(
                "enabled TCP/IP on {usb_serial} but could not read its Wi-Fi address — make sure the phone is on Wi-Fi, then try again"
            ),
        };
    };

    let tcp_serial = format!("{ip}:{port}");
    let outcome = adb_connect_and_verify(adb_path, &tcp_serial).await;
    if outcome.connected {
        AdbConnectOutcome {
            connected: true,
            tcp_serial: Some(tcp_serial.clone()),
            manufacturer: outcome.manufacturer.clone(),
            model: outcome.model.clone(),
            mobile_data_on: outcome.mobile_data_on,
            detail: format!(
                "wireless debugging on {usb_serial} → {tcp_serial} ({})",
                outcome.detail
            ),
        }
    } else {
        AdbConnectOutcome {
            connected: false,
            tcp_serial: None,
            manufacturer: None,
            model: None,
            mobile_data_on: None,
            detail: format!(
                "enabled TCP/IP on {usb_serial} but connecting to {tcp_serial} failed: {}",
                outcome.detail
            ),
        }
    }
}

/// Whether mobile data is currently on, read from the device (`settings get global
/// mobile_data` == "1"). `None` when it cannot be read.
pub async fn adb_mobile_data_on(adb_path: &str, serial: &str) -> Option<bool> {
    let toggle = AdbDataToggle {
        adb_path: adb_path.to_string(),
        device_serial: serial.to_string(),
        http: reqwest::Client::new(),
    };
    toggle
        .adb_shell("settings get global mobile_data")
        .await
        .ok()
        .map(|v| v.trim() == "1")
}

impl AdbDataToggle {
    async fn adb_shell(&self, command: &str) -> Result<String, String> {
        let adb = if self.adb_path.trim().is_empty() {
            "adb".to_string()
        } else {
            self.adb_path.clone()
        };
        let output = tokio::process::Command::new(&adb)
            .args(["-s", &self.device_serial, "shell", command])
            .output()
            .await
            .map_err(|e| format!("run adb: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "adb shell {command} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

#[async_trait::async_trait]
impl harness_core::quota_recovery::DataToggle for AdbDataToggle {
    async fn toggle_data(&self, off_ms: u64) {
        // No settle sleep after re-enabling: the caller polls `detect_ip` and retries
        // the instant the lease changes, so any fixed settle here would only add lag.
        if self.device_serial.trim().is_empty() {
            tracing::warn!("quota recovery: no device serial configured; cannot toggle data");
            return;
        }
        if let Err(error) = self.adb_shell("svc data disable").await {
            tracing::warn!("quota recovery: {error}");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(off_ms)).await;
        if let Err(error) = self.adb_shell("svc data enable").await {
            tracing::warn!("quota recovery: {error}");
        }
    }

    async fn detect_ip(&self) -> Option<String> {
        refresh_public_ip(&self.http).await
    }
}
