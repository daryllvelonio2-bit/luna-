//! The `auto`-mode decision model: a small judge that answers RUN/DENY for one mutating call
//! against the user's active priority instructions.
//!
//! Shared by both interactive approvers (`ChatApprover` in the CLI, `ChannelApprover` in
//! harness-app) so the judging rule, the 20-second cap, and the fallback reasons can never drift
//! between the TUI/classic and web/desktop surfaces. The judge itself is just an
//! `Arc<dyn ModelProvider>` plus the model id to request, built fresh at session prepare from
//! the explicit approval-model pair — swapping the pair means rebuilding the session, exactly
//! like the compaction provider.

use std::sync::Arc;
use std::time::Duration;

use harness_core::{
    build_decision_prompt, parse_decision_reply, ApprovalDecision, ApprovalRequest,
    CompletionOptions, DecisionVerdict, Message, ModelProvider, APPROVAL_DECISION_TIMEOUT_SECS,
    DECIDER_SYSTEM_PROMPT,
};

/// Everything the two approvers need to ask the decision model one question.
#[derive(Clone)]
pub struct AutoDecider {
    provider: Arc<dyn ModelProvider>,
    model: String,
    reasoning_effort: Option<harness_core::ReasoningEffort>,
    /// Active priority instructions the decider enforces. Loaded at session prepare and refreshed
    /// whenever the user edits `/instructions` mid-session.
    instructions: Arc<std::sync::RwLock<Vec<String>>>,
    timeout: Duration,
}

impl AutoDecider {
    pub fn new(
        provider: Arc<dyn ModelProvider>,
        model: String,
        reasoning_effort: Option<harness_core::ReasoningEffort>,
        instructions: Vec<String>,
    ) -> Self {
        Self {
            provider,
            model,
            reasoning_effort,
            instructions: Arc::new(std::sync::RwLock::new(instructions)),
            timeout: Duration::from_secs(APPROVAL_DECISION_TIMEOUT_SECS),
        }
    }

    /// Test/embedding constructor with a short cap so timeout paths are testable without waiting
    /// twenty real seconds.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Replace the enforced instruction list (called after `/instructions` edits).
    pub fn set_instructions(&self, instructions: Vec<String>) {
        if let Ok(mut guard) = self.instructions.write() {
            *guard = instructions;
        }
    }

