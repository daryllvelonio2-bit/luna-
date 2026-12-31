use serde::{Deserialize, Serialize};

use harness_core::config::ProviderOverride;
use harness_core::HarnessError;

/// Built-in per-request HTTP timeout for provider calls. Overridable per provider through
/// `providers.<id>.timeout_secs` in `~/.luna/config.yaml`.
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;

/// Context window assumed for a model nothing else can describe: no window from the provider's own
/// catalog, no entry in the declared tables, no family the heuristics recognise.
///
/// 1M by operator decision: an unrecognised model (usually a recent release this build predates)
/// must not be folded at a small guessed window. Discovered windows, `providers.<id>.context_window`,
/// declared catalog entries, and recognised-family values still win, so a known smaller model is not
/// overstated; set the provider override for an unknown model known to be smaller.
pub const DEFAULT_CONTEXT_WINDOW: u32 = 1_000_000;

/// Input-token limit every current Gemini model reports (`1 << 20`), pro versions included.
const GEMINI_INPUT_TOKENS: u32 = 1_048_576;

/// The window for `provider`/`model`, from the first source that can speak to it.
///
/// `discovered` is what the provider itself reported for this model (see
/// [`crate::discovery::ModelDiscovery::context_window`]); it is authoritative and wins over every
/// guess below it. The rest is the static catalog, then the model-family heuristics, then
/// [`DEFAULT_CONTEXT_WINDOW`]. The order is the whole point: a number the provider published beats
/// a number this crate inferred.
pub fn resolve_context_window(provider: &str, model: &str, discovered: Option<u32>) -> u32 {
    discovered
        .filter(|window| *window > 0)
        .or_else(|| get_context_window(provider, model))
        .unwrap_or(DEFAULT_CONTEXT_WINDOW)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDescriptor {
    pub id: String,
    pub display_name: String,
    pub default_base_url: String,
    pub models_endpoint: String,
    pub timeout_secs: u64,
    pub auth_header_format: AuthHeaderFormat,
    /// Per-model context window (max tokens). Key = model id, value = max tokens.
    /// If a model isn't listed, the caller should fall back to a sensible default.
    pub context_windows: std::collections::HashMap<String, u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AuthHeaderFormat {
    Bearer,             // Authorization: Bearer <key>
    AnthropicApiKey,    // x-api-key: <key>
    QueryParam(String), // ?key=<key> (e.g. Gemini)
    None,               // Ollama default local
}

fn ctx_windows(map: &[(&str, u32)]) -> std::collections::HashMap<String, u32> {
    map.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

pub fn get_provider_catalog() -> Vec<ProviderDescriptor> {
    vec![
        openai_descriptor(),
        anthropic_descriptor(),
        gemini_descriptor(),
        deepseek_descriptor(),
        groq_descriptor(),
        ollama_descriptor(),
        opencode_descriptor(),
        opencode_cli_descriptor(),
        opencode_free_descriptor(),
        openrouter_descriptor(),
        together_descriptor(),
        mistral_descriptor(),
        codestral_descriptor(),
        nvidia_descriptor(),
        xai_descriptor(),
        zai_descriptor(),
        alibaba_descriptor(),
        moonshot_descriptor(),
        minimax_descriptor(),
        huggingface_descriptor(),
        copilot_descriptor(),
        lmstudio_descriptor(),
        stepfun_descriptor(),
        arcee_descriptor(),
        gmi_descriptor(),
        kilocode_descriptor(),
        ai_gateway_descriptor(),
        custom_descriptor(),
        codex_descriptor(),
        xkiro_descriptor(),
        tokenharbor_descriptor(),
        cline_descriptor(),
        unorouter_descriptor(),
        apmix_descriptor(),
        kiro_cli_descriptor(),
        kiro_descriptor(),
        supercode_descriptor(),
        agy_cli_descriptor(),
        claude_cli_descriptor(),
        codex_cli_descriptor(),
    ]
}

fn openai_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "openai".to_string(),
        display_name: "OpenAI".to_string(),
        default_base_url: "https://api.openai.com/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("gpt-4o", 128_000),
            ("gpt-4o-mini", 128_000),
            ("gpt-4-turbo", 128_000),
            ("gpt-4", 8_192),
            ("gpt-4-32k", 32_768),
            ("gpt-3.5-turbo", 16_385),
            ("gpt-3.5-turbo-16k", 16_385),
            ("o1-preview", 128_000),
            ("o1-mini", 128_000),
            ("o3-mini", 200_000),
        ]),
    }
}

fn anthropic_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "anthropic".to_string(),
        display_name: "Anthropic".to_string(),
        default_base_url: "https://api.anthropic.com/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::AnthropicApiKey,
        context_windows: ctx_windows(&[
            ("claude-3-5-sonnet-20241022", 200_000),
            ("claude-3-5-haiku-20241022", 200_000),
            ("claude-3-opus-20240229", 200_000),
            ("claude-3-sonnet-20240229", 200_000),
            ("claude-3-haiku-20240307", 200_000),
        ]),
    }
}

fn gemini_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "gemini".to_string(),
        display_name: "Google Gemini".to_string(),
        // The generic provider client speaks the OpenAI-compatible protocol. Gemini's native
        // `/models/{model}:generateContent` route uses a different body and URL shape, while
        // the `/openai` route accepts the same chat-completions body as every other provider.
        // Pointing the base at the native namespace produced
        // `POST /v1beta/chat/completions?key=...`, which Google rejects with
        // "Missing or invalid Authorization header".
        default_base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        // The OpenAI-compatible Gemini endpoint authenticates with `Authorization: Bearer …`.
        auth_header_format: AuthHeaderFormat::Bearer,
        // Only the models this harness offers by default are pinned here, both measured from
        // the provider's own catalog; every other Gemini is covered by the family rule, so
        // there is no dead table to rot when Google retires a model.
        context_windows: ctx_windows(&[
            ("gemini-3.5-flash-lite", GEMINI_INPUT_TOKENS),
            ("gemini-3.8-flash", GEMINI_INPUT_TOKENS),
        ]),
    }
}

