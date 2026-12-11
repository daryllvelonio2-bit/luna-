//! Who is signed in, and keeping that answer current.
//!
//! The OAuth half of the route: reading the credential off the machine, refreshing it, pulling
//! the account's own e-mail out of it (the display name has to follow the credential actually in
//! use, not a label written down once), and reading the bearer token back out for a request.

use serde_json::json;

use super::*;

/// The token-info probe is a best-effort display-name lookup, not part of starting a turn.
const EMAIL_PROBE_TIMEOUT_SECS: u64 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntigravityCredentials {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub email: Option<String>,
    pub expiry: Option<String>,
}

/// Parse the JSON structure returned by `secret-tool lookup service gemini username antigravity`.
pub(crate) fn parse_secret_tool_antigravity_json(
    val: &serde_json::Value,
) -> Option<AntigravityCredentials> {
    let tok = val.get("token").unwrap_or(val);
    let access = tok.get("access_token").and_then(|a| a.as_str())?;
    let refresh = tok
        .get("refresh_token")
        .and_then(|r| r.as_str())
        .map(|s| s.to_string());
    let expiry = tok
        .get("expiry")
        .and_then(|e| e.as_str())
        .map(|s| s.to_string());
    let email = extract_email_from_jwt(val);
    Some(AntigravityCredentials {
        access_token: access.to_string(),
        refresh_token: refresh,
        email,
        expiry,
    })
}

/// Detect and copy logged-in Antigravity credentials from SecretService or Shiina.
pub fn detect_antigravity_credentials() -> Result<AntigravityCredentials, HarnessError> {
    // 1. Try Linux secret-tool (service: gemini, username: antigravity)
    if let Ok(output) = Command::new("secret-tool")
        .args(["lookup", "service", "gemini", "username", "antigravity"])
        .output()
    {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !stdout.is_empty() {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&stdout) {
                    if let Some(creds) = parse_secret_tool_antigravity_json(&val) {
                        return Ok(creds);
                    }
                }
            }
        }
    }

    // 2. Try ~/.shiina/auth.json or profile auth.json
    let home = harness_core::config::home_dir();
    let mut candidate_paths = vec![home.join(".shiina").join("auth.json")];

    let profiles_dir = PathBuf::from(&home).join(".shiina").join("profiles");
    if profiles_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(profiles_dir) {
            for entry in entries.flatten() {
                candidate_paths.push(entry.path().join("auth.json"));
            }
        }
    }

    for path in candidate_paths {
        if path.is_file() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Ok(data) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(agy) = data.get("providers").and_then(|p| p.get("antigravity")) {
                        if let Some(access) = agy.get("access_token").and_then(|a| a.as_str()) {
                            let refresh = agy
                                .get("refresh_token")
                                .and_then(|r| r.as_str())
                                .map(|s| s.to_string());
                            let email = extract_email_from_jwt(agy);
                            return Ok(AntigravityCredentials {
                                access_token: access.to_string(),
                                refresh_token: refresh,
                                email,
                                expiry: None,
                            });
                        }
                    }
                }
            }
        }
    }

    // 3. Try environment variables
    for var in &[
        "ANTIGRAVITY_ACCESS_TOKEN",
        "AGY_ACCESS_TOKEN",
        "GEMINI_ACCESS_TOKEN",
    ] {
        if let Ok(token) = std::env::var(var) {
            if !token.trim().is_empty() {
                return Ok(AntigravityCredentials {
                    access_token: token.trim().to_string(),
                    refresh_token: None,
                    email: None,
                    expiry: None,
                });
            }
        }
    }

    Err(HarnessError::AuthenticationFailed {
        provider: "antigravity".to_string(),
        message: "No Antigravity credentials found in SecretService, ~/.shiina/auth.json, or environment.".to_string(),
    })
}

fn non_empty_str(val: Option<&serde_json::Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_email_from_jwt(val: &serde_json::Value) -> Option<String> {
    for candidate in [
        val.get("email"),
        val.get("id_token_email"),
        val.get("token").and_then(|t| t.get("email")),
        val.get("token").and_then(|t| t.get("id_token_email")),
    ] {
        if let Some(email) = non_empty_str(candidate) {
            return Some(email);
        }
    }

    let id_tok = non_empty_str(val.get("id_token"))
        .or_else(|| non_empty_str(val.get("token").and_then(|t| t.get("id_token"))));
    if let Some(id_tok) = id_tok {
        let parts: Vec<&str> = id_tok.split('.').collect();
        if parts.len() >= 2 {
            let padded = format!("{}{}", parts[1], "=".repeat((4 - parts[1].len() % 4) % 4));
            if let Ok(decoded) = base64_url_decode(&padded) {
                if let Ok(claims) = serde_json::from_slice::<serde_json::Value>(&decoded) {
                    if let Some(email) = non_empty_str(claims.get("email")) {
                        return Some(email);
                    }
                }
            }
        }
    }
    None
}

fn base64_url_decode(s: &str) -> Result<Vec<u8>, String> {
    let clean: String = s
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let mut bytes = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for b in clean.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buf >> bits) as u8);
        }
    }
    Ok(bytes)
}

