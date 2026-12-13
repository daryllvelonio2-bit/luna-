//! The `/pair` slash command: mint a one-time pairing code from the local
//! mobile connector and render it as a terminal QR code.
//!
//! The connector is the LAN bridge in the separate `luna-mobile` project; it
//! stays the only holder of device tokens. The same connector is also built
//! into this binary as `luna mobile-connector serve`, so when nothing is
//! listening yet `/pair` starts it automatically (detached, like `luna web`)
//! instead of failing — typing `/pair` in a normal chat just works, with no
//! manually started web server or connector. An already-running connector
//! (built-in or standalone, same wire protocol and device store) is reused.
//! Luna asks it for a code over loopback (operator access), encodes
//! `{base, code}` in the QR, and the phone app scans it, redeems the code
//! once, and saves the resulting device token — so pairing happens once,
//! not on every launch.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use colored::Colorize;
use serde::Deserialize;

use crate::commands::chat::ui::ChatUi;

/// Default connector address on this machine (the connector's own default port).
const DEFAULT_CONNECTOR_PORT: u16 = 3081;
/// Env override for where to mint codes (the connector's loopback address).
const CONNECTOR_URL_ENV: &str = "LUNA_CONNECTOR_URL";
/// Env override for the connector operator token, when the connector is not
/// reachable over loopback.
const OPERATOR_TOKEN_ENV: &str = "CONNECTOR_OPERATOR_TOKEN";
/// How long to wait for the connector to answer a mint request.
const MINT_TIMEOUT: Duration = Duration::from_secs(10);
/// Budget for an auto-started connector to bind its port. The built-in
/// connector may first spawn a detached `luna web` upstream, which is the
/// slow path, mirroring `luna web`'s own startup budget plus slack.
const CONNECTOR_START_TIMEOUT: Duration = Duration::from_secs(30);
/// Ready-file poll cadence while an auto-started connector comes up.
const CONNECTOR_READY_POLL_MS: u64 = 100;

