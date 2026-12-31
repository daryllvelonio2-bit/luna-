//! The status line's provider-specific half: who the account is, and what is left of the quota.
use std::sync::Arc;

use super::ui::ChatUi;
use harness_providers::{CredentialManager, TokenHarborPoolUsage};

/// How long a quota snapshot is believed.
///
/// The numbers move slowly and each refresh hits authenticated provider endpoints, so one snapshot
/// is worth minutes.
pub(crate) const QUOTA_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

pub(crate) fn tokenharbor_circle_glyph(remaining_fraction: f64) -> &'static str {
    let f = remaining_fraction.clamp(0.0, 1.0);
    if f >= 0.875 {
        "●"
    } else if f >= 0.625 {
        "◕"
    } else if f >= 0.375 {
        "◑"
    } else if f >= 0.125 {
        "◔"
    } else {
        "○"
    }
}

/// Pooled TokenHarbor usage as the status bar shows it:
/// `◑ TH 17% left · 3/7 accts · (2d 4h)`.
pub(crate) fn format_tokenharbor_usage(usage: &TokenHarborPoolUsage, model: &str) -> String {
    if usage.accounts.is_empty() {
        return String::new();
    }
    let remaining = usage.remaining_fraction(model);
    let glyph = tokenharbor_circle_glyph(remaining);
    let pct = (remaining * 100.0).round() as i64;
    let distinct = if usage.distinct_keys > 0 {
        usage.distinct_keys
    } else {
        usage.accounts.len()
    };
    let mut out = format!(
        "{glyph} TH {pct}% left · {}/{} accts",
        usage.available_count, distinct
    );
    if let Some(reset) = usage.next_reset_at.as_deref() {
        let remaining_text = format_reset_time_remaining(reset, chrono::Utc::now());
        if !remaining_text.is_empty() {
            out.push_str(&format!(" · {remaining_text}"));
        }
    }
    out
}

/// A reset time as the time left until it: `(4h 59m)`, `(3d 15h)`, `(0m)`.
pub(crate) fn format_reset_time_remaining(
    reset_time_str: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let Ok(reset) = chrono::DateTime::parse_from_rfc3339(reset_time_str) else {
        return String::new();
    };
    let total_secs = (reset.with_timezone(&chrono::Utc) - now).num_seconds();
    if total_secs <= 0 {
        return "(0m)".to_string();
    }
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    if days > 0 {
        format!("({}d {}h)", days, hours)
    } else if hours > 0 {
        format!("({}h {}m)", hours, minutes)
    } else {
        format!("({}m)", minutes.max(1))
    }
}

/// Refresh provider-specific status (pool usage) if applicable.
pub(crate) async fn refresh_provider_status_if_needed(
    ui: &ChatUi,
    current_provider: &str,
    _current_model: &str,
    cred_manager: &Arc<CredentialManager>,
    _session_id: Option<&str>,
) {
    if is_tokenharbor(current_provider) {
        match fetch_tokenharbor_pool(cred_manager).await {
            Some(pool) if !pool.accounts.is_empty() => {
                ui.set_tokenharbor_usage(Some(pool));
            }
            _ => ui.set_tokenharbor_usage(None),
        }
        return;
    }
    ui.set_tokenharbor_usage(None);
}

/// Owned quota refresh spawned on the chat tick so slow endpoints never block the composer.
pub(crate) async fn refresh_provider_quota_owned(
    ui: Arc<ChatUi>,
    provider: String,
    _model: String,
    cred_manager: Arc<CredentialManager>,
    _session_id: Option<String>,
) {
    if is_tokenharbor(&provider) {
        match fetch_tokenharbor_pool(&cred_manager).await {
            Some(pool) if !pool.accounts.is_empty() => {
                ui.set_tokenharbor_usage(Some(pool));
            }
            _ => ui.set_tokenharbor_usage(None),
        }
    }
}

fn is_tokenharbor(provider: &str) -> bool {
    provider.eq_ignore_ascii_case("tokenharbor")
}

fn tokenharbor_base_url() -> String {
    harness_providers::find_provider("tokenharbor")
        .map(|d| d.default_base_url)
        .unwrap_or_else(|| "https://tokenharbor.ai/v1".to_string())
}