fn deepseek_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "deepseek".to_string(),
        display_name: "DeepSeek".to_string(),
        default_base_url: "https://api.deepseek.com/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("deepseek-chat", 1_000_000),
            ("deepseek-reasoner", 1_000_000),
            ("deepseek-v4.1-flash", 1_000_000),
            ("deepseek-v4-flash", 1_000_000),
            ("deepseek-coder", 128_000),
        ]),
    }
}

fn groq_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "groq".to_string(),
        display_name: "Groq".to_string(),
        default_base_url: "https://api.groq.com/openai/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("llama-3.3-70b-versatile", 128_000),
            ("llama-3.1-70b-versatile", 128_000),
            ("llama-3.1-8b-instant", 128_000),
            ("mixtral-8x7b-32768", 32_768),
            ("gemma2-9b-it", 8_192),
        ]),
    }
}

fn ollama_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "ollama".to_string(),
        display_name: "Ollama (Local)".to_string(),
        default_base_url: "http://localhost:11434/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::None,
        context_windows: ctx_windows(&[
            ("llama3.2", 128_000),
            ("llama3.1", 128_000),
            ("llama3", 8_192),
            ("mistral", 32_768),
            ("codellama", 16_384),
            ("qwen2.5", 128_000),
            ("phi3", 16_384),
            ("gemma2", 8_192),
        ]),
    }
}

fn opencode_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "opencode".to_string(),
        display_name: "OpenCode (Native)".to_string(),
        default_base_url: "http://127.0.0.1:49374".to_string(),
        models_endpoint: "/api/model".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::None,
        context_windows: ctx_windows(&[
            ("deepseek-v4.1-flash-free", 1_000_000),
            ("opencode/deepseek-v4.1-flash-free", 1_000_000),
            ("glm-5.3-flash-free", 1_000_000),
            ("opencode/glm-5.3-flash-free", 1_000_000),
            ("nemotron-3-ultra-free", 1_000_000),
            ("opencode/nemotron-3-ultra-free", 1_000_000),
            ("nemotron-3.5-lightning-free", 1_000_000),
            ("opencode/nemotron-3.5-lightning-free", 1_000_000),
            ("nemotron-3.5-super-vl-free", 1_000_000),
            ("opencode/nemotron-3.5-super-vl-free", 1_000_000),
            ("mimo-v2.6-flash-free", 1_048_576),
            ("opencode/mimo-v2.6-flash-free", 1_048_576),
            ("muse-ember-1.1-free", 1_048_576),
            ("opencode/muse-ember-1.1-free", 1_048_576),
            ("minimax-m3.1-flash-free", 1_000_000),
            ("opencode/minimax-m3.1-flash-free", 1_000_000),
            ("muse-spark-1.3-contributor-free", 1_048_576),
            ("opencode/muse-spark-1.3-contributor-free", 1_048_576),
            ("muse-spark-1.2-contributor-free", 1_048_576),
            ("opencode/muse-spark-1.2-contributor-free", 1_048_576),
            ("beam-free", 128_000),
            ("opencode/beam-free", 128_000),
            ("big-pickle", 128_000),
            ("opencode/big-pickle", 128_000),
            ("longcat-2.5-preview-free", 128_000),
            ("opencode/longcat-2.5-preview-free", 128_000),
        ]),
    }
}

fn opencode_cli_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "opencode-cli".to_string(),
        display_name: "OpenCode (Headless CLI)".to_string(),
        default_base_url: "https://opencode.ai/zen/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("deepseek-v4.1-flash-free", 1_000_000),
            ("opencode/deepseek-v4.1-flash-free", 1_000_000),
            ("glm-5.3-flash-free", 1_000_000),
            ("opencode/glm-5.3-flash-free", 1_000_000),
            ("nemotron-3-ultra-free", 1_000_000),
            ("opencode/nemotron-3-ultra-free", 1_000_000),
            ("nemotron-3.5-lightning-free", 1_000_000),
            ("opencode/nemotron-3.5-lightning-free", 1_000_000),
            ("nemotron-3.5-super-vl-free", 1_000_000),
            ("opencode/nemotron-3.5-super-vl-free", 1_000_000),
            ("mimo-v2.6-flash-free", 1_048_576),
            ("opencode/mimo-v2.6-flash-free", 1_048_576),
            ("muse-ember-1.1-free", 1_048_576),
            ("opencode/muse-ember-1.1-free", 1_048_576),
            ("minimax-m3.1-flash-free", 1_000_000),
            ("opencode/minimax-m3.1-flash-free", 1_000_000),
            ("muse-spark-1.3-contributor-free", 1_048_576),
            ("opencode/muse-spark-1.3-contributor-free", 1_048_576),
            ("muse-spark-1.2-contributor-free", 1_048_576),
            ("opencode/muse-spark-1.2-contributor-free", 1_048_576),
            ("beam-free", 128_000),
            ("opencode/beam-free", 128_000),
            ("big-pickle", 128_000),
            ("opencode/big-pickle", 128_000),
            ("longcat-2.5-preview-free", 128_000),
            ("opencode/longcat-2.5-preview-free", 128_000),
        ]),
    }
}

/// Direct Zen free-tier route: Luna's own tool loop over `POST /chat/completions`, spending the
/// anonymous `public` free-tier token from the credential pool — the OpenCode account key is
/// only the failover for when that token is retired (throttled). No local
/// daemon and no `opencode run` child — unlike `opencode`/`opencode-cli`, which hand the whole
/// turn to OpenCode's agent. Only the currently-free chat models are declared; windows are the
/// `limit.context` values the Zen `/models` listing publishes. The `opencode/`-prefixed spellings
/// mirror the other OpenCode descriptors so a model ref copied from a daemon/cli session still
/// resolves its window here (the client strips the prefix before sending — Zen rejects it).
fn opencode_free_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "opencode-free".to_string(),
        display_name: "OpenCode (Free Direct)".to_string(),
        default_base_url: "https://opencode.ai/zen/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("deepseek-v4.1-flash-free", 200_000),
            ("opencode/deepseek-v4.1-flash-free", 200_000),
            ("big-pickle", 200_000),
            ("opencode/big-pickle", 200_000),
            ("mimo-v2.6-flash-free", 200_000),
            ("opencode/mimo-v2.6-flash-free", 200_000),
            ("iceman-free", 262_144),
            ("opencode/iceman-free", 262_144),
            ("nemotron-3.5-lightning-free", 262_144),
            ("opencode/nemotron-3.5-lightning-free", 262_144),
            ("flint-v1.1-free", 262_144),
            ("opencode/flint-v1.1-free", 262_144),
            ("nemotron-3.5-super-vl-free", 1_048_576),
            ("opencode/nemotron-3.5-super-vl-free", 1_048_576),
            ("hy4-flash-free", 1_048_576),
            ("opencode/hy4-flash-free", 1_048_576),
            ("muse-ember-1.1-free", 1_048_576),
            ("opencode/muse-ember-1.1-free", 1_048_576),
            ("subq-savant-1.4-free", 4_194_304),
            ("opencode/subq-savant-1.4-free", 4_194_304),
        ]),
    }
}

