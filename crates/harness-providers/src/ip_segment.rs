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
const IP_DETECT_TIMEOUT_SECS: u64 = 2;
/// Hard per-command timeout for ADB calls so a dead or stale transport can
/// never wedge a recovery cycle or leave the UI stuck at `STAGE_DOWN`.
const ADB_CMD_TIMEOUT: Duration = Duration::from_secs(3);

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
    // Race all echo endpoints concurrently so one slow/blocked endpoint never
    // stalls IP detection for seconds right after mobile data comes back up.
    let mut set = tokio::task::JoinSet::new();
    for url in IP_ECHO_URLS {
        let client = http.clone();
        set.spawn(async move {
            let resp = tokio::time::timeout(
                Duration::from_secs(IP_DETECT_TIMEOUT_SECS),
                client.get(url).send(),
            )
            .await
            .ok()?
            .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let body =
                tokio::time::timeout(Duration::from_secs(IP_DETECT_TIMEOUT_SECS), resp.text())
                    .await
                    .ok()?
                    .ok()?;
            let ip = body.trim().to_string();
            is_plausible_ip(&ip).then_some(ip)
        });
    }
    while let Some(joined) = set.join_next().await {
        if let Ok(Some(ip)) = joined {
            set.abort_all();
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

/// Run one `adb` invocation with a strict timeout and `kill_on_drop(true)` so a
/// dropped cellular/VPN ADB transport can never deadhang Luna.
async fn run_adb_bounded(
    adb: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let mut cmd = tokio::process::Command::new(adb);
    cmd.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // adb runs inside the detached `luna web` daemon (no console); suppress a
    // visible console window on Windows.
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let child = cmd.spawn().map_err(|e| format!("spawn adb: {e}"))?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(format!("adb io error: {e}")),
        Err(_) => Err(format!(
            "adb {:?} timed out after {}ms",
            args,
            timeout.as_millis()
        )),
    }
}

/// True for IPv4 addresses that must NOT be used as the persistent ADB TCP target:
/// RFC 6598 CGNAT (`100.64.0.0/10` — carrier cellular `rmnet0` AND Tailscale, both of
/// which drop or change IP the instant mobile data turns off), loopback, link-local,
/// or unspecified.
fn is_cgnat_or_non_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    let is_cgnat = a == 100 && (b & 0b1100_0000) == 64;
    is_cgnat || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified()
}

/// Extract the IPv4 host from a TCP serial (`ip:port`), if it is an IPv4 literal.
fn serial_host_ipv4(serial: &str) -> Option<std::net::Ipv4Addr> {
    let (host, _) = serial.trim().rsplit_once(':')?;
    host.parse::<std::net::Ipv4Addr>().ok()
}

/// Extract the port from a TCP serial (`ip:port`), defaulting to 5555.
fn serial_port(serial: &str) -> u16 {
    serial
        .trim()
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(5555)
}

/// Whether an ADB serial targets a CGNAT/cellular/VPN IPv4 (which breaks as soon
/// as `svc data disable` tears down `rmnet0` / tunnel interfaces).
pub fn is_cgnat_serial(serial: &str) -> bool {
    serial_host_ipv4(serial).is_some_and(is_cgnat_or_non_lan_ipv4)
}

fn is_cellular_or_tunnel_iface(iface: &str) -> bool {
    let lower = iface.trim_end_matches(':').to_ascii_lowercase();
    [
        "rmnet",
        "ccmni",
        "wwan",
        "pdp",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "ppp",
        "dummy",
        "v4-",
        "lo",
    ]
    .iter()
    .any(|prefix| lower == *prefix || lower.starts_with(prefix))
}

