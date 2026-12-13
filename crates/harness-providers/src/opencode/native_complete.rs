use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use harness_core::session::heuristic_tokens;
use harness_core::types::{
    CompletionOptions, Message, Role, StreamEvent, TokenUsage, ToolDefinition,
};
use harness_core::HarnessError;

use super::native::native_opencode_stream;
use super::service::{get_http_client, get_or_start_opencode_service, OpencodeServiceInfo};

#[allow(clippy::too_many_arguments)]
pub async fn native_opencode_complete(
    http_client: &reqwest::Client,
    service: &OpencodeServiceInfo,
    model: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    options: &CompletionOptions,
    luna_session_id: Option<String>,
) -> Result<Message, HarnessError> {
    let mut stream = native_opencode_stream(
        http_client,
        service,
        model,
        messages,
        tools,
        options,
        luna_session_id,
    )
    .await?;

    let mut full_text = String::new();
    let mut full_reasoning = String::new();
    // The last narration segment a provider-executed tool closed. OpenCode runs tools inside
    // the call and streams narration before each one, then the answer; only the segment after
    // the last tool is the reply, so a closed segment is archived as the fallback for a call
    // that ends at a tool instead of being glued onto the front of the answer.
    let mut finished_text = String::new();
    let mut finished_reasoning = String::new();
    let mut token_usage = None;
    // The `Completed` figure is OpenCode's cumulative total over its inner steps. A buffered
    // completion's result can be persisted as a transcript row, whose usage
    // `estimate_tokens` then reads as the session size — so the row carries Luna's estimate
    // of the handed-in messages instead, the unit the gauge and fold bar measure in.
    let context_estimate = heuristic_tokens(messages);

    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::ContentDelta(delta) => full_text.push_str(&delta),
            StreamEvent::ReasoningDelta(delta) => full_reasoning.push_str(&delta),
            StreamEvent::ToolExecuting { .. } => {
                if !full_text.trim().is_empty() {
                    finished_text = std::mem::take(&mut full_text);
                } else {
                    full_text.clear();
                }
                if !full_reasoning.trim().is_empty() {
                    finished_reasoning = std::mem::take(&mut full_reasoning);
                } else {
                    full_reasoning.clear();
                }
            }
            StreamEvent::Completed {
                usage: Some(usage), ..
            } => token_usage = Some(usage),
            _ => {}
        }
    }

    if full_text.trim().is_empty() && !finished_text.trim().is_empty() {
        full_text = finished_text;
    }
    if full_reasoning.trim().is_empty() && !finished_reasoning.trim().is_empty() {
        full_reasoning = finished_reasoning;
    }

    Ok(Message {
        role: Role::Assistant,
        content: if full_text.trim().is_empty() {
            None
        } else {
            Some(full_text)
        },
        reasoning: if full_reasoning.trim().is_empty() {
            None
        } else {
            Some(full_reasoning)
        },
        tool_calls: vec![],
        tool_result: None,
        usage: if context_estimate > 0 {
            Some(TokenUsage::estimated(context_estimate, 0))
        } else {
            token_usage
        },
    })
}

/// Executes a one-shot completion natively via OpenCode daemon HTTP API.
pub async fn execute_opencode_completion(
    model: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    options: &CompletionOptions,
    luna_session_id: Option<String>,
) -> Result<Message, HarnessError> {
    let client = get_http_client();
    let service = get_or_start_opencode_service(client).await.ok_or_else(|| {
        HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: "OpenCode daemon is not running. Please start the service with 'opencode service start' or ensure ~/.local/state/opencode/service.json exists.".to_string(),
        }
    })?;

    tracing::debug!(service_url = %service.url, model = %model, "executing completion via native OpenCode daemon HTTP API");
    native_opencode_complete(
        client,
        &service,
        model,
        messages,
        tools,
        options,
        luna_session_id,
    )
    .await
}

/// Executes a streaming completion natively via OpenCode daemon SSE API.
pub async fn stream_opencode_completion(
    model: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    options: &CompletionOptions,
    luna_session_id: Option<String>,
) -> Result<BoxStream<'static, Result<StreamEvent, HarnessError>>, HarnessError> {
    let client = get_http_client();
    let service = get_or_start_opencode_service(client).await.ok_or_else(|| {
        HarnessError::ProviderError {
            provider: "opencode".to_string(),
            message: "OpenCode daemon is not running. Please start the service with 'opencode service start' or ensure ~/.local/state/opencode/service.json exists.".to_string(),
        }
    })?;

    tracing::debug!(service_url = %service.url, model = %model, "executing stream via native OpenCode daemon SSE API");
    native_opencode_stream(
        client,
        &service,
        model,
        messages,
        tools,
        options,
        luna_session_id,
    )
    .await
}
