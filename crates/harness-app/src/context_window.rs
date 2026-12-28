//! Shared context-window resolution across CLI, TUI, and GUI.
//!
//! First answer wins: discovery's measured value, the operator override, this provider's own
//! catalogued deployment cap, then the cross-provider maximum and family rules. The deployment
//! cap precedes the cross-provider maximum so a capped route (the free tier's 200k DeepSeek)
//! is never over-stated by another provider's 1M for the same model.

use harness_core::config::Config;
use harness_providers::{get_context_window, ModelDiscovery, DEFAULT_CONTEXT_WINDOW};

/// The context window for `provider`/`model`.
pub fn context_window(
    config: &Config,
    discovery: &ModelDiscovery,
    provider: &str,
    model: &str,
) -> u32 {
    discovery
        .context_window(provider, model)
        .or_else(|| {
            config
                .providers
                .get(provider)
                .and_then(|over| over.context_window)
        })
        .or_else(|| harness_providers::declared_context_window(provider, model))
        .or_else(|| discovery.cross_provider_context_window(model))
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
