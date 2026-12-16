//! Quota cooldowns: a TokenHarbor key whose 7-day allowance is spent must be skipped until
//! its own reset time — across restarts — instead of being handed out again to earn the
//! same 429. Clearing the cooldown (allowance usable again) must stick the same way.

use std::path::Path;
use std::sync::Arc;

use harness_providers::{CredentialManager, RotationStrategy};
use secrecy::ExposeSecret;

fn manager(path: &Path) -> Arc<CredentialManager> {
    CredentialManager::new(Some(path.to_path_buf())).expect("a fresh temp store path always loads")
}

fn in_two_days() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::Duration::days(2)
}

#[tokio::test]
async fn a_persisted_cooldown_skips_the_key_until_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");

    let spent_id = {
        let mgr = manager(&path);
        mgr.add_credential("tokenharbor", "used-up", "sk-used", false)
            .await
            .unwrap();
        mgr.add_credential("tokenharbor", "live", "sk-live", false)
            .await
            .unwrap();
        mgr.set_rotation_strategy("tokenharbor", RotationStrategy::FillFirst)
            .await
            .unwrap();
        let creds = mgr.get_credentials("tokenharbor").await;
        let id = creds
            .iter()
            .find(|c| c.label == "used-up")
            .expect("the used-up row")
            .id
            .clone();
        assert_eq!(
            mgr.apply_credential_cooldowns("tokenharbor", &[(id.clone(), Some(in_two_days()))])
                .await,
            1
        );
        assert_eq!(
            mgr.acquire_credential("tokenharbor")
                .await
                .unwrap()
                .expose_secret(),
            "sk-live",
            "the cooling key must be skipped"
        );
        id
    };

    // A fresh process reads the cooldown from disk and still skips the spent key.
    let mgr = manager(&path);
    assert_eq!(
        mgr.acquire_credential("tokenharbor")
            .await
            .unwrap()
            .expose_secret(),
        "sk-live",
        "the cooldown must survive a restart"
    );

    // Allowance usable again: clearing the cooldown must persist too.
    assert_eq!(
        mgr.apply_credential_cooldowns("tokenharbor", &[(spent_id, None)])
            .await,
        1
    );
    drop(mgr);
    let mgr = manager(&path);
    assert_eq!(
        mgr.acquire_credential("tokenharbor")
            .await
            .unwrap()
            .expose_secret(),
        "sk-used",
        "a cleared cooldown must not resurrect on reload"
    );
}

#[tokio::test]
async fn a_quota_failure_retires_every_row_carrying_the_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let mgr = manager(&path);
    // The user's pool holds one account key under two labels; retiring only the first
    // row handed the same exhausted key straight back out.
    mgr.add_credential("tokenharbor", "dup-a", "sk-same", false)
        .await
        .unwrap();
    mgr.add_credential("tokenharbor", "dup-b", "sk-same", false)
        .await
        .unwrap();
    mgr.add_credential("tokenharbor", "live", "sk-live", false)
        .await
        .unwrap();
    mgr.set_rotation_strategy("tokenharbor", RotationStrategy::FillFirst)
        .await
        .unwrap();

    assert!(
        mgr.mark_credential_failed_with_cooldown("tokenharbor", "sk-same", Some(in_two_days()))
            .await,
        "a quota rejection with a known reset must retire the key"
    );

    let creds = mgr.get_credentials("tokenharbor").await;
    for label in ["dup-a", "dup-b"] {
        let cred = creds.iter().find(|c| c.label == label).expect("dup row");
        assert!(
            cred.is_temporarily_disabled,
            "{label} must be retired with its duplicate"
        );
        assert!(
            cred.cooldown_until.is_some(),
            "{label} must carry the quota cooldown"
        );
    }
    assert_eq!(
        mgr.acquire_credential("tokenharbor")
            .await
            .unwrap()
            .expose_secret(),
        "sk-live"
    );
}
