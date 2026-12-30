use super::*;

fn client_for(provider_id: &str, base_url: &str) -> GenericProviderClient {
    let dir = std::env::temp_dir().join(format!(
        "luna-thought-signature-{}-{}",
        provider_id,
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    GenericProviderClient {
        provider_id: provider_id.to_string(),
        base_url: base_url.to_string(),
        auth_format: AuthHeaderFormat::Bearer,
        cred_manager: CredentialManager::new(Some(dir.join("credentials.json"))).expect("creds"),
        discovery: Arc::new(ModelDiscovery::new(
            Some(dir.join("models_cache.json")),
            24,
            Default::default(),
        )),
        http_client: build_http_client(600).expect("http client"),
        default_model: "test-model".to_string(),
        session_id: None,
        ip_store: None,
        on_quota_hit: None,
        image_fallback: None,
        images_must_be_described: std::sync::atomic::AtomicBool::new(false),
        image_descriptions: std::sync::Mutex::new(std::collections::HashMap::new()),
    }
}

fn assistant_call(signature: Option<&str>) -> Message {
    Message {
        role: Role::Assistant,
        content: None,
        reasoning: None,
        tool_calls: vec![ToolCall {
            id: "call_1".to_string(),
            name: "list_files".to_string(),
            arguments: json!({ "path": "." }),
            signature: signature.map(|s| s.to_string()),
        }],
        tool_result: None,
        usage: None,
    }
}

fn first_tool_call(messages: &serde_json::Value) -> serde_json::Value {
    messages
        .as_array()
        .expect("message list")
        .iter()
        .find_map(|m| m.get("tool_calls").and_then(|t| t.as_array()))
        .and_then(|calls| calls.first().cloned())
        .expect("a serialized tool call")
}

/// The whole point of the fix: the signature Gemini issued on the OpenAI-compatible route is
/// replayed beside the same call, in the extension that route documents.
#[test]
fn a_mid_line_data_url_is_lifted_and_the_words_around_it_stay_prose() {
    let content = serialize_content_with_images(
        "user",
        "what is in this image data:image/png;base64,iVBORw0KGgo exactly",
    );
    let parts = content.as_array().expect("multimodal array");
    let kinds: Vec<&str> = parts.iter().map(|p| p["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, vec!["text", "image_url", "text"]);
    assert_eq!(parts[0]["text"], "what is in this image");
    assert_eq!(
        parts[1]["image_url"]["url"],
        "data:image/png;base64,iVBORw0KGgo"
    );
    assert_eq!(parts[2]["text"], "exactly");
}

/// The clipboard path appends the URL as its own line; that shape must keep working.
#[test]
fn a_line_starting_with_a_data_url_is_lifted() {
    let content =
        serialize_content_with_images("user", "describe it\n\ndata:image/jpeg;base64,QUJD");
    let parts = content.as_array().expect("multimodal array");
    let kinds: Vec<&str> = parts.iter().map(|p| p["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, vec!["text", "image_url"]);
    assert_eq!(parts[1]["image_url"]["url"], "data:image/jpeg;base64,QUJD");
}

/// Several data URLs on one line are all lifted — the scan resumes after each URL instead
/// of stopping at the first.
#[test]
fn multiple_data_urls_on_one_line_are_all_lifted() {
    let content = serialize_content_with_images(
        "user",
        "two shots data:image/png;base64,AAAA and data:image/jpeg;base64,BBBB done",
    );
    let parts = content.as_array().expect("multimodal array");
    let kinds: Vec<&str> = parts.iter().map(|p| p["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        vec!["text", "image_url", "text", "image_url", "text"]
    );
    assert_eq!(parts[0]["text"], "two shots");
    assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,AAAA");
    assert_eq!(parts[2]["text"], "and");
    assert_eq!(parts[3]["image_url"]["url"], "data:image/jpeg;base64,BBBB");
    assert_eq!(parts[4]["text"], "done");
}

#[test]
fn a_data_url_mention_in_system_role_stays_plain_text() {
    let content = serialize_content_with_images("system", "sent data:image/png;base64,QUJD once");
    assert!(content.is_string(), "system turns are never multimodal");
}

#[test]
fn prose_without_base64_marker_is_not_lifted() {
    let content = serialize_content_with_images("user", "the spec data:image/png draft");
    assert!(content.is_string());
}

/// Images are always sent now: a model that cannot decode one is caught by the fallback in
/// `complete`, not by dropping the pixels before the request is made.
#[test]
fn an_image_is_lifted_for_every_model() {
    let content = serialize_content_with_images("user", "what is this\ndata:image/png;base64,AAAA");
    let parts = content.as_array().expect("multimodal array");
    let kinds: Vec<&str> = parts.iter().map(|p| p["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, vec!["text", "image_url"]);
    assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,AAAA");
}

#[test]
fn an_image_reaches_the_request_body_even_for_a_named_text_only_model() {
    let client = client_for("deepseek", "https://api.deepseek.com/v1");
    let body = client.serialize_messages(
        &[Message::user("look at this\ndata:image/png;base64,AAAA")],
        "deepseek-chat",
    );
    assert!(
        body.to_string().contains("\"type\":\"image_url\""),
        "the image part is in the body: {body}"
    );
}

#[test]
fn a_rejection_for_carrying_an_image_is_recognized() {
    let provider_error = |message: &str| HarnessError::ProviderError {
        provider: "nvidia".to_string(),
        message: message.to_string(),
    };
    assert!(is_image_rejection(&provider_error(
        "400 invalid request: content of type image_url is not supported"
    )));
    assert!(is_image_rejection(&provider_error(
        "Unable to process input image"
    )));
    assert!(is_image_rejection(&provider_error(
        "the model does not support image input"
    )));
    // A rate limit or an unrelated 500 must not trigger a description round trip.
    assert!(!is_image_rejection(&provider_error(
        "429 rate limit exceeded"
    )));
    assert!(!is_image_rejection(&provider_error(
        "500 internal server error"
    )));
}

#[test]
fn a_description_replaces_the_image_and_keeps_the_words_around_it() {
    let url = "data:image/png;base64,AAAA";
    let mut cache = std::collections::HashMap::new();
    cache.insert(hash_url(url), "a red square".to_string());
    let rewritten = replace_data_urls(
        &format!("look at this {url} please"),
        "image described by nvidia/vl",
        &cache,
    );
    assert!(!rewritten.contains("data:image/"), "{rewritten}");
    assert!(rewritten.contains("a red square"), "{rewritten}");
    assert!(rewritten.contains("look at this"), "{rewritten}");
    assert!(rewritten.contains("please"), "{rewritten}");
}

#[test]
fn an_undescribed_image_still_names_itself_in_the_request() {
    let rewritten = replace_data_urls(
        "look at data:image/png;base64,AAAA",
        "image",
        &std::collections::HashMap::new(),
    );
    assert!(rewritten.contains(IMAGE_UNDESCRIBED_NOTE), "{rewritten}");
    assert!(!rewritten.contains("data:image/"), "{rewritten}");
}

#[test]
fn a_vision_model_request_still_carries_the_image_part() {
    let client = client_for("openai", "https://api.openai.com/v1");
    let body = client.serialize_messages(
        &[Message::user("look at this\ndata:image/png;base64,AAAA")],
        "gpt-4o",
    );
    assert!(body.to_string().contains("image_url"));
}

/// All three reasoning wire shapes Zen/free gateways use (probed live): plaintext
/// `reasoning_content`, plaintext `reasoning_details` blocks, and encrypted
/// `reasoning_details`, which must surface as ThinkingEncrypted — never as the
/// ciphertext text itself.
#[test]
fn reasoning_details_all_three_wire_shapes_are_read() {
    fn events(delta: serde_json::Value) -> Vec<StreamEvent> {
        delta_events(&json!({"choices": [{"delta": delta}]}))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .expect("no error events")
    }

    let plain = events(json!({"reasoning_content": "thinking aloud"}));
    assert_eq!(
        plain,
        vec![StreamEvent::ReasoningDelta("thinking aloud".into())]
    );

    let detailed = events(json!({
        "reasoning_details": [
            {"type": "reasoning.text", "text": "step one"},
            {"type": "reasoning.summary", "summary": [{"type": "summary_text", "text": "step two"}]},
        ]
    }));
    assert_eq!(
        detailed,
        vec![
            StreamEvent::ReasoningDelta("step one".into()),
            StreamEvent::ReasoningDelta("step two".into()),
        ]
    );

    let encrypted = events(json!({
        "reasoning_details": [
            {"type": "reasoning.encrypted", "data": "ciphertext-that-must-never-render"}
        ]
    }));
    assert_eq!(encrypted, vec![StreamEvent::ThinkingEncrypted]);

    // Mixed: plaintext present, so no encrypted marker is needed.
    let mixed = events(json!({
        "reasoning_details": [
            {"type": "reasoning.text", "text": "visible thought"},
            {"type": "reasoning.encrypted", "data": "ciphertext"},
        ]
    }));
    assert_eq!(
        mixed,
        vec![StreamEvent::ReasoningDelta("visible thought".into())]
    );
}

/// A cache read is reported in two shapes and both are read: the OpenAI shape nests it under
/// `prompt_tokens_details`, Anthropic puts `cache_read_input_tokens` beside the other counts.
#[test]
fn a_cache_read_is_read_from_either_usage_shape() {
    fn usage_from_chunk(chunk: &serde_json::Value) -> TokenUsage {
        delta_events(chunk)
            .into_iter()
            .find_map(|event| match event {
                Ok(StreamEvent::Completed {
                    usage: Some(usage), ..
                }) => Some(usage),
                _ => None,
            })
            .expect("a usage event")
    }

    let openai = usage_from_chunk(&json!({
        "usage": {
            "prompt_tokens": 1000,
            "completion_tokens": 5,
            "total_tokens": 1005,
            "prompt_tokens_details": { "cached_tokens": 896 }
        }
    }));
    assert_eq!(openai.cached_tokens, 896);
    assert_eq!(openai.prompt_tokens, 1000);

    let anthropic = usage_from_chunk(&json!({
        "usage": {
            "prompt_tokens": 1000,
            "completion_tokens": 5,
            "total_tokens": 1005,
            "cache_read_input_tokens": 640
        }
    }));
    assert_eq!(anthropic.cached_tokens, 640);
    assert_eq!(
        anthropic.prompt_tokens, 1_640,
        "Anthropic reports the cache read beside the input, so the prompt is their sum"
    );
    assert_eq!(anthropic.total_tokens, 1_645);

    // A provider that says nothing about caching is not credited with a hit.
    let silent = usage_from_chunk(&json!({
        "usage": { "prompt_tokens": 7, "completion_tokens": 1, "total_tokens": 8 }
    }));
    assert_eq!(silent.cached_tokens, 0);
}

/// APmix (Hy4.1 Flash Free) sends the real tool name once, then `name:""` on
/// every argument fragment (probed live 2026-12-30). The empty fragments must
/// become `None` so the accumulator keeps the name instead of erasing it.
#[test]
fn an_empty_tool_name_fragment_becomes_none_not_an_overwrite() {
    fn tool_event(chunk: &serde_json::Value) -> (Option<String>, Option<String>, Option<String>) {
        delta_events(chunk)
            .into_iter()
            .filter_map(|event| match event {
                Ok(StreamEvent::ToolCallDelta {
                    id,
                    name,
                    arguments_delta,
                    ..
                }) => Some((id, name, arguments_delta)),
                _ => None,
            })
            .next()
            .expect("a tool-call delta")
    }

    let header = tool_event(&json!({
        "choices": [{"delta": {"tool_calls": [{
            "id": "chatcmpl-tool-1", "type": "function", "index": 0,
            "function": {"name": "read_file", "arguments": ""}
        }]}}]
    }));
    assert_eq!(header.0.as_deref(), Some("chatcmpl-tool-1"));
    assert_eq!(header.1.as_deref(), Some("read_file"));

    let fragment = tool_event(&json!({
        "choices": [{"delta": {"tool_calls": [{
            "index": 0,
            "function": {"name": "", "arguments": "{\"id\": \"rust-agent-harness\"}"}
        }]}}]
    }));
    assert_eq!(fragment.0, None, "no id on a fragment stays None");
    assert_eq!(
        fragment.1, None,
        "an empty name must not overwrite the header name"
    );
    assert_eq!(
        fragment.2.as_deref(),
        Some("{\"id\": \"rust-agent-harness\"}")
    );
}

#[test]
fn the_client_reports_the_capabilities_of_its_resolved_model() {
    let mut client = client_for("openai", "https://api.openai.com/v1");
    client.default_model = "gpt-4o".to_string();
    let caps = client.capabilities();
    assert!(caps.vision && caps.tool_use);

    client.default_model = "meta/llama-guard-4-12b".to_string();
    assert!(!client.capabilities().tool_use);
}

#[test]
fn a_gemini_signature_is_replayed_on_the_openai_compatible_route() {
    let client = client_for(
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    );
    let messages =
        client.serialize_messages(&[assistant_call(Some("sig-abc"))], "gemini-3.5-flash-lite");

    assert_eq!(
        first_tool_call(&messages)["extra_content"]["google"]["thought_signature"],
        json!("sig-abc")
    );
}

/// A strict model whose call we hold no signature for would 400 the request; it carries the
/// documented dummy so the validator skips the check instead.
#[test]
fn a_strict_gemini_model_without_a_signature_gets_the_documented_dummy() {
    let client = client_for(
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    );
    let messages = client.serialize_messages(&[assistant_call(None)], "gemini-3.5-flash-lite");

    assert_eq!(
        first_tool_call(&messages)["extra_content"]["google"]["thought_signature"],
        json!("skip_thought_signature_validator")
    );
}

/// The fix must not touch a provider that has no signature concept: adding the extension to
/// every tool call would be junk on the wire for all of them.
#[test]
fn a_non_google_provider_is_sent_no_signature_extension() {
    let client = client_for("deepseek", "https://api.deepseek.com/v1");
    let messages = client.serialize_messages(&[assistant_call(None)], "deepseek-v4.1-flash");

    assert!(first_tool_call(&messages).get("extra_content").is_none());
}

/// An earlier Gemini family tolerates an absent signature, so it is not sent the dummy.
#[test]
fn a_non_validating_gemini_version_is_not_sent_the_dummy() {
    let client = client_for(
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    );
    let messages = client.serialize_messages(&[assistant_call(None)], "gemini-2.5-flash");

    assert!(first_tool_call(&messages).get("extra_content").is_none());
}

#[test]
fn test_nvidia_deepseek_reasoning_effort_normalization() {
    // DeepSeek on NVIDIA NIM rejects "minimal" and "medium" with HTTP 400.
    // It must normalize to "low" and "high".
    assert_eq!(
        normalize_reasoning_effort(
            "nvidia",
            "deepseek-ai/deepseek-v4.1-flash",
            ReasoningEffort::Minimal
        ),
        Some("low")
    );
    assert_eq!(
        normalize_reasoning_effort(
            "nvidia",
            "deepseek-ai/deepseek-v4.1-flash",
            ReasoningEffort::Low
        ),
        Some("low")
    );
    assert_eq!(
        normalize_reasoning_effort(
            "nvidia",
            "deepseek-ai/deepseek-v4.1-flash",
            ReasoningEffort::Medium
        ),
        Some("high")
    );
    assert_eq!(
        normalize_reasoning_effort(
            "nvidia",
            "deepseek-ai/deepseek-v4.1-flash",
            ReasoningEffort::High
        ),
        Some("high")
    );

    // Other models/providers should keep their original string
    assert_eq!(
        normalize_reasoning_effort("nvidia", "z-ai/glm-5.3-flash", ReasoningEffort::Medium),
        Some("medium")
    );
    assert_eq!(
        normalize_reasoning_effort(
            "openrouter",
            "deepseek-ai/deepseek-v4.1-flash",
            ReasoningEffort::Medium
        ),
        Some("medium")
    );
}

#[test]
fn a_close_tag_before_the_open_tag_does_not_panic() {
    // A reply that mentions `</think>` before ever opening one (quoting tags, gateway
    // mangling) used to slice `content[start + 7..end]` with end < start and panic.
    let value = serde_json::json!({
        "content": "the tags are </think> and later <think>real reasoning</think> done"
    });
    let (reasoning, content) = reasoning_and_content(&value);
    assert_eq!(reasoning.as_deref(), Some("real reasoning"));
    assert_eq!(
        content.as_deref(),
        Some("the tags are </think> and later  done")
    );

    // No closing tag at all: text is left untouched, not lifted.
    let value = serde_json::json!({ "content": "a <think> that never closes" });
    let (reasoning, content) = reasoning_and_content(&value);
    assert_eq!(reasoning, None);
    assert_eq!(content.as_deref(), Some("a <think> that never closes"));
}

#[test]
fn the_direct_free_route_sends_bare_model_ids_to_zen() {
    // Zen rejects `opencode/<model>` with "Model is unavailable"; a ref copied from a
    // daemon/CLI session must reach the gateway bare. Other providers keep their model id.
    let messages = vec![Message::user("hi")];
    let free = client_for("opencode-free", "https://opencode.ai/zen/v1");
    let body = free.build_complete_body(
        "opencode/deepseek-v4.1-flash-free",
        &messages,
        &[],
        &CompletionOptions::default(),
    );
    assert_eq!(body["model"], "deepseek-v4.1-flash-free");

    let stream = free.build_stream_body(
        "opencode/big-pickle",
        &messages,
        &[],
        &CompletionOptions::default(),
    );
    assert_eq!(stream["model"], "big-pickle");

    let other = client_for("openrouter", "https://openrouter.ai/api/v1");
    let body = other.build_complete_body(
        "opencode/deepseek-v4.1-flash-free",
        &messages,
        &[],
        &CompletionOptions::default(),
    );
    assert_eq!(body["model"], "opencode/deepseek-v4.1-flash-free");
}

/// The IP ledger + bypass are scoped to the literal free route: every other provider
/// sharing this client records nothing and never fires the callback.
#[tokio::test]
async fn ip_ledger_and_quota_callback_are_scoped_to_opencode_free_only() {
    assert!(is_zen_free_route("opencode-free"));
    assert!(is_zen_free_route("OPENCODE-FREE"));
    assert!(!is_zen_free_route("opencode"));
    assert!(!is_zen_free_route("opencode-cli"));
    assert!(!is_zen_free_route("nvidia"));
    assert!(!is_zen_free_route("deepseek"));
    assert!(!is_zen_free_route(""));

    let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    for (provider, should_fire) in [
        ("openai", false),
        ("nvidia", false),
        ("opencode", false),
        ("opencode-free", true),
    ] {
        fired.store(false, std::sync::atomic::Ordering::SeqCst);
        let fired_inner = fired.clone();
        let client = client_for(provider, "http://127.0.0.1:1/v1").with_quota_hit_callback(Some(
            std::sync::Arc::new(move |_, _| {
                let fired_inner = fired_inner.clone();
                Box::pin(async move {
                    fired_inner.store(true, std::sync::atomic::Ordering::SeqCst);
                    true
                }) as futures_util::future::BoxFuture<'static, bool>
            }) as _,
        ));
        client.note_quota_hit().await;
        assert_eq!(
            fired.load(std::sync::atomic::Ordering::SeqCst),
            should_fire,
            "{provider} quota callback"
        );
    }
}

#[test]
fn zen_free_limit_shape_is_detected_and_retries_with_capped_wait() {
    // The exact body Zen returns on a free-limit rejection (captured live).
    let body = r#"{"type":"error","error":{"type":"FreeUsageLimitError","message":"Free usage limit reached. Free models work in OpenCode (https://opencode.ai); subscribe to OpenCode Go to keep going"}}"#;
    assert!(is_free_usage_limit_body(body));
    assert!(!is_free_usage_limit_body(
        r#"{"error":"rate limited, slow down"}"#
    ));

    // The free allowance is per-IP: an automatic retry after the user resets their
    // connection (fresh IP, fresh bucket) succeeds with no manual resend — the Shiina
    // behaviour. So the error is retryable, and it carries no stated wait at all: retry
    // timing on this route is driven by the IP actually changing (see quota_recovery),
    // never by the provider's hours-away stated window.
    for retry_after in [None, Some(30), Some(57_819), Some(86_400)] {
        let err = free_usage_limit_error("opencode-free", retry_after);
        assert!(
            err.is_retryable(),
            "free-limit error with retry_after={retry_after:?} must retry: {err}"
        );
        match &err {
            HarnessError::RateLimited {
                retry_after_secs, ..
            } => assert_eq!(
                *retry_after_secs, None,
                "no stated wait: timing depends on the IP changing, not a clock"
            ),
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    // A dropped connection (device IP changed mid-turn) must be retryable so the core
    // loop recovers on its own instead of failing the turn for a manual resend: reqwest's
    // own error text matches none of is_retryable's substrings, which is why
    // transport_error names it explicitly.
    let transport = HarnessError::ProviderError {
        provider: "opencode-free".to_string(),
        message: "transport error: error sending request for url (https://opencode.ai/)"
            .to_string(),
    };
    assert!(transport.is_retryable(), "{transport}");
    assert!(transport.is_provider_failure(), "{transport}");
}