fn is_preferred_local_iface(iface: &str) -> bool {
    let lower = iface.trim_end_matches(':').to_ascii_lowercase();
    ["wlan", "ap", "swlan", "softap", "rndis", "usb", "eth", "br"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// Parse `ip -4 -o addr show scope global` from the phone and return its local
/// non-cellular LAN IPv4 (e.g. hotspot/Wi-Fi `wlan0` / `ap0` / `rndis0`), never
/// returning `rmnet*` cellular CGNAT or VPN `tun*` addresses.
pub fn parse_phone_local_lan_ip(output: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        let _idx = fields.next()?;
        let iface = fields.next()?;
        if is_cellular_or_tunnel_iface(iface) {
            continue;
        }
        let mut ip_token: Option<&str> = None;
        while let Some(tok) = fields.next() {
            if tok == "inet" {
                ip_token = fields.next();
                break;
            }
        }
        let Some(cidr) = ip_token else { continue };
        let ip_str = cidr.split('/').next().unwrap_or(cidr);
        let Ok(ip) = ip_str.parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if is_cgnat_or_non_lan_ipv4(ip) || !ip.is_private() {
            continue;
        }
        if is_preferred_local_iface(iface) {
            return Some(ip.to_string());
        }
        if fallback.is_none() {
            fallback = Some(ip.to_string());
        }
    }
    fallback
}

/// Parse Linux `/proc/net/route` to dynamically discover the host's default
/// gateway IPv4 (e.g. the phone's active hotspot gateway on whatever subnet the
/// phone assigns) with zero hardcoded addresses or subprocesses.
pub fn parse_proc_net_route_gateway(content: &str) -> Option<String> {
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        if cols[1] != "00000000" {
            continue;
        }
        let Ok(raw) = u32::from_str_radix(cols[2], 16) else {
            continue;
        };
        if raw == 0 {
            continue;
        }
        let ip = std::net::Ipv4Addr::from(raw.to_le_bytes());
        if !is_cgnat_or_non_lan_ipv4(ip) && ip.is_private() {
            return Some(ip.to_string());
        }
    }
    None
}