fn openrouter_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "openrouter".to_string(),
        display_name: "OpenRouter".to_string(),
        default_base_url: "https://openrouter.ai/api/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("deepseek/deepseek-v4.1-flash", 1_000_000),
            ("deepseek/deepseek-v4-flash", 1_000_000),
            ("deepseek/deepseek-v4-pro", 1_000_000),
            ("anthropic/claude-3.5-sonnet", 200_000),
            ("openai/gpt-4o", 128_000),
            ("google/gemini-pro-1.5", 2_000_000),
            ("meta-llama/llama-3.3-70b-instruct", 128_000),
        ]),
    }
}

fn together_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "together".to_string(),
        display_name: "Together AI".to_string(),
        default_base_url: "https://api.together.xyz/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("meta-llama/Llama-3.3-70B-Instruct-Turbo", 128_000),
            ("meta-llama/Llama-3.1-70B-Instruct-Turbo", 128_000),
            ("Qwen/Qwen2.5-72B-Instruct", 128_000),
        ]),
    }
}

fn mistral_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "mistral".to_string(),
        display_name: "Mistral AI".to_string(),
        default_base_url: "https://api.mistral.ai/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("mistral-large-latest", 128_000),
            ("pixtral-large-latest", 128_000),
            ("codestral-latest", 32_768),
            ("ministral-8b-latest", 128_000),
        ]),
    }
}

fn codestral_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "codestral".to_string(),
        display_name: "Mistral Codestral".to_string(),
        default_base_url: "https://codestral.mistral.ai/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[("codestral-latest", 256_000), ("codestral-2501", 256_000)]),
    }
}

fn nvidia_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "nvidia".to_string(),
        display_name: "NVIDIA NIM".to_string(),
        default_base_url: "https://integrate.api.nvidia.com/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("deepseek-ai/deepseek-v4.1-flash", 1_000_000),
            ("deepseek-ai/deepseek-v4-flash", 1_000_000),
            ("deepseek-ai/deepseek-v4-pro", 1_000_000),
            ("minimaxai/minimax-m3.1-flash", 1_000_000),
            ("z-ai/glm-5.3-flash", 1_000_000),
            ("z-ai/glm-4-9b-chat", 1_000_000),
            ("stepfun-ai/step-5-preview", 1_000_000),
            ("nvidia/nemotron-3-ultra", 1_000_000),
            ("nvidia/nemotron-3-ultra-550b-a55b", 1_000_000),
            ("nvidia/nemotron-3.5-lightning-30b-a3b", 1_000_000),
            ("nvidia/nemotron-3.5-super-vl-120b-a12b", 1_000_000),
            ("moonshotai/kimi-k2.6", 262_144),
            ("poolside/laguna-xs-2.1", 262_144),
            ("google/gemma-4-31b-it", 262_144),
            ("meta/llama-guard-4-12b", 163_840),
            ("meta/muse-glimmer-30b", 131_072),
            ("openai/gpt-oss-20b", 131_072),
            ("google/gemma-3-12b-it", 131_072),
            ("google/gemma-3-4b-it", 131_072),
            ("ibm/granite-3.0-8b-instruct", 131_072),
            ("ibm/granite-3.0-3b-a800m-instruct", 131_072),
            ("writer/palmyra-creative-122b", 131_072),
            ("meta/llama-3.1-70b-instruct", 128_000),
            ("meta/llama-3.1-8b-instruct", 128_000),
            ("meta/llama-3.2-11b-vision-instruct", 128_000),
            ("meta/llama-3.2-90b-vision-instruct", 128_000),
            ("microsoft/phi-3-vision-128k-instruct", 128_000),
            ("microsoft/phi-3.5-moe-instruct", 128_000),
            ("mistralai/mistral-large", 128_000),
            ("mistralai/mistral-large-2-instruct", 128_000),
            ("mistralai/mixtral-8x22b-v0.1", 128_000),
            ("nv-mistralai/mistral-nemo-12b-instruct", 128_000),
            ("writer/palmyra-fin-70b-32k", 32_768),
            ("writer/palmyra-med-70b-32k", 32_768),
            ("01-ai/yi-large", 32_768),
            ("databricks/dbrx-instruct", 32_768),
            ("bigcode/starcoder2-15b", 16_384),
            ("deepseek-ai/deepseek-coder-6.7b-instruct", 16_384),
            ("meta/codellama-70b", 16_384),
            ("meta/llama2-70b", 4_096),
        ]),
    }
}

fn xai_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "xai".to_string(),
        display_name: "xAI (Grok)".to_string(),
        default_base_url: "https://api.x.ai/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[("grok-2-latest", 131_072), ("grok-beta", 131_072)]),
    }
}

fn zai_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "zai".to_string(),
        display_name: "Z.AI / GLM".to_string(),
        default_base_url: "https://api.z.ai/api/paas/v4".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("glm-4-plus", 1_000_000),
            ("glm-4-long", 1_000_000),
            ("glm-5.3-flash", 1_000_000),
        ]),
    }
}

fn alibaba_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "alibaba".to_string(),
        display_name: "Alibaba Cloud / Qwen".to_string(),
        default_base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[("qwen-plus", 128_000)]),
    }
}

fn moonshot_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "moonshot".to_string(),
        display_name: "Moonshot / Kimi".to_string(),
        default_base_url: "https://api.moonshot.ai/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[("moonshot-v1-8k", 8_192)]),
    }
}

