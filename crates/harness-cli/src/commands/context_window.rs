//! One answer to "how much room does this model have?".
//!
//! Several places need the number — the status line after every turn, the model picker, `/compact`,
//! `luna heartbeat` — and each used to compute it with its own `unwrap_or(128_000)`. That literal
//! is why a model the catalog had never heard of (any recent release) showed a 128k window whatever
//! it really had. The resolution order lives here instead, and callers just ask.
//!
//! First answer wins:
//!
//! 1. what the provider published for this model (`/models`, cached by discovery) — measured, which
//!    is why an asserted value below cannot beat it: over-stating a window fails a turn outright,
//!    while under-stating only folds the conversation earlier than it had to;
//! 2. `providers.<id>.context_window` — the operator's statement about a model this build predates;
//! 3. the smaller of this provider's own catalogued deployment cap and the cross-provider
//!    discovery maximum — a deployment cap (the free tier's 200k DeepSeek) must never be
//!    over-stated by another provider's 1M, while a larger *measured* value still wins over
//!    a stale guessed cap of the same magnitude;
//! 4. the static catalog, the model-family rules, then `DEFAULT_CONTEXT_WINDOW`.

use harness_core::config::Config;
use harness_providers::{get_context_window, ModelDiscovery, DEFAULT_CONTEXT_WINDOW};

/// The context window for `provider`/`model`.
///
/// The chosen provider's own deployment cap (catalog step 1, inside
/// [`harness_providers::get_context_window`]) bounds the cross-provider maximum:
/// another provider's 1M for the same model must never over-state a capped deployment such
/// as the Zen free tier's 200k DeepSeek, or replay trimming and folding never fire before
/// the provider refuses the request. The operator override still beats guesses, and
/// discovery's measured values beat everything.
pub fn context_window(
    config: &Config,
    discovery: &ModelDiscovery,
    provider: &str,
    model: &str,
) -> u32 {
    let declared = harness_providers::declared_context_window(provider, model);
    let cross = discovery.cross_provider_context_window(model);
    discovery
        .context_window(provider, model)
        .or_else(|| {
            config
                .providers
                .get(provider)
                .and_then(|over| over.context_window)
        })
        .or_else(|| match (declared, cross) {
            // A declared entry far below the measured maximum is a deployment
            // cap (free-tier 200k vs another provider's 1M): it bounds the send.
            // A near-equal declared entry is a rounded catalog guess, not a cap,
            // so the measured cross-provider value wins.
            (Some(d), Some(c)) if d.saturating_mul(2) <= c => Some(d),
            (Some(d), Some(_c)) => Some(_c),
            (Some(d), None) => Some(d),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        })
        .or_else(|| get_context_window(provider, model))
        .unwrap_or(DEFAULT_CONTEXT_WINDOW)
}