    pub fn instructions(&self) -> Vec<String> {
        self.instructions
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Judge one mutating call.
    ///
    /// - `Ok(Run)` / `Ok(DenyWithFeedback)` — the model answered in time with a parseable verdict.
    /// - `Err(reason)` — the model did not decide (timeout, provider error, empty or gibberish
    ///   reply). The caller falls back to asking the human with `reason` attached.
    pub async fn decide(&self, request: &ApprovalRequest) -> Result<ApprovalDecision, String> {
        let instructions = self.instructions();
        if instructions.is_empty() {
            return Err("no active priority instructions to judge against".to_string());
        }
        let prompt = build_decision_prompt(request, &instructions);
        let messages = vec![
            Message::system(DECIDER_SYSTEM_PROMPT),
            Message::user(prompt),
        ];
        let options = CompletionOptions {
            model: Some(self.model.clone()),
            reasoning_effort: self.reasoning_effort,
            ..Default::default()
        };
        let reply = tokio::time::timeout(
            self.timeout,
            self.provider.complete(&messages, &[], &options),
        )
        .await
        .map_err(|_| {
            format!(
                "decision model did not answer within {}s",
                self.timeout.as_secs()
            )
        })
        .and_then(|result| result.map_err(|error| format!("decision model error: {error}")))?;
        let text = reply.content.as_deref().unwrap_or("").trim();
        match parse_decision_reply(text) {
            Some(DecisionVerdict::Run) => Ok(ApprovalDecision::Run),
            Some(DecisionVerdict::Deny(reason)) => Ok(ApprovalDecision::DenyWithFeedback(reason)),
            None => Err(format!(
                "decision model reply was not RUN/DENY: {}",
                truncate(text, 120)
            )),
        }
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Deciders with scripted behaviour, shared by the approver tests in this crate.
#[cfg(test)]
pub mod test_support {
    use super::*;
    use async_trait::async_trait;
    use harness_core::{HarnessError, ToolDefinition};

    struct Fixed {
        reply: Option<String>,
        delay: Duration,
    }

    #[async_trait]
    impl ModelProvider for Fixed {
        fn provider_id(&self) -> &str {
            "test"
        }
        async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
            Ok(vec![])
        }
        async fn complete(
            &self,
            _m: &[Message],
            _t: &[ToolDefinition],
            _o: &CompletionOptions,
        ) -> Result<Message, HarnessError> {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            match &self.reply {
                Some(text) => Ok(Message::assistant(text.clone())),
                None => Err(HarnessError::ProviderError {
                    provider: "test".to_string(),
                    message: "boom".to_string(),
                }),
            }
        }
        async fn embed(&self, _t: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
            Ok(vec![])
        }
        fn capabilities(&self) -> harness_core::ModelCapabilities {
            harness_core::ModelCapabilities::default()
        }
    }

    fn build(reply: Option<&str>, delay: Duration) -> AutoDecider {
        AutoDecider::new(
            Arc::new(Fixed {
                reply: reply.map(str::to_string),
                delay,
            }),
            "test-model".to_string(),
            None,
            vec!["Deny local builds — tests/builds must run on GitHub Actions".to_string()],
        )
        .with_timeout(Duration::from_millis(40))
    }

    /// Denies every call with `reason`.
    pub async fn decider_denying(reason: &str) -> AutoDecider {
        build(Some(&format!("DENY: {reason}")), Duration::ZERO)
    }

    /// Never answers in time: exercises the human fallback.
    pub async fn decider_timing_out() -> AutoDecider {
        build(Some("RUN"), Duration::from_secs(30))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use harness_core::{HarnessError, ToolDefinition};
    use std::sync::Arc;

    /// A provider that answers with a fixed body after a fixed delay (or never).
    struct Scripted {
        reply: Option<String>,
        delay: Duration,
    }

    #[async_trait]
    impl ModelProvider for Scripted {
        fn provider_id(&self) -> &str {
            "test"
        }
        async fn fetch_models(&self) -> Result<Vec<String>, HarnessError> {
            Ok(vec![])
        }
        async fn complete(
            &self,
            _m: &[Message],
            _t: &[ToolDefinition],
            _o: &CompletionOptions,
        ) -> Result<Message, HarnessError> {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            match &self.reply {
                Some(text) => Ok(Message::assistant(text.clone())),
                None => Err(HarnessError::ProviderError {
                    provider: "test".to_string(),
                    message: "boom".to_string(),
                }),
            }
        }
        async fn embed(&self, _t: &[String]) -> Result<Vec<Vec<f32>>, HarnessError> {
            Ok(vec![])
        }
        fn capabilities(&self) -> harness_core::ModelCapabilities {
            harness_core::ModelCapabilities::default()
        }
    }

    fn decider(reply: Option<&str>, delay: Duration, instructions: Vec<String>) -> AutoDecider {
        AutoDecider::new(
            Arc::new(Scripted {
                reply: reply.map(str::to_string),
                delay,
            }),
            "test-model".to_string(),
            None,
            instructions,
        )
        .with_timeout(Duration::from_millis(40))
    }

    fn build_request() -> ApprovalRequest {
        ApprovalRequest {
            tool: "terminal".to_string(),
            call_id: "c1".to_string(),
            target: Some("cargo build".to_string()),
            diff: None,
            arguments: serde_json::json!({"command": "cargo build"}),
            fallback_reason: None,
            context: None,
        }
    }

    #[tokio::test]
    async fn run_reply_runs_the_call() {
        let d = decider(Some("RUN"), Duration::ZERO, vec!["no local builds".into()]);
        assert_eq!(d.decide(&build_request()).await, Ok(ApprovalDecision::Run));
    }

    #[tokio::test]
    async fn deny_reply_carries_the_reason_back_to_the_agent() {
        let d = decider(
            Some("DENY: local builds must run on GitHub Actions"),
            Duration::ZERO,
            vec!["no local builds".into()],
        );
        assert_eq!(
            d.decide(&build_request()).await,
            Ok(ApprovalDecision::DenyWithFeedback(
                "local builds must run on GitHub Actions".to_string()
            ))
        );
    }

    #[tokio::test]
    async fn a_slow_model_is_a_fallback_not_a_hang() {
        let d = decider(
            Some("RUN"),
            Duration::from_secs(30),
            vec!["no local builds".into()],
        );
        let error = d.decide(&build_request()).await.unwrap_err();
        assert!(error.contains("did not answer"), "{error}");
    }

    #[tokio::test]
    async fn provider_errors_and_gibberish_fall_back_to_the_human() {
        let failing = decider(None, Duration::ZERO, vec!["no local builds".into()]);
        let error = failing.decide(&build_request()).await.unwrap_err();
        assert!(error.contains("decision model error"), "{error}");

        let rambling = decider(
            Some("I think this might be fine"),
            Duration::ZERO,
            vec!["no local builds".into()],
        );
        let error = rambling.decide(&build_request()).await.unwrap_err();
        assert!(error.contains("not RUN/DENY"), "{error}");
    }

    #[tokio::test]
    async fn no_instructions_means_nothing_to_enforce() {
        let d = decider(Some("RUN"), Duration::ZERO, Vec::new());
        let error = d.decide(&build_request()).await.unwrap_err();
        assert!(error.contains("no active priority instructions"), "{error}");
    }

    #[tokio::test]
    async fn instructions_can_be_refreshed_live() {
        let d = decider(Some("RUN"), Duration::ZERO, Vec::new());
        assert!(d.instructions().is_empty());
        d.set_instructions(vec!["rule".to_string()]);
        assert_eq!(d.instructions(), vec!["rule".to_string()]);
    }
}
