#[cfg(test)]
#[allow(clippy::module_inception)]
mod update_tests {
    use serde_json::json;

    use crate::commands::update::{
        cache_entry_is_fresh, is_newer_release, parse_latest_release, parse_version, CacheEntry,
    };

    #[test]
    fn version_tags_parse_and_malformed_ones_do_not() {
        assert_eq!(parse_version("v0.1.36"), Some((0, 1, 36)));
        assert_eq!(parse_version("V1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.1.36"), Some((0, 1, 36)));
        assert_eq!(parse_version("v0.1"), None);
        assert_eq!(parse_version("v0.1.36-rc1"), None);
        assert_eq!(parse_version("main"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn only_strictly_newer_releases_are_updates() {
        assert!(is_newer_release("0.1.35", "v0.1.36"));
        assert!(is_newer_release("0.1.35", "v1.0.0"));
        assert!(!is_newer_release("0.1.35", "v0.1.35"));
        assert!(!is_newer_release("0.1.35", "v0.1.33"));
        assert!(!is_newer_release("0.1.35", "v0.1.36-rc1"));
    }

    #[test]
    fn cache_entry_is_invalidated_after_upgrading_to_new_version() {
        // Legacy entries from the old commit-based check carry no latest_tag and
        // must never be treated as fresh.
        let legacy = CacheEntry {
            checked_at: 1_000,
            checked_for: "678037df".to_string(),
            latest_tag: String::new(),
            ..Default::default()
        };
        assert!(!cache_entry_is_fresh(&legacy, 1_100, 21_600, "0.1.35"));

        let same_version = CacheEntry {
            checked_at: 1_000,
            checked_for: "0.1.35".to_string(),
            latest_tag: "v0.1.35".to_string(),
            ..Default::default()
        };
        assert!(cache_entry_is_fresh(&same_version, 1_100, 21_600, "0.1.35"));
        assert!(!cache_entry_is_fresh(
            &same_version,
            25_000,
            21_600,
            "0.1.35"
        ));
        assert!(!cache_entry_is_fresh(
            &same_version,
            1_100,
            21_600,
            "0.1.36"
        ));
    }

    #[test]
    fn stable_release_payload_yields_its_tag_regardless_of_target_commitish() {
        // v0.1.33 reports target_commitish "main"; the tag is the version signal.
        let payload = json!({
            "tag_name": "v0.1.36",
            "target_commitish": "main",
            "prerelease": false,
            "draft": false
        });
        assert_eq!(parse_latest_release(&payload), Some("v0.1.36".to_string()));

        let prerelease = json!({
            "tag_name": "v0.2.0-rc1",
            "prerelease": true,
            "draft": false
        });
        assert_eq!(parse_latest_release(&prerelease), None);

        let draft = json!({
            "tag_name": "v0.1.36",
            "prerelease": false,
            "draft": true
        });
        assert_eq!(parse_latest_release(&draft), None);
    }
}
