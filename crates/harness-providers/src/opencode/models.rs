use harness_core::HarnessError;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use std::path::{Path, PathBuf};

use super::binary::{find_opencode_binary, opencode_command};
use super::service::{
    base64_encode, get_http_client, get_or_start_opencode_service, OpencodeServiceInfo,
};

pub const OPENCODE_FREE_MODELS: &[&str] = &[
    "muse-ember-1.1-free",
    "muse-spark-1.3-contributor-free",
    "muse-spark-1.2-contributor-free",
    "deepseek-v4.1-flash-free",
    "mimo-v2.6-flash-free",
    "minimax-m3.1-flash-free",
    "nemotron-3-ultra-free",
    "nemotron-3.5-lightning-free",
    "nemotron-3.5-super-vl-free",
    "glm-5.3-flash-free",
    "big-pickle",
    "beam-free",
    "longcat-2.5-preview-free",
];

/// Normalizes model ID so OpenCode CLI gets the expected provider/model reference
/// (e.g. `opencode/deepseek-v4.1-flash-free`).
pub fn normalize_opencode_model(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return "opencode/deepseek-v4.1-flash-free".to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("opencode-cli/") {
        return if rest.contains('/') {
            rest.to_string()
        } else {
            format!("opencode/{}", rest)
        };
    }
    if trimmed.contains('/') {
        return trimmed.to_string();
    }
    format!("opencode/{}", trimmed)
}

pub fn parse_opencode_model_ref(model: &str) -> (String, String) {
    let trimmed = model.trim();
    let clean = trimmed.strip_prefix("opencode-cli/").unwrap_or(trimmed);
    if let Some((prov, id)) = clean.split_once('/') {
        (prov.to_string(), id.to_string())
    } else if clean.is_empty() {
        (
            "opencode".to_string(),
            "deepseek-v4.1-flash-free".to_string(),
        )
    } else {
        ("opencode".to_string(), clean.to_string())
    }
}

/// The `opencode` models in one `/api/model` payload, with the context window each entry
/// publishes (`limit.context`), so discovery can record real windows instead of leaving
/// every OpenCode model on the 1M fallback.
fn parse_opencode_model_payload(val: &serde_json::Value) -> Option<crate::discovery::ModelListing> {
    let arr = val.get("data")?.as_array()?;
    let mut listing = crate::discovery::ModelListing::default();
    for item in arr {
        if item.get("providerID").and_then(|p| p.as_str()) != Some("opencode") {
            continue;
        }
        let Some(id) = item.get("id").and_then(|i| i.as_str()) else {
            continue;
        };
        if !listing.models.iter().any(|m| m == id) {
            listing.models.push(id.to_string());
        }
        if let Some(window) = crate::discovery::reported_context_window(item) {
            listing.context_windows.insert(id.to_string(), window);
        }
    }
    if listing.models.is_empty() {
        return None;
    }
    listing.models.sort();
    Some(listing)
}

/// Models reported by a running OpenCode daemon.
async fn fetch_models_from_service(
    client: &reqwest::Client,
    service: &OpencodeServiceInfo,
) -> Option<crate::discovery::ModelListing> {
    let test_url = format!("{}/api/model", service.url.trim_end_matches('/'));
    let mut req = client.get(&test_url);
    if let Some(ref pwd) = service.password {
        let auth_str = format!(
            "Basic {}",
            base64_encode(format!("opencode:{}", pwd).as_bytes())
        );
        if let Ok(val) = HeaderValue::from_str(&auth_str) {
            req = req.header(AUTHORIZATION, val);
        }
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val = crate::client::read_json_capped(resp, crate::client::MAX_RESPONSE_BODY_BYTES)
        .await
        .ok()?;
    parse_opencode_model_payload(&val)
}

/// Models parsed from `opencode models` output.
async fn fetch_models_from_cli(bin: &Path) -> Option<Vec<String>> {
    let output = opencode_command(bin).args(["models"]).output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut list = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if let Some(id) = line.strip_prefix("opencode/") {
            if !list.contains(&id.to_string()) {
                list.push(id.to_string());
            }
        } else if !line.is_empty() && !line.contains('/') && !list.contains(&line.to_string()) {
            list.push(line.to_string());
        }
    }
    if list.is_empty() {
        return None;
    }
    list.sort();
    Some(list)
}

/// Models parsed from `opencode api GET /api/model`.
async fn fetch_models_from_cli_api(bin: &Path) -> Option<crate::discovery::ModelListing> {
    let output = opencode_command(bin)
        .args(["api", "GET", "/api/model"])
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let val = serde_json::from_slice::<serde_json::Value>(&output.stdout).ok()?;
    parse_opencode_model_payload(&val)
}

/// Recently used models from `~/.local/state/opencode/model.json`, plus the known free models.
fn fetch_models_from_state_file() -> Option<Vec<String>> {
    let home = harness_core::config::home_dir();
    let state_file = home
        .join(".local")
        .join("state")
        .join("opencode")
        .join("model.json");
    let content = std::fs::read_to_string(&state_file).ok()?;
    let val = serde_json::from_str::<serde_json::Value>(&content).ok()?;
    let recent = val.get("recent")?.as_array()?;
    let mut list = Vec::new();
    for item in recent {
        if item.get("providerID").and_then(|p| p.as_str()) == Some("opencode") {
            if let Some(id) = item.get("modelID").and_then(|i| i.as_str()) {
                if !list.contains(&id.to_string()) {
                    list.push(id.to_string());
                }
            }
        }
    }
    if list.is_empty() {
        return None;
    }
    for &m in OPENCODE_FREE_MODELS {
        if !list.contains(&m.to_string()) {
            list.push(m.to_string());
        }
    }
    list.sort();
    Some(list)
}