/// The same answer for a caller holding only the config. The cache path comes from
/// `paths.models_cache`, so the lookup is identical; the TTL is irrelevant because this only reads
/// the cache a real fetch already wrote.
pub fn context_window_for(config: &Config, provider: &str, model: &str) -> u32 {
    let discovery = ModelDiscovery::new(
        Some(config.paths.models_cache.clone()),
        0,
        config.providers.clone(),
    );
    context_window(config, &discovery, provider, model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::config::ProviderOverride;

    fn discovery_with(cache: &str) -> (tempfile::TempDir, ModelDiscovery) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("models_cache.json");
        std::fs::write(&path, cache).expect("write the cache");
        (dir, ModelDiscovery::new(Some(path), 24, Default::default()))
    }

    fn config() -> Config {
        Config::default()
    }

    /// The provider's own measurement is the answer, even when the catalog has an opinion.
    #[test]
    fn a_published_window_beats_every_guess() {
        let (_dir, discovery) = discovery_with(
            r#"{"providers":{"openrouter":{"models":["x/y"],"fetched_at":"2999-01-01T00:00:00Z",
                "context_windows":{"x/y":262144}}}}"#,
        );

        assert_eq!(
            context_window(&config(), &discovery, "openrouter", "x/y"),
            262_144
        );
    }

    /// A model nothing can describe falls to the documented default rather than to a model family
    /// it happens to look like, and the operator can raise it without a rebuild.
    #[test]
    fn an_unknown_model_uses_the_config_fallback() {
        let (_dir, discovery) = discovery_with("{}");
        let mut config = config();

        assert_eq!(
            context_window(&config, &discovery, "nvidia", "some/new-model"),
            1_000_000
        );

        config.providers.insert(
            "nvidia".to_string(),
            ProviderOverride {
                context_window: Some(512_000),
                ..Default::default()
            },
        );
        assert_eq!(
            context_window(&config, &discovery, "nvidia", "some/new-model"),
            512_000
        );
    }

    /// The config fallback also corrects a family rule the operator knows better, which is the
    /// whole point of having it.
    #[test]
    fn the_config_fallback_outranks_a_family_guess() {
        let (_dir, discovery) = discovery_with("{}");
        let mut config = config();
        config.providers.insert(
            "nvidia".to_string(),
            ProviderOverride {
                context_window: Some(262_144),
                ..Default::default()
            },
        );

        // The family/unknown default alone would say 1M for an unrecognised model on this provider.
        assert_eq!(
            context_window(&config, &discovery, "nvidia", "vendor/brand-new"),
            262_144
        );
    }

    /// A known model with no published window still gets its family's real window, so the config
    /// fallback does not swallow the cases the catalog already answers correctly.
    #[test]
    fn a_known_family_keeps_its_catalog_window() {
        let (_dir, discovery) = discovery_with("{}");

        assert_eq!(
            context_window(&config(), &discovery, "nvidia", "z-ai/glm-5.3-flash"),
            1_000_000
        );
        assert_eq!(
            context_window(
                &config(),
                &discovery,
                "nvidia",
                "minimaxai/minimax-m3.1-flash"
            ),
            1_000_000
        );
    }

    #[test]
    fn cross_provider_discovery_cache_provides_real_context_window() {
        let (_dir, discovery) = discovery_with(
            r#"{"version":1,"providers":{"openrouter":{"models":["minimaxai/minimax-m3.1-flash"],"fetched_at":"2999-01-01T00:00:00Z","context_windows":{"minimaxai/minimax-m3.1-flash":1048576}}}}"#,
        );

        // Nvidia's own catalogued entry for this model is a stale 1M guess, while the
        // discovery cache carries the measured 1,048,576 from OpenRouter.
        // The declared value is not a cap here (it does not undercut the measurement),
        // so the measured cross-provider value wins.
        assert_eq!(
            context_window(
                &config(),
                &discovery,
                "nvidia",
                "minimaxai/minimax-m3.1-flash"
            ),
            1_048_576
        );
    }

    /// An old cache file — written before windows were stored — must still parse, and simply
    /// contributes nothing rather than poisoning the lookup.
    #[test]
    fn a_cache_without_windows_falls_through_cleanly() {
        let (_dir, discovery) = discovery_with(
            r#"{"providers":{"openrouter":{"models":["x/y"],"fetched_at":"2999-01-01T00:00:00Z"}}}"#,
        );

        assert_eq!(discovery.context_window("openrouter", "x/y"), None);
        assert_eq!(
            context_window(
                &config(),
                &discovery,
                "openrouter",
                "anthropic/claude-3.5-sonnet"
            ),
            200_000
        );
    }

    /// The chosen provider's own deployment cap beats another provider's larger window
    /// for the same model: the Zen free tier serves DeepSeek through 200k while other
    /// providers report the model's 1M capability. Taking the cross-provider maximum
    /// over the cap over-states the window until the provider refuses the request.
    #[test]
    fn this_providers_own_cap_beats_another_providers_larger_window() {
        let (_dir, discovery) = discovery_with(
            r#"{"version":1,"providers":{"opencode":{"models":["deepseek-v4.1-flash-free"],"fetched_at":"2999-01-01T00:00:00Z","context_windows":{"deepseek-v4.1-flash-free":1000000}}}}"#,
        );

        assert_eq!(
            context_window(
                &config(),
                &discovery,
                "opencode-free",
                "deepseek-v4.1-flash-free"
            ),
            200_000,
            "the free route's own 200k cap must win over the 1M cross-provider maximum"
        );
    }
}