async fn fetch_tokenharbor_pool(
    cred_manager: &Arc<CredentialManager>,
) -> Option<TokenHarborPoolUsage> {
    let creds = cred_manager.get_credentials("tokenharbor").await;
    if creds.is_empty() {
        return None;
    }
    let client = harness_providers::build_http_client(10).ok()?;
    let pool =
        harness_providers::fetch_tokenharbor_pool_usage(&client, &tokenharbor_base_url(), &creds)
            .await;
    // Record what the poll just learned: an exhausted account gets a persisted cooldown
    // until its allowance reset, so acquire skips it instead of burning a request (and a
    // failover round) discovering the same 429 again.
    let updates: Vec<(String, Option<chrono::DateTime<chrono::Utc>>)> = pool
        .accounts
        .iter()
        .filter_map(|a| {
            harness_providers::allowance_cooldown(a).map(|until| (a.credential_id.clone(), until))
        })
        .collect();
    if !updates.is_empty() {
        cred_manager
            .apply_credential_cooldowns("tokenharbor", &updates)
            .await;
    }
    Some(pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The countdown is a function of when it is rendered, not of when the quota was fetched: the
    /// status bar repaints as the clock moves, and a readout rendered once and then held still is
    /// the bug that made the numbers look frozen until the session was restarted.
    #[test]
    fn the_quota_countdown_is_rendered_against_the_clock() {
        let now = chrono::Utc::now();
        let window = "2026-11-02T22:57:14Z";

        assert_eq!(
            format_reset_time_remaining(
                window,
                chrono::DateTime::parse_from_rfc3339("2026-11-02T18:00:00Z")
                    .expect("timestamp")
                    .with_timezone(&chrono::Utc)
            ),
            "(4h 57m)"
        );
        assert_eq!(
            format_reset_time_remaining(
                window,
                chrono::DateTime::parse_from_rfc3339("2026-11-02T20:00:00Z")
                    .expect("timestamp")
                    .with_timezone(&chrono::Utc)
            ),
            "(2h 57m)"
        );
        assert_eq!(format_reset_time_remaining("not a timestamp", now), "");
    }

    fn th_fixture() -> TokenHarborPoolUsage {
        let reset = (chrono::Utc::now() + chrono::Duration::seconds(2 * 86400 + 4 * 3600 + 1800))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        TokenHarborPoolUsage {
            provider: "tokenharbor".to_string(),
            accounts: vec![harness_providers::TokenHarborAllowance {
                credential_id: "c1".to_string(),
                label: "main".to_string(),
                used_pct: 83.0,
                exhausted: false,
                on_plan: false,
                plan_name: None,
                plan_used_pct: 0.0,
                plan_exhausted: false,
                activated: true,
                reset_at: Some(reset.clone()),
                models_enabled: true,
                models: vec![],
            }],
            distinct_keys: 7,
            exhausted_count: 4,
            available_count: 3,
            free_used_pct: 83.0,
            plan_used_pct: None,
            next_reset_at: Some(reset),
            incomplete: false,
            fetched_at: chrono::Utc::now().to_rfc3339(),
            error: None,
        }
    }

    #[test]
    fn tokenharbor_format_shows_remaining_and_accounts() {
        let usage = th_fixture();
        let text = format_tokenharbor_usage(&usage, "deepseek-v4-flash:free");
        assert!(text.contains("TH 17% left"), "{text}");
        assert!(text.contains("3/7 accts"), "{text}");
        assert!(text.contains("(2d 4h)"), "{text}");
    }

    #[tokio::test]
    async fn non_tokenharbor_dispatch_clears_tokenharbor_usage() {
        let ui = ChatUi::new(true);
        ui.set_status("gpt-4o", 0, 128_000);
        ui.set_tokenharbor_usage(Some(th_fixture()));
        assert!(ui.tui_snapshot(80).tokenharbor_usage.is_some());
        let cred_manager = Arc::new(CredentialManager::new(None).expect("cred manager"));
        refresh_provider_status_if_needed(&ui, "openai", "gpt-4o", &cred_manager, None).await;
        assert!(ui.tui_snapshot(80).tokenharbor_usage.is_none());
    }
}