/// The OpenCode models and the context windows the daemon publishes for them.
pub async fn fetch_opencode_model_listing() -> Result<crate::discovery::ModelListing, HarnessError>
{
    let client = get_http_client();
    if let Some(service) = get_or_start_opencode_service(client).await {
        if let Some(listing) = fetch_models_from_service(client, &service).await {
            return Ok(listing);
        }
    }

    let bin = find_opencode_binary().unwrap_or_else(|_| PathBuf::from("opencode"));

    // 1. Try running `opencode api GET /api/model` (carries windows; the text listing does not)
    if let Some(listing) = fetch_models_from_cli_api(&bin).await {
        return Ok(listing);
    }

    // 2. Try running `opencode models`
    if let Some(list) = fetch_models_from_cli(&bin).await {
        return Ok(crate::discovery::ModelListing {
            models: list,
            context_windows: Default::default(),
        });
    }

    // 3. Try ~/.local/state/opencode/model.json
    if let Some(list) = fetch_models_from_state_file() {
        return Ok(crate::discovery::ModelListing {
            models: list,
            context_windows: Default::default(),
        });
    }

    // 4. Fallback to constant verified free models
    Ok(crate::discovery::ModelListing {
        models: OPENCODE_FREE_MODELS
            .iter()
            .map(|&s| s.to_string())
            .collect(),
        context_windows: Default::default(),
    })
}

pub async fn fetch_opencode_models() -> Result<Vec<String>, HarnessError> {
    fetch_opencode_model_listing()
        .await
        .map(|listing| listing.models)
}

/// Parse `opencode models` output for the CLI provider.
///
/// Every `provider/model` line is kept, not just `opencode/*`: the CLI provider is a gateway
/// that runs whatever OpenCode has configured, so an `anthropic/...` or `groq/...` line is a
/// model this provider can actually run. Keeping only the `opencode/` prefix is what made a
/// fresh import show nothing but the free deepseek flash. Bare ids belong to `opencode`.
fn parse_opencode_cli_models_output(stdout: &str) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let model = if line.contains('/') {
            line.to_string()
        } else {
            format!("opencode/{}", line)
        };
        if !list.contains(&model) {
            list.push(model);
        }
    }
    list.sort();
    list
}

/// Fetches models available via the OpenCode CLI (`opencode models`).
pub async fn fetch_opencode_cli_models() -> Result<Vec<String>, HarnessError> {
    let bin = find_opencode_binary().unwrap_or_else(|_| PathBuf::from("opencode"));

    if let Ok(output) = opencode_command(&bin).args(["models"]).output().await {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let list = parse_opencode_cli_models_output(&stdout);
            if !list.is_empty() {
                return Ok(list);
            }
        }
    }

    Ok(OPENCODE_FREE_MODELS
        .iter()
        .map(|&s| format!("opencode/{}", s))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{parse_opencode_cli_models_output, parse_opencode_model_payload};

    /// The daemon payload nests each window under `limit.context`; discovery records it so
    /// OpenCode models stop falling back to the 1M default window.
    #[test]
    fn a_daemon_payload_keeps_the_windows_it_publishes() {
        let payload = serde_json::json!({
            "data": [
                { "providerID": "opencode", "id": "muse-ember-1.1-free", "limit": { "context": 1_048_576, "output": 65_536 } },
                { "providerID": "opencode", "id": "big-pickle", "limit": { "context": 128_000 } },
                { "providerID": "anthropic", "id": "claude-sonnet-5", "limit": { "context": 200_000 } },
                { "providerID": "opencode", "id": "muse-ember-1.1-free", "limit": { "context": 1_048_576 } }
            ]
        });

        let listing = parse_opencode_model_payload(&payload).expect("a listing");

        assert_eq!(listing.models, vec!["big-pickle", "muse-ember-1.1-free"]);
        assert_eq!(
            listing.context_windows.get("muse-ember-1.1-free"),
            Some(&1_048_576)
        );
        assert_eq!(listing.context_windows.get("big-pickle"), Some(&128_000));
        assert!(!listing.context_windows.contains_key("claude-sonnet-5"));
    }

    #[test]
    fn cli_models_keep_every_provider_not_only_opencode() {
        let stdout = "anthropic/claude-sonnet-5\ngroq/qwen/qwen3.8-27b\nopencode/deepseek-v4.1-flash-free\nopencode/deepseek-v4.1-flash-free\nbig-pickle\n\n";
        assert_eq!(
            parse_opencode_cli_models_output(stdout),
            vec![
                "anthropic/claude-sonnet-5".to_string(),
                "groq/qwen/qwen3.8-27b".to_string(),
                "opencode/big-pickle".to_string(),
                "opencode/deepseek-v4.1-flash-free".to_string(),
            ]
        );
    }
}