fn minimax_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "minimax".to_string(),
        display_name: "MiniMax".to_string(),
        default_base_url: "https://api.minimax.io/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("abab6.5s-chat", 245_760),
            // The M2 line is a 200k model family; the M3 line is 1M.
            ("minimax-m2.5", 204_800),
            ("minimax-m2.7", 204_800),
            ("minimax-m3", 1_000_000),
            ("minimax-m3.1-flash", 1_000_000),
        ]),
    }
}

fn huggingface_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "huggingface".to_string(),
        display_name: "Hugging Face".to_string(),
        default_base_url: "https://router.huggingface.co/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[("meta-llama/Llama-3.1-70B-Instruct", 128_000)]),
    }
}

fn copilot_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "copilot".to_string(),
        display_name: "GitHub Models".to_string(),
        default_base_url: "https://models.inference.ai.azure.com".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[("gpt-4o", 128_000)]),
    }
}

fn lmstudio_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "lmstudio".to_string(),
        display_name: "LM Studio (Local)".to_string(),
        default_base_url: "http://127.0.0.1:1234/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: std::collections::HashMap::new(),
    }
}

fn stepfun_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "stepfun".to_string(),
        display_name: "StepFun".to_string(),
        default_base_url: "https://api.stepfun.com/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: std::collections::HashMap::new(),
    }
}

fn arcee_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "arcee".to_string(),
        display_name: "Arcee AI".to_string(),
        default_base_url: "https://api.arcee.ai/api/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: std::collections::HashMap::new(),
    }
}

fn gmi_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "gmi".to_string(),
        display_name: "GMI Cloud".to_string(),
        default_base_url: "https://api.gmi-serving.com/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: std::collections::HashMap::new(),
    }
}

fn kilocode_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "kilocode".to_string(),
        display_name: "Kilo Code".to_string(),
        default_base_url: "https://api.kilo.ai/api/gateway".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: std::collections::HashMap::new(),
    }
}

fn ai_gateway_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "ai-gateway".to_string(),
        display_name: "Vercel AI Gateway".to_string(),
        default_base_url: "https://ai-gateway.vercel.sh/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: std::collections::HashMap::new(),
    }
}

fn custom_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "custom".to_string(),
        display_name: "Custom (OpenAI-compatible)".to_string(),
        default_base_url: "http://localhost:8000/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: std::collections::HashMap::new(),
    }
}

/// The Codex CLI's own backend, reached with the login that CLI already holds.
///
/// The base URL is the ChatGPT backend rather than an OpenAI-compatible `/v1`: this route speaks
/// the Responses protocol (see `crate::codex`), so the descriptor's model list is a fallback for
/// discovery and its context window is the one every model on it reports (272,000) — read off the
/// endpoint, because the `gpt-6-*` slugs carry no family the heuristics recognise and would
/// otherwise fall through to the 1M unknown-model default.
fn codex_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "codex".to_string(),
        display_name: "Codex (ChatGPT login)".to_string(),
        default_base_url: "https://chatgpt.com/backend-api/codex".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("gpt-6-luna", 272_000),
            ("gpt-5.6-luna", 272_000),
            ("gpt-5.6-terra", 272_000),
            ("gpt-reserve", 272_000),
            ("codex-auto-review", 272_000),
        ]),
    }
}

fn xkiro_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "xkiro".to_string(),
        display_name: "xKiro".to_string(),
        default_base_url: "https://api.xkiro.com/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("qwen/qwen3.7-flash:free", 128_000),
            ("qwen/qwen3-coder-plus:free", 128_000),
            ("qwen/qwen3.8-max:free", 128_000),
            ("minimax/minimax-m2.5:free", 128_000),
        ]),
    }
}

fn tokenharbor_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "tokenharbor".to_string(),
        display_name: "TokenHarbor".to_string(),
        default_base_url: "https://tokenharbor.ai/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("deepseek-v4.1-flash:free", 128_000),
            ("deepseek-v4-flash:free", 128_000),
            ("mimo-v2.5:free", 128_000),
            ("qwen3.8-flash:free", 128_000),
        ]),
    }
}

fn cline_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "cline".to_string(),
        display_name: "Cline".to_string(),
        default_base_url: "https://api.cline.bot/api/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("stealth/pixel-canary", 128_000),
            ("stealth/space-bunny-alpha", 128_000),
        ]),
    }
}

fn unorouter_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "unorouter".to_string(),
        display_name: "UnoRouter".to_string(),
        default_base_url: "https://api.unorouter.com/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("deepseek-v4-flash:free", 128_000),
            ("qwen3.8-flash-next:free", 128_000),
        ]),
    }
}

fn apmix_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "apmix".to_string(),
        display_name: "Apmix".to_string(),
        default_base_url: "https://api.apmix.ai/v1".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("deepseek-v4-flash-free", 128_000),
            ("gpt6-luna-free", 128_000),
        ]),
    }
}

fn agy_cli_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "agy-cli".to_string(),
        display_name: "Antigravity CLI".to_string(),
        default_base_url: "agy://local".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::None,
        context_windows: ctx_windows(&[
            ("gemini-4-neon-high", GEMINI_INPUT_TOKENS),
            ("gemini-4-neon-xhigh", GEMINI_INPUT_TOKENS),
            ("gemini-4-neon-medium", GEMINI_INPUT_TOKENS),
            ("gemini-4-neon-low", GEMINI_INPUT_TOKENS),
            ("gemini-4-carbon-medium", GEMINI_INPUT_TOKENS),
            ("gemini-4-carbon-high", GEMINI_INPUT_TOKENS),
            ("gemini-4-carbon-low", GEMINI_INPUT_TOKENS),
            ("gemini-helium-high", GEMINI_INPUT_TOKENS),
            ("gemini-helium-xhigh", GEMINI_INPUT_TOKENS),
            ("gemini-helium-medium", GEMINI_INPUT_TOKENS),
            ("gemini-helium-low", GEMINI_INPUT_TOKENS),
            ("gemini-4-hydrogen-high", GEMINI_INPUT_TOKENS),
            ("gemini-4-hydrogen-xhigh", GEMINI_INPUT_TOKENS),
            ("gemini-4-hydrogen-medium", GEMINI_INPUT_TOKENS),
            ("gemini-4-hydrogen-low", GEMINI_INPUT_TOKENS),
            ("gemini-pro-orchestrator-neon", GEMINI_INPUT_TOKENS),
            ("gemini-pro-orchestrator", GEMINI_INPUT_TOKENS),
            ("claude-opus-5-5-low", 200_000),
            ("claude-opus-5-5-medium", 200_000),
            ("claude-opus-5-5-high", 200_000),
            ("claude-sonnet-5-5-low", 200_000),
            ("claude-sonnet-5-5-medium", 200_000),
            ("claude-sonnet-5-5-high", 200_000),
        ]),
    }
}

