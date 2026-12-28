pub mod antigravity;
pub mod auth;
pub mod capability;
pub mod catalog;
pub mod client;
pub mod codex;
pub mod discovery;
pub mod ip_segment;
pub mod kiro;
pub mod opencode;
pub mod supercode;
pub mod thought_signature;
pub mod tokenharbor;

pub use antigravity::{
    detect_antigravity_credentials, execute_antigravity_completion, extract_bearer_token,
    fetch_antigravity_models, refresh_antigravity_token, resolve_antigravity_email_strict,
    retrieve_antigravity_quota, store_antigravity_credentials, AntigravityCredentials,
    AntigravityModelQuotaInfo, AntigravityQuotaBucket, AntigravityQuotaGroup,
    AntigravityQuotaSummary, QuotaLine, QuotaWindow,
};
pub use auth::{CredentialEntry, CredentialManager, RotationStrategy};
pub use capability::{
    resolve as resolve_capabilities, resolve_default as resolve_default_capabilities,
};
pub use catalog::{
    canonical_provider_key, custom_provider_descriptor, declared_context_window, find_provider,
    get_context_window, get_default_model, get_provider_catalog, is_opencode_agent_route,
    known_provider_ids, resolve_context_window, resolve_descriptor, AuthHeaderFormat,
    ProviderDescriptor, DEFAULT_CONTEXT_WINDOW, DEFAULT_TIMEOUT_SECS,
};
pub use client::{
    build_http_client, build_http_client_pool, shared_http_client, GenericProviderClient,
};
pub use codex::{
    detect_codex_credentials, detect_codex_credentials_in, execute_codex_completion,
    fetch_codex_models, stream_codex_completion, CodexCredentials,
};
pub use discovery::{ModelDiscovery, ModelListing};
pub use opencode::{
    detect_opencode_credentials, detect_opencode_credentials_detailed,
    detect_opencode_credentials_detailed_in, detect_opencode_credentials_in, ensure_compat_tools,
    execute_opencode_completion, fetch_opencode_cli_models, fetch_opencode_model_listing,
    fetch_opencode_models, find_opencode_binary, format_messages_for_opencode,
    get_or_create_opencode_session_id, new_opencode_request_id, new_opencode_session_id,
    normalize_opencode_model, read_opencode_service_info, stream_opencode_completion,
    DetectedOpencodeCredential, DetectedOpencodeCredentials,
};
pub use tokenharbor::{
    allowance_cooldown, fetch_tokenharbor_allowance, fetch_tokenharbor_pool_usage,
    TokenHarborAllowance, TokenHarborPoolUsage,
};