/// Resolve the `adb` binary path from config, `PATH`, and (on Windows) standard
/// Android SDK environment roots so default setups work even when `adb` is not
/// on `PATH`.
#[cfg(any(windows, test))]
fn resolve_adb_bin_from(
    configured: &str,
    path_dirs: &[std::path::PathBuf],
    sdk_candidates: &[std::path::PathBuf],
) -> String {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    for dir in path_dirs {
        for name in ["adb.exe", "adb.cmd", "adb"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    for candidate in sdk_candidates {
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "adb".to_string()
}

pub fn resolve_adb_bin(configured: &str) -> String {
    #[cfg(windows)]
    {
        let path_dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
            .map(|v| std::env::split_paths(&v).collect())
            .unwrap_or_default();
        let mut sdk_candidates = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            sdk_candidates.push(
                std::path::PathBuf::from(local)
                    .join("Android")
                    .join("Sdk")
                    .join("platform-tools")
                    .join("adb.exe"),
            );
        }
        for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
            if let Some(root) = std::env::var_os(var) {
                sdk_candidates.push(
                    std::path::PathBuf::from(root)
                        .join("platform-tools")
                        .join("adb.exe"),
                );
            }
        }
        resolve_adb_bin_from(configured, &path_dirs, &sdk_candidates)
    }
    #[cfg(not(windows))]
    {
        let trimmed = configured.trim();
        if trimmed.is_empty() {
            "adb".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// Parse Windows `route print 0.0.0.0` output and return the active default
/// gateway IPv4 (private non-CGNAT LAN address such as the phone hotspot).
pub fn parse_windows_route_print_gateway(output: &str) -> Option<String> {
    for line in output.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 || cols[0] != "0.0.0.0" || cols[1] != "0.0.0.0" {
            continue;
        }
        let Ok(ip) = cols[2].parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        if !is_cgnat_or_non_lan_ipv4(ip) && ip.is_private() {
            return Some(ip.to_string());
        }
    }
    None
}

fn host_default_gateway_ipv4() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/net/route").ok()?;
        parse_proc_net_route_gateway(&content)
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("route")
            .args(["print", "0.0.0.0"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_windows_route_print_gateway(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

/// Ask an already-reachable device for its cellular-independent local LAN IPv4.
async fn discover_phone_local_lan_ip(adb: &str, serial: &str) -> Option<String> {
    let out = adb_shell_text(adb, serial, "ip -4 -o addr show scope global").await?;
    parse_phone_local_lan_ip(&out)
}

/// List devices adb currently sees (`adb devices`). Empty when adb is missing/fails —
/// the setup flow then falls back to asking for an address manually.
pub async fn list_adb_devices(adb_path: &str) -> Vec<AdbDevice> {
    let adb = resolve_adb_bin(adb_path);
    match run_adb_bounded(&adb, &["devices"], ADB_CMD_TIMEOUT).await {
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
    let out = run_adb_bounded(adb, &["-s", serial, "shell", command], ADB_CMD_TIMEOUT)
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
    let adb = resolve_adb_bin(adb_path);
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
    let adb = resolve_adb_bin(adb_path);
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
    let connect = run_adb_bounded(&adb, &["connect", serial], ADB_CMD_TIMEOUT).await;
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
    let devices = run_adb_bounded(&adb, &["devices"], ADB_CMD_TIMEOUT)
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
    let probe = run_adb_bounded(
        &adb,
        &["-s", serial, "shell", "settings get global mobile_data"],
        ADB_CMD_TIMEOUT,
    )
    .await;
    match probe {
        Ok(out) if out.status.success() => {
            // If the caller passed a cellular/VPN CGNAT address (e.g. 100.x.x.x:5555),
            // dynamically upgrade to the phone's local LAN IP so turning mobile data
            // off cannot sever ADB before `svc data enable` runs.
            let mut chosen_serial = serial.to_string();
            if is_cgnat_serial(&chosen_serial) {
                if let Some(lan_ip) = discover_phone_local_lan_ip(&adb, &chosen_serial).await {
                    let upgraded = format!("{lan_ip}:{}", serial_port(&chosen_serial));
                    if run_adb_bounded(&adb, &["connect", &upgraded], ADB_CMD_TIMEOUT)
                        .await
                        .is_ok()
                        && adb_shell_text(&adb, &upgraded, "settings get global mobile_data")
                            .await
                            .is_some()
                    {
                        tracing::info!(
                            from = %chosen_serial,
                            to = %upgraded,
                            "upgraded CGNAT bypass ADB serial to cellular-independent LAN IP"
                        );
                        chosen_serial = upgraded;
                    }
                }
            }
            let info = adb_inspect_device(adb_path, &chosen_serial).await;
            AdbConnectOutcome {
                connected: true,
                tcp_serial: Some(chosen_serial.clone()),
                manufacturer: info.manufacturer,
                model: info.model,
                mobile_data_on: info.mobile_data_on,
                detail: format!(
                    "connected to {chosen_serial}; mobile_data={}",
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
/// read its cellular-independent local LAN IPv4, and `adb connect` to it — the
/// one-time USB→wireless step of the bypass setup. Never locks onto a CGNAT
/// cellular/VPN IP when a local LAN address is available.
pub async fn adb_enable_tcpip_and_connect(adb_path: &str, port: u16) -> AdbConnectOutcome {
    let adb = resolve_adb_bin(adb_path);
    let devices = list_adb_devices(adb_path).await;
    // 1) Prefer an already-connected local non-CGNAT wireless debugging endpoint.
    if let Some(existing) = devices
        .iter()
        .find(|d| d.tcp && d.state == "device" && !is_cgnat_serial(&d.serial))
    {
        let serial = existing.serial.clone();
        let outcome = adb_connect_and_verify(adb_path, &serial).await;
        if outcome.connected {
            let final_serial = outcome.tcp_serial.clone().unwrap_or(serial);
            return AdbConnectOutcome {
                connected: true,
                tcp_serial: Some(final_serial.clone()),
                manufacturer: outcome.manufacturer.clone(),
                model: outcome.model.clone(),
                mobile_data_on: outcome.mobile_data_on,
                detail: format!(
                    "already connected over wireless debugging on {final_serial} ({})",
                    outcome.detail
                ),
            };
        }
    }
    // 2) If an existing TCP device is on CGNAT, upgrade it to its local LAN IP.
    if let Some(cgnat_dev) = devices
        .iter()
        .find(|d| d.tcp && d.state == "device" && is_cgnat_serial(&d.serial))
    {
        let outcome = adb_connect_and_verify(adb_path, &cgnat_dev.serial).await;
        if outcome.connected {
            let final_serial = outcome
                .tcp_serial
                .clone()
                .unwrap_or_else(|| cgnat_dev.serial.clone());
            return AdbConnectOutcome {
                connected: true,
                tcp_serial: Some(final_serial.clone()),
                manufacturer: outcome.manufacturer.clone(),
                model: outcome.model.clone(),
                mobile_data_on: outcome.mobile_data_on,
                detail: format!(
                    "connected over wireless debugging on {final_serial} ({})",
                    outcome.detail
                ),
            };
        }
    }
    // 3) Try the host's dynamic default gateway (phone hotspot) before demanding USB.
    if let Some(gw) = host_default_gateway_ipv4() {
        let gw_serial = format!("{gw}:{port}");
        let outcome = adb_connect_and_verify(adb_path, &gw_serial).await;
        if outcome.connected {
            let final_serial = outcome.tcp_serial.clone().unwrap_or(gw_serial);
            return AdbConnectOutcome {
                connected: true,
                tcp_serial: Some(final_serial.clone()),
                manufacturer: outcome.manufacturer.clone(),
                model: outcome.model.clone(),
                mobile_data_on: outcome.mobile_data_on,
                detail: format!(
                    "discovered phone on local gateway {final_serial} ({})",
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

    let tcpip = run_adb_bounded(
        &adb,
        &["-s", &usb_serial, "tcpip", &port.to_string()],
        Duration::from_secs(5),
    )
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

    // Read the phone's cellular-independent local LAN IPv4 (`wlan*`, `ap*`, etc.).
    // Never fall back to `ip route get 1.1.1.1`, which returns cellular `rmnet0`
    // CGNAT IPs that vanish the moment mobile data toggles off.
    let mut wifi_ip: Option<String> = None;
    for _ in 0..6 {
        if let Some(ip) = discover_phone_local_lan_ip(&adb, &usb_serial).await {
            wifi_ip = Some(ip);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }
    let Some(ip) = wifi_ip.or_else(host_default_gateway_ipv4) else {
        return AdbConnectOutcome {
            connected: false,
            tcp_serial: None,
            manufacturer: None,
            model: None,
            mobile_data_on: None,
            detail: format!(
                "enabled TCP/IP on {usb_serial} but could not read its local Wi-Fi/hotspot IPv4 — make sure Wi-Fi or hotspot is on, then try again"
            ),
        };
    };

    let tcp_serial = format!("{ip}:{port}");
    let outcome = adb_connect_and_verify(adb_path, &tcp_serial).await;
    if outcome.connected {
        let final_serial = outcome.tcp_serial.clone().unwrap_or(tcp_serial);
        AdbConnectOutcome {
            connected: true,
            tcp_serial: Some(final_serial.clone()),
            manufacturer: outcome.manufacturer.clone(),
            model: outcome.model.clone(),
            mobile_data_on: outcome.mobile_data_on,
            detail: format!(
                "wireless debugging on {usb_serial} → {final_serial} ({})",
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
    let live = toggle.resolve_live_serial().await?;
    adb_shell_text(&toggle.adb_bin(), &live, "settings get global mobile_data")
        .await
        .map(|v| v.trim() == "1")
}

impl AdbDataToggle {
    fn adb_bin(&self) -> String {
        resolve_adb_bin(&self.adb_path)
    }

    async fn adb_shell_for(
        adb: &str,
        serial: &str,
        command: &str,
        timeout: Duration,
    ) -> Result<String, String> {
        let output = run_adb_bounded(adb, &["-s", serial, "shell", command], timeout).await?;
        if !output.status.success() {
            return Err(format!(
                "adb shell {command} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Dynamically resolve the best reachable, cellular-independent ADB serial
    /// (zero hardcoded IPs, zero deadhangs). Upgrades stale/CGNAT serials to the
    /// phone's local LAN IP or host hotspot gateway automatically.
    async fn resolve_live_serial(&self) -> Option<String> {
        let adb = self.adb_bin();
        let dynamic = harness_core::quota_recovery::active_device_serial();
        let configured = if !dynamic.is_empty() {
            dynamic
        } else {
            self.device_serial.trim().to_string()
        };
        let port = serial_port(&configured);

        // 1) Fast path: configured serial is non-CGNAT and immediately answers.
        if !configured.is_empty() && !is_cgnat_serial(&configured) {
            if adb_shell_text(&adb, &configured, "settings get global mobile_data")
                .await
                .is_some()
            {
                return Some(configured);
            }
            if configured.contains(':')
                && run_adb_bounded(&adb, &["connect", &configured], ADB_CMD_TIMEOUT)
                    .await
                    .is_ok()
                && adb_shell_text(&adb, &configured, "settings get global mobile_data")
                    .await
                    .is_some()
            {
                return Some(configured);
            }
        }

        // 2) Scan currently attached ADB devices (preferring non-CGNAT TCP or USB).
        let devices = list_adb_devices(&self.adb_path).await;
        for dev in devices
            .iter()
            .filter(|d| d.state == "device" && (!d.tcp || !is_cgnat_serial(&d.serial)))
        {
            if adb_shell_text(&adb, &dev.serial, "settings get global mobile_data")
                .await
                .is_some()
            {
                harness_core::quota_recovery::set_active_device_serial(&dev.serial);
                return Some(dev.serial.clone());
            }
        }

        // 3) If an online CGNAT device exists (or configured is CGNAT), ask it for
        //    its local LAN IP and connect there so data-off cannot sever ADB.
        let mut cgnat_candidates: Vec<String> = Vec::new();
        if !configured.is_empty() && is_cgnat_serial(&configured) {
            cgnat_candidates.push(configured.clone());
        }
        for dev in devices
            .iter()
            .filter(|d| d.state == "device" && d.tcp && is_cgnat_serial(&d.serial))
        {
            if !cgnat_candidates.contains(&dev.serial) {
                cgnat_candidates.push(dev.serial.clone());
            }
        }
        for cgnat in &cgnat_candidates {
            if let Some(lan_ip) = discover_phone_local_lan_ip(&adb, cgnat).await {
                let upgraded = format!("{lan_ip}:{port}");
                if run_adb_bounded(&adb, &["connect", &upgraded], ADB_CMD_TIMEOUT)
                    .await
                    .is_ok()
                    && adb_shell_text(&adb, &upgraded, "settings get global mobile_data")
                        .await
                        .is_some()
                {
                    tracing::info!(
                        from = %cgnat,
                        to = %upgraded,
                        "auto-healed CGNAT bypass serial to local LAN IP"
                    );
                    harness_core::quota_recovery::set_active_device_serial(&upgraded);
                    return Some(upgraded);
                }
            }
        }

        // 4) Dynamically probe the host's default gateway (phone hotspot subnet).
        if let Some(gw) = host_default_gateway_ipv4() {
            let gw_serial = format!("{gw}:{port}");
            if run_adb_bounded(&adb, &["connect", &gw_serial], ADB_CMD_TIMEOUT)
                .await
                .is_ok()
                && adb_shell_text(&adb, &gw_serial, "settings get global mobile_data")
                    .await
                    .is_some()
            {
                tracing::info!(
                    serial = %gw_serial,
                    "auto-discovered phone ADB on host default gateway"
                );
                harness_core::quota_recovery::set_active_device_serial(&gw_serial);
                return Some(gw_serial);
            }
        }

        // 5) Last resort: if a CGNAT device is currently reachable, return it anyway;
        //    our atomic on-device shell command still re-enables mobile data on the
        //    phone even if the CGNAT ADB link drops during the toggle.
        for cgnat in cgnat_candidates {
            if adb_shell_text(&adb, &cgnat, "settings get global mobile_data")
                .await
                .is_some()
            {
                return Some(cgnat);
            }
        }
        None
    }
}

#[async_trait::async_trait]
impl harness_core::quota_recovery::DataToggle for AdbDataToggle {
    async fn toggle_data(&self, off_ms: u64) -> Result<(), String> {
        let Some(serial) = self.resolve_live_serial().await else {
            tracing::warn!("quota recovery: no reachable adb device found; cannot toggle data");
            return Err("no reachable adb device found; cannot toggle data".to_string());
        };
        let adb = self.adb_bin();
        // Run inside an uncancelable spawned task so even if the caller's stream
        // future is dropped mid-toggle (Esc, redirect, timeout), the phone ALWAYS
        // completes the disable -> sleep -> enable -> verify sequence.
        let handle = tokio::spawn(async move {
            let off_secs = format!("{:.3}", (off_ms as f64 / 1000.0).max(0.1));
            // Single atomic detached command on the phone: even if ADB disconnects
            // the instant data turns off, Android's own `sh` process still finishes
            // `sleep` + `svc data enable` + self-check so data can NEVER stay OFF.
            let atomic_cmd = format!(
                "nohup sh -c 'svc data disable; sleep {off_secs}; svc data enable; sleep 0.3; [ \"$(settings get global mobile_data 2>/dev/null)\" = \"1\" ] || svc data enable' >/dev/null 2>&1 </dev/null &"
            );
            let started_detached = Self::adb_shell_for(&adb, &serial, &atomic_cmd, ADB_CMD_TIMEOUT)
                .await
                .is_ok();
            if started_detached {
                tokio::time::sleep(Duration::from_millis(off_ms.saturating_add(300))).await;
            } else {
                // Fallback for minimal shells without `nohup`: single inline sh call.
                let inline_cmd =
                    format!("sh -c 'svc data disable; sleep {off_secs}; svc data enable'");
                let inline_timeout = Duration::from_millis(off_ms.saturating_add(4000));
                if let Err(error) =
                    Self::adb_shell_for(&adb, &serial, &inline_cmd, inline_timeout).await
                {
                    tracing::warn!("quota recovery: atomic toggle failed on {serial}: {error}");
                    return Err(format!("atomic toggle failed on {serial}: {error}"));
                }
            }

            // Active confirmation: verify `mobile_data == 1` and force `svc data enable`
            // if the setting still reads `0` (bounded, never deadhangs).
            for attempt in 0..3 {
                match adb_shell_text(&adb, &serial, "settings get global mobile_data").await {
                    Some(v) if v.trim() == "1" => return Ok(()),
                    _ => {
                        let _ =
                            Self::adb_shell_for(&adb, &serial, "svc data enable", ADB_CMD_TIMEOUT)
                                .await;
                        if attempt < 2 {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                        }
                    }
                }
            }
            Ok(())
        });
        match handle.await {
            Ok(result) => result,
            Err(error) => Err(format!("quota recovery toggle task failed: {error}")),
        }
    }

    async fn detect_ip(&self) -> Option<String> {
        refresh_public_ip(&self.http).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_phone_local_lan_ip_rejects_rmnet_and_cgnat_picks_wlan() {
        let sample = "\
1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever
7: rmnet0    inet 100.77.230.32/32 scope global rmnet0\\       valid_lft forever preferred_lft forever
12: tun0    inet 100.99.12.4/32 scope global tun0\\       valid_lft forever preferred_lft forever
33: wlan0    inet 192.168.43.1/24 brd 192.168.43.255 scope global wlan0\\       valid_lft forever preferred_lft forever
";
        assert_eq!(
            parse_phone_local_lan_ip(sample).as_deref(),
            Some("192.168.43.1")
        );
    }

    #[test]
    fn parse_phone_local_lan_ip_handles_ap_and_usb_tether_interfaces() {
        let sample = "\
7: rmnet_data0    inet 100.64.10.5/32 scope global rmnet_data0
19: ap0    inet 192.168.137.1/24 brd 192.168.137.255 scope global ap0
";
        assert_eq!(
            parse_phone_local_lan_ip(sample).as_deref(),
            Some("192.168.137.1")
        );
    }

    #[test]
    fn is_cgnat_serial_flags_carrier_and_tailscale_allows_private_lan() {
        assert!(is_cgnat_serial("100.77.160.24:5555"));
        assert!(is_cgnat_serial("100.64.0.1:5555"));
        assert!(is_cgnat_serial("100.127.255.254:5555"));
        assert!(!is_cgnat_serial("192.168.43.1:5555"));
        assert!(!is_cgnat_serial("10.0.0.2:5555"));
        assert!(!is_cgnat_serial("172.20.10.1:5555"));
        assert!(!is_cgnat_serial("ABC123USB"));
    }

    #[test]
    fn parse_proc_net_route_gateway_decodes_default_route() {
        // 192.168.43.1 in little-endian hex: 01 2B A8 C0 -> 012BA8C0
        let sample = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
wlan0\t00000000\t012BA8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
wlan0\t002BA8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
";
        assert_eq!(
            parse_proc_net_route_gateway(sample).as_deref(),
            Some("192.168.43.1")
        );
    }

    #[test]
    fn parse_windows_route_print_gateway_decodes_default_route() {
        let sample = "\
IPv4 Route Table
===========================================================================
Active Routes:
Network Destination        Netmask          Gateway       Interface  Metric
          0.0.0.0          0.0.0.0     192.168.43.1   192.168.43.106     55
        127.0.0.0        255.0.0.0         On-link         127.0.0.1    331
===========================================================================
";
        assert_eq!(
            parse_windows_route_print_gateway(sample).as_deref(),
            Some("192.168.43.1")
        );
        // Reject CGNAT gateways.
        let cgnat = "          0.0.0.0          0.0.0.0     100.64.0.1   100.64.0.2     55\n";
        assert_eq!(parse_windows_route_print_gateway(cgnat), None);
    }

    #[test]
    fn resolve_adb_bin_prefers_config_then_path_then_sdk() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path_dir = tmp.path().join("path");
        let sdk_dir = tmp.path().join("sdk");
        std::fs::create_dir_all(&path_dir).expect("mkdir path");
        std::fs::create_dir_all(&sdk_dir).expect("mkdir sdk");
        let sdk_adb = sdk_dir.join("adb.exe");
        std::fs::write(&sdk_adb, b"").expect("touch sdk adb");

        // Explicit config wins even when SDK exists.
        assert_eq!(
            resolve_adb_bin_from(
                "/custom/adb",
                std::slice::from_ref(&path_dir),
                std::slice::from_ref(&sdk_adb)
            ),
            "/custom/adb"
        );
        // Missing from PATH falls back to SDK candidate.
        assert_eq!(
            resolve_adb_bin_from(
                "",
                std::slice::from_ref(&path_dir),
                std::slice::from_ref(&sdk_adb)
            ),
            sdk_adb.to_string_lossy()
        );
        // Present in PATH wins over SDK candidate.
        let path_adb = path_dir.join("adb.exe");
        std::fs::write(&path_adb, b"").expect("touch path adb");
        assert_eq!(
            resolve_adb_bin_from("", &[path_dir], &[sdk_adb]),
            path_adb.to_string_lossy()
        );
        // Nothing found falls back to bare "adb".
        assert_eq!(resolve_adb_bin_from("", &[], &[]), "adb");
    }
}