fn claude_cli_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "claude-cli".to_string(),
        display_name: "Claude Code CLI".to_string(),
        default_base_url: "claude://local".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::None,
        context_windows: ctx_windows(&[("sonnet", 200_000), ("opus", 200_000), ("haiku", 200_000)]),
    }
}

fn codex_cli_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "codex-cli".to_string(),
        display_name: "Codex CLI".to_string(),
        default_base_url: "codex://local".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::None,
        context_windows: ctx_windows(&[
            ("gpt-5-codex", 200_000),
            ("gpt-5", 200_000),
            ("o3", 200_000),
            ("o4-mini", 200_000),
        ]),
    }
}

fn kiro_cli_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "kiro-cli".to_string(),
        display_name: "Kiro CLI (Local)".to_string(),
        default_base_url: "kiro://local".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::None,
        context_windows: ctx_windows(&[
            ("auto", 1_000_000),
            ("claude-sonnet-4.5", 200_000),
            ("claude-haiku-4.5", 200_000),
            ("deepseek-3.2", 164_000),
            ("minimax-m2.5", 196_000),
            ("minimax-m2.1", 196_000),
            ("glm-5", 200_000),
            ("qwen3-coder-next", 256_000),
        ]),
    }
}

fn kiro_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "kiro".to_string(),
        display_name: "Kiro CLI (Local)".to_string(),
        default_base_url: "kiro://local".to_string(),
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::None,
        context_windows: ctx_windows(&[
            ("auto", 1_000_000),
            ("claude-sonnet-4.5", 200_000),
            ("claude-haiku-4.5", 200_000),
            ("deepseek-3.2", 164_000),
            ("minimax-m2.5", 196_000),
            ("minimax-m2.1", 196_000),
            ("glm-5", 200_000),
            ("qwen3-coder-next", 256_000),
        ]),
    }
}

fn supercode_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: "supercode".to_string(),
        display_name: "Supercode Cloud".to_string(),
        default_base_url: "https://supercode-8w7e.onrender.com".to_string(),
        models_endpoint: "/api/ai/chat".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: ctx_windows(&[
            ("kimi-k3", 256_000),
            ("deepseek-v4-flash", 128_000),
            ("kimi-k2-7-code", 256_000),
            ("kimi-k2-6", 256_000),
            ("minimax-m3", 196_000),
            ("glm-5.2", 200_000),
            ("glm-5.1", 200_000),
            ("mimo-v2.5", 128_000),
            ("hy3", 128_000),
            ("gemini-2.5-flash", 1_000_000),
            ("meta/llama-3.3-70b-instruct", 128_000),
            ("orcarouter/auto", 128_000),
            ("stealth/ox-alpha", 128_000),
        ]),
    }
}

pub fn canonicalize_provider_id(id: &str) -> &str {
    match id.to_lowercase().as_str() {
        "opencode-native" | "opencode-zen" | "opencode-local" | "opencode-agent" => "opencode",
        "opencode-cli" | "opencode-headless" | "opencode-bin" => "opencode-cli",
        "kiro-ai" => "kiro",
        // The Codex CLI's ChatGPT login is a provider of its own, not an OpenAI API key: folding
        // it into `openai` would send a ChatGPT token to api.openai.com.
        "openai-codex" | "codex-cli" | "chatgpt-codex" => "codex",
        _ => id,
    }
}

/// Owned canonical key for a provider id as it may appear in a credential store, a config map,
/// or a rendered menu label.
///
/// Unlike [`canonicalize_provider_id`] (which borrows the caller's string and only folds known
/// aliases), this also repairs the junk keys older builds wrote into `credentials.json` —
/// `opencode) [connected]`, `tokenharbor) [connected]` — by stripping a trailing `[connected]`
/// marker and stray closing parens and lowercasing. It is the one key every store lookup,
/// picker gate, and discovery cache entry should agree on, so one account cannot surface as
/// several providers.
pub fn canonical_provider_key(id: &str) -> String {
    let mut cleaned = id.trim().to_lowercase();
    loop {
        let before = cleaned.len();
        cleaned = cleaned
            .trim_end()
            .strip_suffix("[connected]")
            .map(str::trim_end)
            .unwrap_or(&cleaned)
            .trim_end_matches(')')
            .trim()
            .to_string();
        if cleaned.len() == before {
            break;
        }
    }
    match cleaned.as_str() {
        "opencode-native" | "opencode-zen" | "opencode-local" | "opencode-agent" => {
            "opencode".to_string()
        }
        "opencode-cli" | "opencode-headless" | "opencode-bin" => "opencode-cli".to_string(),
        "kiro-ai" => "kiro".to_string(),
        "openai-codex" | "codex-cli" | "chatgpt-codex" => "codex".to_string(),
        _ => cleaned,
    }
}

/// Whether `id` reaches a model through OpenCode's own agent loop (the native daemon or
/// `opencode run`) rather than a direct API call.
///
/// The client diverts every `opencode*` provider id to those routes, so the guard is the
/// same prefix check on the canonical key. Callers use it where *defaulting* a background
/// job (context compaction) onto the session's provider would silently hand the job to
/// OpenCode's build agent — a route that ignores Luna's tools and `CompletionOptions`,
/// answers summaries with whatever its own loop produces, and reports its internal prompt
/// size as usage. An explicit user pick of an OpenCode model for such a job is still honored
/// by the pickers that offer it; this only stops the *defaults*.
pub fn is_opencode_agent_route(id: &str) -> bool {
    // The id test lives in harness-core so the agent loop can exclude these routes from
    // automatic folding with the same definition the catalog uses to not default background
    // jobs onto them.
    harness_core::is_opencode_agent_route_id(id)
}