#[derive(Debug, Deserialize)]
struct PairingCreated {
    code: String,
    #[serde(default)]
    expires_in_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ReadyPayload {
    ok: bool,
}

/// Whether a mint error means "nothing is listening" (worth auto-starting
/// the built-in connector) as opposed to "something answered and refused"
/// (starting another connector on the port would just fail to bind).
fn is_unreachable_error(error: &str) -> bool {
    error.starts_with("request to ")
}

fn connector_log_path() -> PathBuf {
    match std::env::var("HOME") {
        Ok(home) if !home.trim().is_empty() => PathBuf::from(home)
            .join(".luna")
            .join("mobile-connector.log"),
        _ => std::env::temp_dir().join("luna-mobile-connector.log"),
    }
}

fn log_tail(path: &std::path::Path, max_lines: usize) -> String {
    std::fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .rev()
                .take(max_lines)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Start the built-in connector (`luna mobile-connector serve`) detached on
/// the mint port and wait for its ready file. Only for loopback mint
/// addresses: a remote connector named explicitly is the operator's to run.
async fn ensure_connector_started(mint: &str) -> Result<(), String> {
    if !crate::commands::mobile_connector::is_loopback_base(mint) {
        return Err(format!(
            "connector address {mint} is not on this machine, so Luna cannot start it"
        ));
    }
    let port = port_of(mint);
    let ready_path = std::env::temp_dir().join(format!(
        "luna-mobile-connector-ready-{}.json",
        uuid::Uuid::new_v4().simple()
    ));
    let _ = std::fs::remove_file(&ready_path);
    let log_path = connector_log_path();
    let mut child =
        crate::commands::mobile_connector::spawn_detached_connector(port, &ready_path, &log_path)?;

    let deadline = Instant::now() + CONNECTOR_START_TIMEOUT;
    loop {
        if let Ok(raw) = std::fs::read_to_string(&ready_path) {
            if let Ok(ready) = serde_json::from_str::<ReadyPayload>(&raw) {
                let _ = std::fs::remove_file(&ready_path);
                if ready.ok {
                    return Ok(());
                }
                return Err(format!(
                    "built-in connector reported not-ready (log {})",
                    log_path.display()
                ));
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(&ready_path);
            let tail = log_tail(&log_path, 6);
            return Err(format!(
                "built-in connector exited early ({status}){}\n{}",
                if tail.trim().is_empty() {
                    String::new()
                } else {
                    format!(":\n{tail}")
                },
                log_path.display()
            ));
        }
        if Instant::now() >= deadline {
            let _ = std::fs::remove_file(&ready_path);
            return Err(format!(
                "timed out starting the built-in connector (log {})",
                log_path.display()
            ));
        }
        tokio::time::sleep(Duration::from_millis(CONNECTOR_READY_POLL_MS)).await;
    }
}

/// The QR payload the phone app parses after scanning: same shape the
/// connector's `pair-code` subcommand has always emitted.
fn pair_payload(base: &str, code: &str) -> String {
    serde_json::json!({
        "type": "luna-mobile-pair",
        "v": 1,
        "base": base,
        "code": code,
    })
    .to_string()
}

/// The port a connector base URL listens on.
fn port_of(base: &str) -> u16 {
    url::Url::parse(base)
        .ok()
        .and_then(|url| url.port())
        .unwrap_or(DEFAULT_CONNECTOR_PORT)
}

/// Where codes are minted: an explicit `/pair <base>` argument wins, then the
/// env override, then the connector's loopback default. Minting always goes to
/// this address; the QR encodes the address the *phone* should dial, which is
/// the explicit argument when given (the operator knows what works for their
/// phone, e.g. an adb-reverse loopback) and this machine's LAN address
/// otherwise.
fn mint_base(explicit: Option<&str>) -> String {
    if let Some(base) = explicit {
        return base.trim_end_matches('/').to_string();
    }
    std::env::var(CONNECTOR_URL_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.trim_end_matches('/').to_string())
        .unwrap_or_else(|| format!("http://127.0.0.1:{DEFAULT_CONNECTOR_PORT}"))
}

fn qr_base(explicit: Option<&str>, mint: &str) -> String {
    if let Some(base) = explicit {
        return base.trim_end_matches('/').to_string();
    }
    format!("http://{}:{}", detected_lan_ip(), port_of(mint))
}

/// Best-effort LAN address of this machine, via a UDP socket's chosen source
/// address (no packet is sent). Mirrors the connector's own detection.
fn detected_lan_ip() -> String {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0");
    if let Ok(socket) = socket {
        if socket.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = socket.local_addr() {
                let ip = addr.ip();
                if !ip.is_unspecified() {
                    // A loopback source means no LAN route was found; 127.0.0.1 in a QR
                    // would strand a phone, so keep the fallback only as a last resort.
                    return ip.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

async fn mint_pairing_code(mint: &str) -> Result<PairingCreated, String> {
    let client = reqwest::Client::builder()
        .timeout(MINT_TIMEOUT)
        .build()
        .map_err(|e| format!("building HTTP client: {e}"))?;
    let mut request = client.post(format!("{mint}/api/mobile/pairing"));
    if let Ok(token) = std::env::var(OPERATOR_TOKEN_ENV) {
        if !token.trim().is_empty() {
            request = request.header("X-Operator-Token", token.trim());
        }
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("request to {mint} failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "connector at {mint} refused the pairing request (HTTP {status}): {}",
            body.trim()
        ));
    }
    response
        .json::<PairingCreated>()
        .await
        .map_err(|e| format!("bad pairing response from {mint}: {e}"))
}

fn render_qr(payload: &str) -> Option<String> {
    let qr = qrcode::QrCode::new(payload.as_bytes()).ok()?;
    Some(
        qr.render::<qrcode::render::unicode::Dense1x2>()
            .dark_color(qrcode::render::unicode::Dense1x2::Dark)
            .light_color(qrcode::render::unicode::Dense1x2::Light)
            .quiet_zone(true)
            .build(),
    )
}

/// `/pair [connector-base]`: show a QR code that pairs the Luna mobile app.
/// Scanning it connects the phone automatically and the app saves the pairing,
/// so this only needs to run once per phone.
pub(crate) async fn handle_pair_command(ui: &ChatUi, arg: Option<&str>) {
    let explicit = arg
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter(|value| value.starts_with("http://") || value.starts_with("https://"));
    if arg.is_some_and(|value| !value.trim().is_empty()) && explicit.is_none() {
        ui.emit_above(&format!(
            "{} Usage: {}",
            "•".cyan(),
            "/pair [http://connector-host:3081]".yellow()
        ));
        return;
    }

    let mint = mint_base(explicit);
    let qr_addr = qr_base(explicit, &mint);
    // Normal case is "connector not running yet": start the built-in one
    // detached and mint from it, so /pair works from a plain chat session
    // with nothing else started by hand.
    let mut created = mint_pairing_code(&mint).await;
    if let Err(error) = &created {
        if is_unreachable_error(error) {
            ui.emit_above(&format!(
                "{} Starting the built-in mobile connector…",
                "•".cyan()
            ));
            created = match ensure_connector_started(&mint).await {
                Ok(()) => mint_pairing_code(&mint).await,
                Err(start_error) => Err(format!("{error}; auto-start failed: {start_error}")),
            };
        }
    }
    let created = match created {
        Ok(created) => created,
        Err(error) => {
            ui.emit_above(&format!(
                "{} Could not create a pairing code: {}",
                "✖".red().bold(),
                error
            ));
            ui.emit_above(&format!(
                "{} Luna tried to start the built-in connector automatically and could not. \
                 Start it with `luna mobile-connector serve --host 0.0.0.0 --port 3081`, \
                 or point Luna at a running connector with {} / {}.",
                "•".cyan(),
                "/pair <connector-base>".yellow(),
                CONNECTOR_URL_ENV,
            ));
            return;
        }
    };

    let payload = pair_payload(&qr_addr, &created.code);
    let ttl = created.expires_in_secs.unwrap_or(300);
    ui.emit_above(&format!(
        "{} Scan this QR code in the Luna mobile app ({} → {}). \
         The phone connects on scan and saves the pairing, so you will not need to \
         pair again. The code expires in {ttl}s.",
        "•".cyan(),
        "Pair".bold(),
        "Scan QR code".bold(),
    ));
    match render_qr(&payload) {
        Some(rendered) => ui.emit_above(&rendered),
        None => ui.emit_above(&format!(
            "{} QR rendering failed; the payload is: {}",
            "✖".red().bold(),
            payload
        )),
    }
    ui.emit_above(&format!(
        "{} Connector: {}  Code: {}",
        "•".cyan(),
        qr_addr.yellow(),
        created.code.yellow(),
    ));
    ui.emit_above(&format!(
        "{} No camera handy? Open the app, enter the connector address and code above, then tap {}.",
        "•".cyan(),
        "Pair".bold(),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_carries_base_and_code_in_the_connector_shape() {
        let payload = pair_payload("http://192.168.1.10:3081", "abc123");
        let value: serde_json::Value = serde_json::from_str(&payload).expect("payload is JSON");
        assert_eq!(value["type"], "luna-mobile-pair");
        assert_eq!(value["v"], 1);
        assert_eq!(value["base"], "http://192.168.1.10:3081");
        assert_eq!(value["code"], "abc123");
    }

    #[test]
    fn explicit_base_wins_for_both_mint_and_qr() {
        let explicit = Some("http://127.0.0.1:3081/");
        assert_eq!(mint_base(explicit), "http://127.0.0.1:3081");
        assert_eq!(
            qr_base(explicit, "http://127.0.0.1:3081"),
            "http://127.0.0.1:3081"
        );
    }

    #[test]
    fn port_of_reads_connector_ports_and_falls_back() {
        assert_eq!(port_of("http://192.168.1.10:9999"), 9999);
        assert_eq!(port_of("http://192.168.1.10"), DEFAULT_CONNECTOR_PORT);
        assert_eq!(port_of("not a url"), DEFAULT_CONNECTOR_PORT);
    }

    #[test]
    fn only_unreachable_mints_trigger_auto_start() {
        assert!(is_unreachable_error(
            "request to http://127.0.0.1:3081 failed: error sending request"
        ));
        assert!(!is_unreachable_error(
            "connector at http://127.0.0.1:3081 refused the pairing request (HTTP 403): x"
        ));
        assert!(!is_unreachable_error("building HTTP client: x"));
    }

    #[test]
    fn qr_rendering_produces_terminal_blocks() {
        let rendered = render_qr(&pair_payload("http://127.0.0.1:3081", "code"))
            .expect("payload fits in a QR code");
        assert!(rendered.contains('█') || rendered.contains('▀') || rendered.contains('▄'));
    }
}
