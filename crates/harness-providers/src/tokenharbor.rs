//! TokenHarbor pooled allowance: what every key in the pool has left of its
//! 7-day free (and Pass) window.
//!
//! TokenHarbor exposes this at `GET /api/cli/free-tier` with any API key for
//! the account. The figures are percentages only — no dollar amounts — and
//! the endpoint rate-limits allowance checks per IP, so fetches here are
//! sequential, spaced, and cached for 60s per credential.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::auth::CredentialEntry;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenHarborAllowance {
    pub credential_id: String,
    pub label: String,
    pub used_pct: f64,
    pub exhausted: bool,
    pub on_plan: bool,
    pub plan_name: Option<String>,
    pub plan_used_pct: f64,
    pub plan_exhausted: bool,
    pub activated: bool,
    pub reset_at: Option<String>,
    pub models_enabled: bool,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenHarborPoolUsage {
    pub provider: String,
    pub accounts: Vec<TokenHarborAllowance>,
    pub distinct_keys: usize,
    pub exhausted_count: usize,
    pub available_count: usize,
    pub free_used_pct: f64,
    pub plan_used_pct: Option<f64>,
    pub next_reset_at: Option<String>,
    pub incomplete: bool,
    pub fetched_at: String,
    /// Set by the web handler when every fetch failed; never carries a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl TokenHarborPoolUsage {
    /// Which bucket a model spends from: the Pass bucket only when some
    /// account is on a plan and the model is not a `:free` model.
    pub fn primary_used_pct(&self, model: &str) -> f64 {
        let any_on_plan = self.accounts.iter().any(|a| a.on_plan);
        if any_on_plan && !model.to_lowercase().ends_with(":free") {
            if let Some(plan) = self.plan_used_pct {
                return plan;
            }
        }
        self.free_used_pct
    }

    pub fn remaining_fraction(&self, model: &str) -> f64 {
        (1.0 - self.primary_used_pct(model) / 100.0).clamp(0.0, 1.0)
    }
}

fn pct(value: &serde_json::Value, key: &str) -> f64 {
    value
        .get(key)
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
        .clamp(0.0, 100.0)
}