/// Whether `id`'s route is known to cache a stable prompt prefix.
///
/// This sits beside the descriptors instead of inside the capability resolver on purpose: a
/// provider that reports cache hits but is missing from a second hand-kept list is exactly how
/// the `cache` flag drifts out of step with the ledger. Adding a route should mean editing the
/// catalog, not the catalog *and* a list somewhere else. Aliases are folded through
/// [`canonicalize_provider_id`].
///
/// Anthropic is deliberately absent even though the model family caches: this crate reaches it
/// through the provider's OpenAI-compatible route, which documents prompt caching as unsupported
/// ("it is supported in the Anthropic SDKs"). Claiming it would light up a capability the wire
/// cannot deliver. Making it true means a native `/v1/messages` path with cache breakpoints,
/// which is a different piece of work than a flag.
pub fn route_caches_prompt_prefix(id: &str) -> bool {
    matches!(
        canonicalize_provider_id(id).to_lowercase().as_str(),
        "openai"
            | "copilot"
            | "gemini"
            | "deepseek"
            | "codex"
            | "supercode"
            | "opencode"
            | "opencode-cli"
    )
}

pub fn find_provider(id: &str) -> Option<ProviderDescriptor> {
    let canonical = canonical_provider_key(id);
    get_provider_catalog()
        .into_iter()
        .find(|p| canonical_provider_key(&p.id) == canonical)
}

/// Every provider id the catalog knows, for error messages.
pub fn known_provider_ids() -> Vec<String> {
    get_provider_catalog().into_iter().map(|p| p.id).collect()
}

/// Create a descriptor for a custom OpenAI-compatible provider with a user-defined name and base URL.
pub fn custom_provider_descriptor(id: &str, base_url: &str) -> ProviderDescriptor {
    ProviderDescriptor {
        id: id.to_string(),
        display_name: format!("Custom ({id})"),
        default_base_url: if base_url.is_empty() {
            "http://localhost:8000/v1".to_string()
        } else {
            base_url.to_string()
        },
        models_endpoint: "/models".to_string(),
        timeout_secs: DEFAULT_TIMEOUT_SECS,
        auth_header_format: AuthHeaderFormat::Bearer,
        context_windows: std::collections::HashMap::new(),
    }
}

/// Whether `id` (with optional configured `base_url`) matches the removed legacy Antigravity
/// direct HTTP provider (`https://daily-cloudcode-pa.googleapis.com/v1internal`).
///
/// Older `config.yaml` files kept that entry after the built-in provider was removed; without
/// this guard it falls through to the generic OpenAI `/chat/completions` client and fails with
/// a Google HTML 404 for `/v1internal/chat/completions`.
pub fn is_removed_legacy_provider(id: &str, base_url: Option<&str>) -> bool {
    if !canonical_provider_key(id).eq_ignore_ascii_case("antigravity") {
        return false;
    }
    match base_url.map(str::trim).filter(|u| !u.is_empty()) {
        None => true,
        Some(url) => url
            .to_ascii_lowercase()
            .contains("cloudcode-pa.googleapis.com"),
    }
}

/// The catalog entry for `id` with the user's `providers.<id>.*` config applied.
///
/// An unknown id is an error instead of a silent fallback to another vendor: a typo in
/// `model.provider` used to send the request — and the API key — to OpenAI's base URL. Provider
/// ids stay case-insensitive, as `find_provider` has always treated them.
pub fn resolve_descriptor(
    id: &str,
    overrides: Option<&ProviderOverride>,
) -> Result<ProviderDescriptor, HarnessError> {
    if is_removed_legacy_provider(id, overrides.and_then(|o| o.base_url.as_deref())) {
        return Err(HarnessError::ConfigurationError(format!(
            "provider '{}' was removed (use 'agy-cli' for Antigravity CLI instead); remove the legacy 'providers.antigravity' entry from config.yaml",
            id
        )));
    }
    let mut descriptor = match find_provider(id) {
        Some(d) => d,
        None if overrides.is_some_and(|o| o.base_url.is_some()) => {
            let base_url = overrides.and_then(|o| o.base_url.as_deref()).unwrap_or("");
            custom_provider_descriptor(id, base_url)
        }
        None => {
            return Err(HarnessError::ConfigurationError(format!(
                "unknown provider '{}': known providers are {}",
                id,
                known_provider_ids().join(", ")
            )));
        }
    };

    if let Some(overrides) = overrides {
        if let Some(base_url) = &overrides.base_url {
            descriptor.default_base_url = base_url.clone();
        }
        if let Some(models_endpoint) = &overrides.models_endpoint {
            descriptor.models_endpoint = models_endpoint.clone();
        }
        if let Some(timeout_secs) = overrides.timeout_secs {
            descriptor.timeout_secs = timeout_secs;
        }
    }

    Ok(descriptor)
}

/// Returns the conventional default model for a given provider.
pub fn get_default_model(provider: &str) -> &'static str {
    match canonical_provider_key(provider).as_str() {
        "supercode" => "kimi-k3",
        "nvidia" => "deepseek-ai/deepseek-v4.1-flash",
        "deepseek" => "deepseek-chat",
        "anthropic" => "claude-3-5-sonnet-20241022",
        "gemini" => "gemini-3.5-flash-lite",
        "groq" => "llama-3.3-70b-versatile",
        "ollama" => "llama3.2",
        "openrouter" => "anthropic/claude-3.5-sonnet",
        "together" => "meta-llama/Llama-3-70b-chat-hf",
        "mistral" => "mistral-large-latest",
        "xai" => "grok-2-latest",
        "zai" => "glm-4-plus",
        "alibaba" => "qwen-plus",
        "moonshot" => "moonshot-v1-8k",
        "minimax" => "abab6.5s-chat",
        "huggingface" => "meta-llama/Llama-3.1-70B-Instruct",
        "copilot" => "gpt-4o",
        "openai" => "gpt-4o",
        "codex" => "gpt-5.6-luna",
        "opencode" | "opencode-zen" => "deepseek-v4.1-flash-free",
        "opencode-cli" => "opencode/deepseek-v4.1-flash-free",
        "opencode-free" => "deepseek-v4.1-flash-free",
        _ => "default",
    }
}