/// What Google's token endpoint returned for a refresh.
///
/// The expiry is kept relative (`expires_in`) because the caller writes it to a stored credential
/// and the clock starts when the response arrives, not when it is read back.
#[derive(Debug, Clone)]
pub(crate) struct AntigravityRefreshedToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in_secs: Option<i64>,
}

/// Refresh an Antigravity Google OAuth access token using a refresh token.
pub async fn refresh_antigravity_token(
    http_client: &reqwest::Client,
    refresh_token: &str,
) -> Result<String, HarnessError> {
    Ok(request_antigravity_token(http_client, refresh_token)
        .await?
        .access_token)
}

/// The full token response, so a stored credential can be updated without losing anything.
async fn request_antigravity_token(
    http_client: &reqwest::Client,
    refresh_token: &str,
) -> Result<AntigravityRefreshedToken, HarnessError> {
    let client_secret = super::agy_client_secret();
    let params = [
        ("client_id", AGY_CLIENT_ID),
        ("client_secret", client_secret.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];

    let resp = http_client
        .post(GOOGLE_OAUTH_TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|e| HarnessError::AuthenticationFailed {
            provider: "antigravity".to_string(),
            message: format!("OAuth refresh network error: {}", e),
        })?;

    if !resp.status().is_success() {
        let err_body = crate::client::cap_error_text(
            String::from_utf8_lossy(
                &crate::client::read_body_capped(resp, 65536)
                    .await
                    .unwrap_or_default(),
            )
            .into_owned(),
        );
        return Err(HarnessError::AuthenticationFailed {
            provider: "antigravity".to_string(),
            message: format!("Failed to refresh Antigravity OAuth token: {}", err_body),
        });
    }

    let data: serde_json::Value =
        resp.json()
            .await
            .map_err(|e| HarnessError::AuthenticationFailed {
                provider: "antigravity".to_string(),
                message: format!("Invalid JSON response from Google OAuth: {}", e),
            })?;

    let access = data
        .get("access_token")
        .and_then(|a| a.as_str())
        .ok_or_else(|| HarnessError::AuthenticationFailed {
            provider: "antigravity".to_string(),
            message: "Missing access_token in OAuth refresh response".to_string(),
        })?;

    Ok(AntigravityRefreshedToken {
        access_token: access.to_string(),
        refresh_token: data
            .get("refresh_token")
            .and_then(|r| r.as_str())
            .map(|s| s.to_string()),
        expires_in_secs: data.get("expires_in").and_then(|e| e.as_i64()),
    })
}

/// The stored credential after a refresh: every field the old record carried (`email`, ...) is
/// kept, and the tokens and expiry are replaced with the ones Google just issued.
pub(crate) fn merge_antigravity_refresh(
    raw_secret: &str,
    refreshed: &AntigravityRefreshedToken,
) -> String {
    let mut record = serde_json::from_str::<serde_json::Value>(raw_secret)
        .ok()
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| json!({}));

    record["access_token"] = json!(refreshed.access_token);
    if let Some(refresh_token) = &refreshed.refresh_token {
        record["refresh_token"] = json!(refresh_token);
    }
    if let Some(seconds) = refreshed.expires_in_secs {
        let expiry = chrono::Utc::now() + chrono::Duration::seconds(seconds);
        record["expiry"] = json!(expiry.to_rfc3339());
    }
    record.to_string()
}

/// Renew the credential a request just used and write it back to the pool.
///
/// This is the one place a refresh happens: the turn path and the quota path both see a 401 once
/// the access token ages out (roughly hourly), and both need the same merge so a refreshed record
/// keeps the e-mail and expiry the original import carried. Returns the new access token.
pub async fn refresh_and_store_antigravity_credential(
    http_client: &reqwest::Client,
    raw_secret: &str,
    cred_manager: Option<&std::sync::Arc<crate::auth::CredentialManager>>,
) -> Result<String, HarnessError> {
    let (_, refresh_token) = extract_bearer_token(raw_secret);
    let Some(refresh_token) = refresh_token else {
        return Err(HarnessError::AuthenticationFailed {
            provider: "antigravity".to_string(),
            message: "the Antigravity credential has no refresh token, so it cannot renew itself; \
                      import a fresh login with `luna auth antigravity copy` (or /connect → Import \
                      Antigravity) once"
                .to_string(),
        });
    };

    let refreshed = request_antigravity_token(http_client, &refresh_token).await?;

    if let Some(cm) = cred_manager {
        let updated = merge_antigravity_refresh(raw_secret, &refreshed);
        let _ = cm
            .update_credential_key("antigravity", raw_secret, &updated)
            .await;
    }

    Ok(refreshed.access_token)
}