fn bool_field(value: &serde_json::Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

/// Parse one `/api/cli/free-tier` payload into an allowance for a credential.
pub fn parse_allowance(
    value: &serde_json::Value,
    credential_id: &str,
    label: &str,
) -> TokenHarborAllowance {
    let activated = bool_field(value, "activated", true);
    let mut used_pct = pct(value, "used_pct");
    let mut plan_used_pct = pct(value, "plan_used_pct");
    if !activated {
        used_pct = 0.0;
        plan_used_pct = 0.0;
    }
    let exhausted = if !activated {
        false
    } else {
        bool_field(value, "exhausted", used_pct >= 100.0)
    };
    let plan_exhausted = if !activated {
        false
    } else {
        bool_field(value, "plan_exhausted", plan_used_pct >= 100.0)
    };
    let reset_at = value
        .get("reset_at")
        .or_else(|| value.get("period_ends_at"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let models = value
        .get("models")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    TokenHarborAllowance {
        credential_id: credential_id.to_string(),
        label: label.to_string(),
        used_pct,
        exhausted,
        on_plan: bool_field(value, "on_plan", false),
        plan_name: value
            .get("plan_name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        plan_used_pct,
        plan_exhausted,
        activated,
        reset_at,
        models_enabled: bool_field(value, "models_enabled", false),
        models,
    }
}

fn parse_time(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

/// The persisted-cooldown update one allowance implies for its credential.
///
/// Outer `None` means "no update" (the account is exhausted but its reset time did not parse,
/// so there is nothing honest to store). `Some(None)` clears any cooldown (account usable
/// again); `Some(Some(t))` sets the cooldown until the allowance reset `t`, in the past
/// included — an already-passed reset is stored as-is and simply never blocks acquire.
pub fn allowance_cooldown(
    a: &TokenHarborAllowance,
) -> Option<Option<chrono::DateTime<chrono::Utc>>> {
    if a.exhausted {
        a.reset_at.as_deref().and_then(parse_time).map(Some)
    } else {
        Some(None)
    }
}

/// Whether a chat-endpoint error body is TokenHarbor's free-quota rejection, as opposed to a
/// transient per-minute rate limit. The quota body names itself (`free_tier_limit_reached`,
/// "You've used this period's free allowance"); only this shape earns a multi-day cooldown.
pub fn is_quota_exhaustion_body(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("free_tier_limit_reached") || lower.contains("free allowance")
}

/// The allowance reset named in a quota-rejection message, e.g. "Your next rolling 7-day
/// period starts on 21 Dec 2026 at 16:11 UTC."
///
/// The 429 body carries no machine-readable reset, and its `Retry-After: 3600` is a generic
/// hour, not the reset (days away). Parsing the message is the no-extra-request source; the
/// caller falls back to the free-tier endpoint when this misses.
pub fn parse_free_tier_reset(message: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let tail = message.split("starts on ").nth(1)?;
    let stamp = tail.split(" UTC").next()?.trim();
    let naive = chrono::NaiveDateTime::parse_from_str(stamp, "%d %b %Y at %H:%M").ok()?;
    Some(chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(
        naive,
        chrono::Utc,
    ))
}

/// Combine per-account allowances into one pooled figure.
///
/// Each free account has an equal-size 7-day window, so the pooled free
/// usage is the arithmetic mean of the per-account percentages.
pub fn aggregate_pool(
    accounts: Vec<TokenHarborAllowance>,
    distinct_keys: usize,
    incomplete: bool,
) -> TokenHarborPoolUsage {
    let exhausted_count = accounts.iter().filter(|a| a.exhausted).count();
    let available_count = accounts.len().saturating_sub(exhausted_count);
    let free_used_pct = if accounts.is_empty() {
        0.0
    } else {
        accounts.iter().map(|a| a.used_pct).sum::<f64>() / accounts.len() as f64
    };
    let plan_accounts: Vec<&TokenHarborAllowance> = accounts.iter().filter(|a| a.on_plan).collect();
    let plan_used_pct = if plan_accounts.is_empty() {
        None
    } else {
        Some(
            plan_accounts.iter().map(|a| a.plan_used_pct).sum::<f64>() / plan_accounts.len() as f64,
        )
    };

    let earliest = |items: &[&TokenHarborAllowance]| -> Option<String> {
        items
            .iter()
            .filter_map(|a| a.reset_at.as_deref())
            .min_by_key(|s| parse_time(s).map(|dt| dt.timestamp()).unwrap_or(i64::MAX))
            .map(|s| s.to_string())
    };
    let exhausted_refs: Vec<&TokenHarborAllowance> =
        accounts.iter().filter(|a| a.exhausted).collect();
    let next_reset_at = if !exhausted_refs.is_empty() {
        earliest(&exhausted_refs)
    } else {
        let all: Vec<&TokenHarborAllowance> = accounts.iter().collect();
        earliest(&all)
    };

    TokenHarborPoolUsage {
        provider: "tokenharbor".to_string(),
        accounts,
        distinct_keys,
        exhausted_count,
        available_count,
        free_used_pct,
        plan_used_pct,
        next_reset_at,
        incomplete,
        fetched_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        error: None,
    }
}

/// Dedupe credential rows by exact api key, skipping empty keys.
pub fn dedupe_credentials(creds: &[CredentialEntry]) -> Vec<CredentialEntry> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for cred in creds {
        if cred.api_key.trim().is_empty() {
            continue;
        }
        if seen.insert(cred.api_key.clone()) {
            out.push(cred.clone());
        }
    }
    out
}

/// Allowance lives at the host root; the chat base carries a `/v1` segment.
pub fn allowance_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    format!("{root}/api/cli/free-tier")
}

fn cache() -> &'static Mutex<HashMap<String, (Instant, TokenHarborAllowance)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, TokenHarborAllowance)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const CACHE_TTL: Duration = Duration::from_secs(60);

async fn cache_get(credential_id: &str, fresh_only: bool) -> Option<TokenHarborAllowance> {
    let map = cache().lock().await;
    let (at, allowance) = map.get(credential_id)?;
    if fresh_only && at.elapsed() >= CACHE_TTL {
        return None;
    }
    Some(allowance.clone())
}

async fn cache_put(allowance: TokenHarborAllowance) {
    let mut map = cache().lock().await;
    map.insert(allowance.credential_id.clone(), (Instant::now(), allowance));
}

async fn fetch_allowance_raw(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> Result<TokenHarborAllowance, (u16, String)> {
    let url = allowance_url(base_url);
    let resp = client
        .get(&url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {api_key}"))
        .send()
        .await
        .map_err(|e| (0u16, format!("request failed: {e}")))?;
    let status = resp.status().as_u16();
    let bytes = crate::client::read_body_capped(resp, crate::client::MAX_RESPONSE_BODY_BYTES)
        .await
        .map_err(|e| (status, format!("failed to read response: {e}")))?;
    if !(200..300).contains(&status) {
        let excerpt: String = String::from_utf8_lossy(&bytes).chars().take(300).collect();
        return Err((status, format!("HTTP {status}: {excerpt}")));
    }
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| (status, format!("invalid JSON: {e}")))?;
    Ok(parse_allowance(&value, "", ""))
}

/// Fetch one account's allowance. The returned allowance has empty
/// credential id/label; the caller fills them in.
pub async fn fetch_tokenharbor_allowance(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> Result<TokenHarborAllowance, String> {
    fetch_allowance_raw(client, base_url, api_key)
        .await
        .map_err(|(_status, msg)| msg)
}

/// Fetch the pooled allowance for every distinct key in `creds`.
///
/// Sequential with ~1s spacing (the endpoint rate-limits checks per IP);
/// stops on 429 and falls back to the 60s per-credential cache.
pub async fn fetch_tokenharbor_pool_usage(
    client: &reqwest::Client,
    base_url: &str,
    creds: &[CredentialEntry],
) -> TokenHarborPoolUsage {
    let deduped = dedupe_credentials(creds);
    let distinct_keys = deduped.len();
    let mut accounts: Vec<TokenHarborAllowance> = Vec::new();
    let mut incomplete = false;
    let mut fetched_any = false;

    for (idx, cred) in deduped.iter().enumerate() {
        if let Some(fresh) = cache_get(&cred.id, true).await {
            accounts.push(fresh);
            continue;
        }
        if fetched_any {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        match fetch_allowance_raw(client, base_url, &cred.api_key).await {
            Ok(mut allowance) => {
                allowance.credential_id = cred.id.clone();
                allowance.label = cred.label.clone();
                cache_put(allowance.clone()).await;
                accounts.push(allowance);
                fetched_any = true;
            }
            Err((status, _msg)) => {
                incomplete = true;
                if let Some(stale) = cache_get(&cred.id, false).await {
                    accounts.push(stale);
                }
                if status == 429 {
                    // Stop hammering the per-IP check limit; fill the rest
                    // from cache where we can.
                    for rest in &deduped[idx + 1..] {
                        if let Some(stale) = cache_get(&rest.id, false).await {
                            accounts.push(stale);
                        }
                    }
                    break;
                }
            }
        }
    }

    let mut pool = aggregate_pool(accounts, distinct_keys, incomplete);
    if pool.accounts.is_empty() && distinct_keys > 0 {
        pool.error = Some("tokenharbor allowance checks failed".to_string());
        pool.incomplete = true;
    }
    pool
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cred(id: &str, label: &str, key: &str) -> CredentialEntry {
        CredentialEntry {
            id: id.to_string(),
            label: label.to_string(),
            api_key: key.to_string(),
            encrypted_in_keyring: None,
            is_priority: false,
            usage_count: 0,
            last_used: None,
            is_temporarily_disabled: false,
            cooldown_until: None,
        }
    }

    fn allowance(
        id: &str,
        used: f64,
        exhausted: bool,
        reset: Option<&str>,
    ) -> TokenHarborAllowance {
        TokenHarborAllowance {
            credential_id: id.to_string(),
            label: id.to_string(),
            used_pct: used,
            exhausted,
            on_plan: false,
            plan_name: None,
            plan_used_pct: 0.0,
            plan_exhausted: false,
            activated: true,
            reset_at: reset.map(|s| s.to_string()),
            models_enabled: true,
            models: vec![],
        }
    }

    #[test]
    fn parses_recorded_payload() {
        let v = json!({
            "plan_name": null, "on_plan": false, "plan_used_pct": 0,
            "plan_exhausted": false, "used_pct": 100, "exhausted": true,
            "activated": true, "period_started_at": "2026-12-12T10:00:45Z",
            "reset_at": "2026-12-19T10:00:45Z",
            "period_ends_at": "2026-12-19T10:00:45Z",
            "models_enabled": true,
            "models": ["deepseek-v4-flash", "mimo-v2.5"]
        });
        let a = parse_allowance(&v, "c1", "mahiru");
        assert_eq!(a.credential_id, "c1");
        assert_eq!(a.label, "mahiru");
        assert_eq!(a.used_pct, 100.0);
        assert!(a.exhausted);
        assert_eq!(a.reset_at.as_deref(), Some("2026-12-19T10:00:45Z"));
        assert_eq!(a.models.len(), 2);
    }

    #[test]
    fn clamps_percentages() {
        let v = json!({"used_pct": 150, "plan_used_pct": -5, "activated": true});
        let a = parse_allowance(&v, "c", "l");
        assert_eq!(a.used_pct, 100.0);
        assert_eq!(a.plan_used_pct, 0.0);
        assert!(a.exhausted);
    }

    #[test]
    fn not_activated_means_zero() {
        let v = json!({"used_pct": 80, "activated": false, "exhausted": true});
        let a = parse_allowance(&v, "c", "l");
        assert_eq!(a.used_pct, 0.0);
        assert!(!a.exhausted);
    }

    #[test]
    fn aggregate_mean_math() {
        let accounts = vec![
            allowance("a", 100.0, true, Some("2026-12-19T10:00:00Z")),
            allowance("b", 100.0, true, Some("2026-12-16T02:42:00Z")),
            allowance("c", 100.0, true, Some("2026-12-21T16:11:00Z")),
            allowance("d", 99.0, false, Some("2026-12-16T02:44:00Z")),
            allowance("e", 57.0, false, Some("2026-12-16T02:56:00Z")),
            allowance("f", 45.0, false, Some("2026-12-16T02:48:00Z")),
        ];
        let pool = aggregate_pool(accounts, 7, false);
        assert!(
            (pool.free_used_pct - 83.5).abs() < 0.01,
            "{}",
            pool.free_used_pct
        );
        assert_eq!(pool.available_count, 3);
        assert_eq!(pool.exhausted_count, 3);
        assert_eq!(pool.next_reset_at.as_deref(), Some("2026-12-16T02:42:00Z"));
        assert!(pool.plan_used_pct.is_none());
    }

    #[test]
    fn dedupes_by_api_key() {
        let creds = vec![
            cred("1", "one", "k1"),
            cred("2", "two", "k1"),
            cred("3", "three", "  "),
            cred("4", "four", "k2"),
        ];
        let out = dedupe_credentials(&creds);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].label, "one");
        assert_eq!(out[1].label, "four");
    }

    #[test]
    fn primary_bucket_choice() {
        let mut a = allowance("a", 80.0, false, None);
        a.on_plan = true;
        a.plan_used_pct = 20.0;
        let pool = aggregate_pool(vec![a], 1, false);
        assert_eq!(pool.primary_used_pct("deepseek-v4-flash:free"), 80.0);
        assert_eq!(pool.primary_used_pct("some-paid-model"), 20.0);
        assert!((pool.remaining_fraction("some-paid-model") - 0.8).abs() < 0.001);
    }

    #[test]
    fn allowance_url_strips_v1() {
        assert_eq!(
            allowance_url("https://tokenharbor.ai/v1"),
            "https://tokenharbor.ai/api/cli/free-tier"
        );
        assert_eq!(
            allowance_url("https://tokenharbor.ai"),
            "https://tokenharbor.ai/api/cli/free-tier"
        );
        assert_eq!(
            allowance_url("https://tokenharbor.ai/v1/"),
            "https://tokenharbor.ai/api/cli/free-tier"
        );
    }

    #[test]
    fn parses_free_tier_reset_from_rejection_message() {
        let body = r#"{"error":{"message":"You've used this period's free allowance. Your next rolling 7-day period starts on 21 Dec 2026 at 16:11 UTC. Use the paid model 'deepseek-v4-flash' to keep going.","type":"free_tier_limit_reached","code":"free_tier_limit_reached"}}"#;
        assert!(is_quota_exhaustion_body(body));
        let reset = parse_free_tier_reset(body).expect("the message names its reset");
        assert_eq!(reset.to_rfc3339(), "2026-12-21T16:11:00+00:00");
        assert!(!is_quota_exhaustion_body(
            "429 Too Many Requests: rate limit exceeded"
        ));
    }

    #[test]
    fn allowance_cooldown_maps_exhaustion_to_its_reset() {
        let spent = allowance("a", 100.0, true, Some("2026-12-21T16:11:00Z"));
        assert_eq!(
            allowance_cooldown(&spent)
                .expect("an update")
                .expect("a reset")
                .to_rfc3339(),
            "2026-12-21T16:11:00+00:00"
        );
        let unparseable = allowance("a", 100.0, true, Some("not-a-time"));
        assert_eq!(allowance_cooldown(&unparseable), None);
        let usable = allowance("a", 40.0, false, Some("2026-12-21T16:11:00Z"));
        assert_eq!(allowance_cooldown(&usable), Some(None));
    }
}