/// Get the context window for a provider+model combination.
/// Resolves hierarchically:
/// 1. Exact or leaf match in the provider's declared context_windows
/// 2. Cross-provider catalog lookup
/// 3. Universal model family architecture heuristics (DeepSeek V4 = 1M, Gemini = 1M/2M, Claude = 200k)
pub fn get_context_window(provider: &str, model: &str) -> Option<u32> {
    let model_lower = model.to_lowercase();
    let model_trimmed = model_lower.trim();

    // 1. Direct match or leaf match in the chosen provider descriptor
    if let Some(window) = declared_context_window(provider, model_trimmed) {
        return Some(window);
    }

    // 2. Cross-provider catalog lookup.
    //
    // A provider's entry is that provider's DEPLOYMENT of the model, which may cap it lower than
    // the model allows (an aggregator serving a 1M model through a 196k window, the Zen free
    // tier's 200k DeepSeek). Step 1 already returned the chosen provider's own cap when it
    // declares this model, so reaching here means the deployment is undeclared and the largest
    // window any provider publishes is the model's own capability — the best available bound.
    // The chosen provider's cap still wins whenever step 1 can speak.
    let leaf = model_trimmed.rsplit('/').next().unwrap_or(model_trimmed);
    if let Some(window) = cross_provider_context_window(model_trimmed, leaf) {
        return Some(window);
    }

    // 3. Known architectural model families & token heuristics (matching Shiina model_metadata)
    family_context_window(leaf)
}

/// Step 1: an exact or leaf match in `provider`'s declared context windows.
///
/// This is the provider's own deployment cap for the model — the number the send path must
/// honour even when another provider serves the same model through a larger window.
pub fn declared_context_window(provider: &str, model_trimmed: &str) -> Option<u32> {
    let desc = find_provider(provider)?;
    for (k, v) in &desc.context_windows {
        if k.eq_ignore_ascii_case(model_trimmed) {
            return Some(*v);
        }
    }
    let leaf = model_trimmed.rsplit('/').next().unwrap_or(model_trimmed);
    for (k, v) in &desc.context_windows {
        let k_leaf = k.rsplit('/').next().unwrap_or(k);
        if k.eq_ignore_ascii_case(leaf) || k_leaf.eq_ignore_ascii_case(leaf) {
            return Some(*v);
        }
    }
    None
}

/// Step 2: the largest window any provider publishes for this model.
fn cross_provider_context_window(model_trimmed: &str, leaf: &str) -> Option<u32> {
    let mut cross_provider: Option<u32> = None;
    for desc in get_provider_catalog() {
        for (k, v) in &desc.context_windows {
            let k_leaf = k.rsplit('/').next().unwrap_or(k);
            if k.eq_ignore_ascii_case(model_trimmed) || k_leaf.eq_ignore_ascii_case(leaf) {
                cross_provider = Some(cross_provider.map_or(*v, |current| current.max(*v)));
            }
        }
    }
    cross_provider
}

