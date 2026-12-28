//! Shared context-window resolution across CLI, TUI, and GUI.
//!
//! First answer wins: discovery's measured value, the operator override, then the smaller
//! of this provider's catalogued deployment cap and the cross-provider maximum. The cap
//! bounds the maximum so a capped route (the free tier's 200k DeepSeek) is never over-stated
//! by another provider's 1M for the same model.

use harness_core::config::Config;
use harness_providers::{get_context_window, ModelDiscovery, DEFAULT_CONTEXT_WINDOW};

/// The context window for `provider`/`model`.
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

/// The same answer for a caller holding only the config.
pub fn context_window_for(config: &Config, provider: &str, model: &str) -> u32 {
    let discovery = ModelDiscovery::new(
        Some(config.paths.models_cache.clone()),
        0,
        config.providers.clone(),
    );
    context_window(config, &discovery, provider, model)
}