/// Extracts the raw bearer token string if stored as a JSON credential record.
pub fn extract_bearer_token(secret: &str) -> (String, Option<String>) {
    let trimmed = secret.trim();
    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let access = val
                .get("access_token")
                .and_then(|a| a.as_str())
                .unwrap_or(trimmed);
            let refresh = val
                .get("refresh_token")
                .and_then(|r| r.as_str())
                .map(|s| s.to_string());
            return (access.to_string(), refresh);
        }
    }
    (trimmed.to_string(), None)
}

/// Strictly resolve the authentic user email belonging to the given Antigravity credential.
/// Checks the JWT id_token first, then queries Google tokeninfo endpoint, ensuring the
/// active display matches the real account and does not show an old or mismatched label.
pub async fn resolve_antigravity_email_strict(
    http_client: &reqwest::Client,
    raw_secret: &str,
) -> Option<String> {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_secret) {
        // 1. Check if email is embedded directly in jwt id_token
        if let Some(email) = extract_email_from_jwt(&val) {
            return Some(email);
        }
        // 2. Query Google tokeninfo with access_token
        let tok = val.get("token").unwrap_or(&val);
        if let Some(access) = tok.get("access_token").and_then(|a| a.as_str()) {
            let url = format!(
                "https://oauth2.googleapis.com/tokeninfo?access_token={}",
                access
            );
            if let Ok(resp) = http_client
                .get(&url)
                .timeout(std::time::Duration::from_secs(EMAIL_PROBE_TIMEOUT_SECS))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(info) = crate::client::read_json_capped(
                        resp,
                        crate::client::MAX_RESPONSE_BODY_BYTES,
                    )
                    .await
                    {
                        if let Some(email) = info.get("email").and_then(|e| e.as_str()) {
                            return Some(email.to_string());
                        }
                    }
                }
            }
        }
        // 3. Email property on JSON object
        for candidate in [
            val.get("email"),
            val.get("id_token_email"),
            tok.get("email"),
            tok.get("id_token_email"),
        ] {
            if let Some(email) = non_empty_str(candidate) {
                return Some(email);
            }
        }
    }
    None
}

fn credentials_match_same_account(existing_raw: &str, creds: &AntigravityCredentials) -> bool {
    let (existing_access, existing_refresh) = extract_bearer_token(existing_raw);
    match (&existing_refresh, &creds.refresh_token) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => a == b,
        _ => !existing_access.is_empty() && existing_access == creds.access_token,
    }
}

fn next_fallback_antigravity_label(
    existing: &[crate::auth::CredentialEntry],
    creds: &AntigravityCredentials,
) -> String {
    if let Some(matched) = existing
        .iter()
        .find(|entry| credentials_match_same_account(&entry.api_key, creds))
    {
        return matched.label.clone();
    }
    if !existing
        .iter()
        .any(|entry| entry.label == "antigravity-user")
    {
        return "antigravity-user".to_string();
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("antigravity-user-{index}");
        if !existing.iter().any(|entry| entry.label == candidate) {
            return candidate;
        }
        index += 1;
    }
}

/// Store a detected Antigravity credential in `cred_manager` without clobbering other accounts.
///
/// Resolves the Google account e-mail (from the credential payload first, then via tokeninfo) so
/// multiple accounts stay keyed by their distinct e-mails. When no e-mail can be resolved offline,
/// picks a non-colliding fallback label (`antigravity-user`, `antigravity-user-2`, …) unless the
/// token matches an existing entry. Returns `(credential_id, label)`.
pub async fn store_antigravity_credentials(
    cred_manager: &crate::auth::CredentialManager,
    http_client: &reqwest::Client,
    mut creds: AntigravityCredentials,
) -> Result<(String, String), HarnessError> {
    creds.email = creds
        .email
        .take()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut secret_payload =
        serde_json::to_string(&creds).unwrap_or_else(|_| creds.access_token.clone());

    if creds.email.is_none() {
        if let Some(resolved_email) =
            resolve_antigravity_email_strict(http_client, &secret_payload).await
        {
            let trimmed = resolved_email.trim().to_string();
            if !trimmed.is_empty() {
                creds.email = Some(trimmed);
                secret_payload =
                    serde_json::to_string(&creds).unwrap_or_else(|_| creds.access_token.clone());
            }
        }
    }

    let existing = cred_manager.get_credentials("antigravity").await;
    let had_any = !existing.is_empty();

    let label = match creds.email.clone() {
        Some(email) => {
            if let Some(legacy) = existing
                .iter()
                .find(|entry| entry.label == "antigravity-user")
            {
                if credentials_match_same_account(&legacy.api_key, &creds) {
                    let _ = cred_manager
                        .remove_credential("antigravity", "antigravity-user")
                        .await;
                }
            }
            email
        }
        None => next_fallback_antigravity_label(&existing, &creds),
    };

    let id = cred_manager
        .add_credential("antigravity", &label, &secret_payload, true)
        .await?;

    if !had_any {
        let _ = cred_manager
            .set_rotation_strategy("antigravity", crate::auth::RotationStrategy::FillFirst)
            .await;
    }

    Ok((id, label))
}