/// Step 3: model-family architecture heuristics, and the 1M unknown-model default.
fn family_context_window(leaf: &str) -> Option<u32> {
    // DeepSeek family (V4 = 1M, V3/R1 = 128k)
    if leaf.contains("deepseek") {
        if leaf.contains("v4") || leaf.contains("flash") || leaf.contains("chat") {
            return Some(1_000_000);
        }
        return Some(128_000);
    }

    // Gemini family. Every current Gemini reports 1,048,576 input tokens, pro included — the old
    // 2M figure belongs to gemini-1.5-pro and claiming it for a 2.5/3.x pro over-states the window
    // by 2x, which is the direction that fails a turn instead of folding it early.
    if leaf.contains("gemini") {
        return Some(GEMINI_INPUT_TOKENS);
    }

    // Gemma, served by the same endpoint and measured at 262,144.
    if leaf.contains("gemma") {
        return Some(262_144);
    }

    // Claude family
    if leaf.contains("claude") {
        return Some(200_000);
    }

    // GLM family (GLM-4 / GLM-5, z-ai/glm-5.3-flash, etc.) is 1,000,000 (1M tokens)
    if leaf.contains("glm") {
        return Some(1_000_000);
    }

    // StepFun family is 1,000,000 (1M tokens)
    if leaf.contains("step-") || leaf.contains("stepfun") {
        return Some(1_000_000);
    }

    // Llama 3 / GPT-4o / Grok / Qwen / Mistral
    if leaf.contains("gpt-4o")
        || leaf.contains("o1")
        || leaf.contains("o3")
        || leaf.contains("llama-3")
        || leaf.contains("llama3")
        || leaf.contains("llama-4")
        || leaf.contains("grok")
        || leaf.contains("qwen")
        || leaf.contains("mistral")
        || leaf.contains("codestral")
    {
        return Some(128_000);
    }

    if leaf.contains("kimi") || leaf.contains("moonshot") {
        return Some(1_000_000);
    }

    // MiniMax M3 and M3.1 are 1M-context models; the older M2 line is 200k. The provider's own
    // deployment may cap lower (nvidia serves M3.1 at 262k), and the provider descriptor wins.
    if leaf.contains("minimax") {
        if leaf.contains("m3") {
            return Some(1_000_000);
        }
        return Some(245_760);
    }

    Some(DEFAULT_CONTEXT_WINDOW)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every model on the Codex route reports the same 272k window, and none of the slugs carries
    /// a family the heuristics know — without the descriptor entry `gpt-6-luna` folds at 128k.
    #[test]
    fn the_codex_route_reports_its_models_full_window() {
        for model in [
            "gpt-6-luna",
            "gpt-5.6-luna",
            "gpt-5.6-terra",
            "gpt-reserve",
            "codex-auto-review",
        ] {
            assert_eq!(
                get_context_window("codex", model),
                Some(272_000),
                "{model} is a 272k model on this route"
            );
        }
        assert_eq!(get_default_model("codex"), "gpt-5.6-luna");
        assert!(route_caches_prompt_prefix("codex"));
        // The old alias pointed a ChatGPT login at api.openai.com, which would reject it.
        assert_eq!(canonicalize_provider_id("openai-codex"), "codex");
        assert_eq!(find_provider("openai-codex").unwrap().id, "codex");
    }

    #[test]
    fn canonical_key_folds_aliases_and_repairs_junk_store_keys() {
        // Aliases from older import paths are the same pool as their canonical id.
        assert_eq!(canonical_provider_key("opencode-zen"), "opencode");
        assert_eq!(canonical_provider_key("OpenCode-Agent"), "opencode");
        assert_eq!(canonical_provider_key("opencode-local"), "opencode");
        assert_eq!(canonical_provider_key("opencode-bin"), "opencode-cli");
        assert_eq!(canonical_provider_key("kiro-ai"), "kiro");
        // Junk keys an older menu-label parser wrote into the credential store itself.
        assert_eq!(canonical_provider_key("opencode) [connected]"), "opencode");
        assert_eq!(
            canonical_provider_key("tokenharbor) [connected]"),
            "tokenharbor"
        );
        // Non-aliases are only normalized, never invented or dropped.
        assert_eq!(canonical_provider_key("CoArena"), "coarena");
        // The picker default follows the folded id, not the raw alias.
        assert_eq!(
            get_default_model("opencode-zen"),
            "deepseek-v4.1-flash-free"
        );
        assert_eq!(
            get_default_model("opencode-bin"),
            "opencode/deepseek-v4.1-flash-free"
        );
        assert_eq!(find_provider("opencode-agent").unwrap().id, "opencode");
    }

    #[test]
    fn opencode_free_is_a_direct_zen_route_not_an_agent_route() {
        let descriptor = find_provider("opencode-free").expect("free direct descriptor");
        assert_eq!(descriptor.id, "opencode-free");
        assert_eq!(
            descriptor.default_base_url, "https://opencode.ai/zen/v1",
            "the direct route talks to Zen, never to the loopback daemon"
        );
        assert!(matches!(
            descriptor.auth_header_format,
            AuthHeaderFormat::Bearer
        ));
        assert_eq!(
            get_default_model("opencode-free"),
            "deepseek-v4.1-flash-free"
        );
        // Direct API: compaction may default onto it, unlike the daemon/cli agent routes.
        assert!(!is_opencode_agent_route("opencode-free"));
        assert!(is_opencode_agent_route("opencode"));
        assert!(is_opencode_agent_route("opencode-cli"));
        // Only free models are declared, under both spellings.
        assert_eq!(
            get_context_window("opencode-free", "deepseek-v4.1-flash-free"),
            Some(200_000)
        );
        assert_eq!(
            get_context_window("opencode-free", "opencode/big-pickle"),
            Some(200_000)
        );
    }

    #[test]
    fn gemini_uses_its_openai_compatible_bearer_route() {
        let descriptor = find_provider("gemini").expect("Gemini is a built-in provider");
        assert_eq!(
            descriptor.default_base_url,
            "https://generativelanguage.googleapis.com/v1beta/openai"
        );
        assert!(matches!(
            descriptor.auth_header_format,
            AuthHeaderFormat::Bearer
        ));
        assert_eq!(get_default_model("gemini"), "gemini-3.5-flash-lite");
    }

    #[test]
    fn removed_legacy_antigravity_endpoint_is_rejected() {
        let legacy = ProviderOverride {
            base_url: Some("https://daily-cloudcode-pa.googleapis.com/v1internal".to_string()),
            models_endpoint: Some("/fetchAvailableModels".to_string()),
            timeout_secs: None,
            context_window: None,
        };
        let err = resolve_descriptor("antigravity", Some(&legacy))
            .expect_err("legacy antigravity v1internal endpoint must not resolve as custom");
        assert!(err.to_string().contains("agy-cli"), "got: {err}");
        assert!(is_removed_legacy_provider("antigravity", None));
        assert!(!is_removed_legacy_provider(
            "antigravity",
            Some("https://my-proxy.example/v1")
        ));
    }

    #[test]
    fn custom_provider_resolves_when_base_url_is_supplied() {
        let ov = ProviderOverride {
            base_url: Some("https://my-custom.ai/v1".to_string()),
            models_endpoint: None,
            timeout_secs: None,
            context_window: None,
        };
        let desc = resolve_descriptor("coarena", Some(&ov)).expect("resolves custom provider");
        assert_eq!(desc.id, "coarena");
        assert_eq!(desc.display_name, "Custom (coarena)");
        assert_eq!(desc.default_base_url, "https://my-custom.ai/v1");
        assert_eq!(desc.models_endpoint, "/models");
    }

    #[test]
    fn minimax_m3_is_a_million_token_model() {
        assert_eq!(
            get_context_window("openrouter", "minimax/minimax-m3"),
            Some(1_000_000)
        );
        assert_eq!(
            get_context_window("openrouter", "minimax/minimax-m3.1-flash"),
            Some(1_000_000)
        );
        assert_eq!(
            get_context_window("nvidia", "minimaxai/minimax-m3.1-flash"),
            Some(1_000_000)
        );
        // The older M2 line stays at its own window.
        assert_eq!(get_context_window("minimax", "minimax-m2.5"), Some(204_800));
    }

    #[test]
    fn test_context_window_1m_models() {
        assert_eq!(
            get_context_window("nvidia", "z-ai/glm-5.3-flash"),
            Some(1_000_000)
        );
        assert_eq!(
            get_context_window("nvidia", "stepfun-ai/step-5-preview"),
            Some(1_000_000)
        );
        assert_eq!(get_context_window("zai", "glm-4-plus"), Some(1_000_000));
        assert_eq!(get_context_window("other", "glm-4-long"), Some(1_000_000));
        assert_eq!(get_context_window("other", "step-2"), Some(1_000_000));
    }

    #[test]
    fn an_unknown_model_defaults_to_a_1m_window() {
        assert_eq!(DEFAULT_CONTEXT_WINDOW, 1_000_000);
        assert_eq!(
            get_context_window("some-custom-provider", "some/new-house-model"),
            Some(1_000_000)
        );
        assert_eq!(
            resolve_context_window("some-custom-provider", "some/new-house-model", None),
            1_000_000
        );
        // A window the provider published still wins over the default.
        assert_eq!(
            resolve_context_window(
                "some-custom-provider",
                "some/new-house-model",
                Some(262_144)
            ),
            262_144
        );
    }
}
