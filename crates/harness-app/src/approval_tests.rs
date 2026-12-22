use super::*;

#[tokio::test]
async fn channel_approver_honors_allow_all_and_plan_mode() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let allow_all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let plan_mode = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let approver = ChannelApprover::new(tx, allow_all.clone(), plan_mode.clone());

    let req = harness_core::ApprovalRequest::default();
    assert!(approver.approve(&req).await.is_err());

    plan_mode.store(false, std::sync::atomic::Ordering::SeqCst);
    tokio::spawn(async move {
        if let Some((_r, reply)) = rx.recv().await {
            let _ = reply.send(harness_core::ApprovalDecision::Run);
        }
    });
    assert_eq!(
        approver.approve(&req).await.unwrap(),
        harness_core::ApprovalDecision::Run
    );

    allow_all.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        approver.approve(&req).await.unwrap(),
        harness_core::ApprovalDecision::Run
    );
}

#[tokio::test]
async fn channel_approver_auto_runs_ordinary_and_prompts_for_destructive() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let allow_all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let plan_mode = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cell = harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Auto);
    let approver = ChannelApprover::new(tx, allow_all, plan_mode)
        .with_config_mode(harness_core::ApprovalMode::Ask)
        .with_policy(cell);

    let ordinary = harness_core::ApprovalRequest {
        tool: "write_file".to_string(),
        arguments: serde_json::json!({"path": "a.md", "content": "hi"}),
        ..Default::default()
    };
    assert_eq!(
        approver.approve(&ordinary).await.unwrap(),
        harness_core::ApprovalDecision::Run
    );
    assert!(rx.try_recv().is_err(), "auto must not queue a prompt");

    let destructive = harness_core::ApprovalRequest {
        tool: "terminal".to_string(),
        arguments: serde_json::json!({"command": "git clean -f"}),
        ..Default::default()
    };
    let task = tokio::spawn(async move { approver.approve(&destructive).await });
    let (_req, resp_tx) = rx.recv().await.expect("destructive call must prompt");
    let _ = resp_tx.send(harness_core::ApprovalDecision::Run);
    assert_eq!(
        task.await.unwrap().unwrap(),
        harness_core::ApprovalDecision::Run
    );
}

#[tokio::test]
async fn channel_approver_yolo_never_prompts_but_config_deny_still_denies() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let allow_all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let plan_mode = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cell = harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Yolo);
    let approver = ChannelApprover::new(tx, allow_all, plan_mode)
        .with_config_mode(harness_core::ApprovalMode::Ask)
        .with_policy(cell.clone());
    let destructive = harness_core::ApprovalRequest {
        tool: "terminal".to_string(),
        arguments: serde_json::json!({"command": "rm -rf build"}),
        ..Default::default()
    };
    assert_eq!(
        approver.approve(&destructive).await.unwrap(),
        harness_core::ApprovalDecision::Run,
        "yolo runs even destructive calls without prompting"
    );

    let deny_approver = ChannelApprover::new(
        tokio::sync::mpsc::unbounded_channel().0,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
    .with_config_mode(harness_core::ApprovalMode::Deny)
    .with_policy(cell);
    assert_eq!(
        deny_approver.approve(&destructive).await.unwrap(),
        harness_core::ApprovalDecision::Deny,
        "a hard config deny beats a session yolo"
    );
}

#[tokio::test]
async fn auto_with_a_decider_judges_a_build_before_the_level_rules() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let allow_all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let plan_mode = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cell = harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Auto);
    let approver = ChannelApprover::new(tx, allow_all, plan_mode)
        .with_config_mode(harness_core::ApprovalMode::Ask)
        .with_policy(cell)
        .with_decider(
            crate::decider::test_support::decider_denying("local builds are blocked")
                .await
                .into(),
        );

    let request = harness_core::ApprovalRequest {
        tool: "terminal".to_string(),
        call_id: "c1".to_string(),
        target: Some("cargo build".to_string()),
        diff: None,
        arguments: serde_json::json!({"command": "cargo build"}),
        fallback_reason: None,
        context: None,
    };
    // The decider's denial reaches the agent as feedback, and never becomes a prompt.
    assert_eq!(
        approver.approve(&request).await.unwrap(),
        harness_core::ApprovalDecision::DenyWithFeedback("local builds are blocked".to_string())
    );
}

#[tokio::test]
async fn channel_approver_auto_runs_read_only_without_judging_it() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let allow_all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let plan_mode = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cell = harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Auto);
    // A decider that would deny anything the builds rule touches must never
    // see a read-only inspection command.
    let approver = ChannelApprover::new(tx, allow_all, plan_mode)
        .with_config_mode(harness_core::ApprovalMode::Ask)
        .with_policy(cell)
        .with_decider(
            crate::decider::test_support::decider_denying("local builds are blocked")
                .await
                .into(),
        );

    let read_only = harness_core::ApprovalRequest {
        tool: "terminal".to_string(),
        call_id: "c-ro".to_string(),
        target: Some("git branch".to_string()),
        arguments: serde_json::json!({"command": "git branch"}),
        ..Default::default()
    };
    assert_eq!(
        approver.approve(&read_only).await.unwrap(),
        harness_core::ApprovalDecision::Run,
        "read-only inspection auto-runs, unjudged"
    );
    assert!(rx.try_recv().is_err(), "no prompt for a read-only command");

    let build = harness_core::ApprovalRequest {
        tool: "terminal".to_string(),
        call_id: "c-build".to_string(),
        target: Some("cargo build".to_string()),
        arguments: serde_json::json!({"command": "cargo build"}),
        ..Default::default()
    };
    assert_eq!(
        approver.approve(&build).await.unwrap(),
        harness_core::ApprovalDecision::DenyWithFeedback("local builds are blocked".to_string()),
        "a build still gets judged by the decider"
    );
}

#[tokio::test]
async fn a_decider_fallback_prompts_the_human_with_the_reason_attached() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let allow_all = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let plan_mode = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cell = harness_core::new_approval_policy_cell(harness_core::SessionApprovalPolicy::Auto);
    let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let seen_clone = seen.clone();
    let approver = ChannelApprover::new(tx, allow_all, plan_mode)
        .with_config_mode(harness_core::ApprovalMode::Ask)
        .with_policy(cell)
        .with_decider(
            crate::decider::test_support::decider_timing_out()
                .await
                .into(),
        )
        .with_fallback_notifier(std::sync::Arc::new(move |reason: String| {
            seen_clone.lock().unwrap().push(reason);
        }));

    tokio::spawn(async move {
        if let Some((req, reply)) = rx.recv().await {
            // The popup (and the phone push) can say why the decider gave up.
            assert!(
                req.fallback_reason
                    .as_deref()
                    .unwrap_or_default()
                    .contains("did not answer"),
                "{:?}",
                req.fallback_reason
            );
            let _ = reply.send(harness_core::ApprovalDecision::Run);
        }
    });

    let request = harness_core::ApprovalRequest {
        tool: "terminal".to_string(),
        call_id: "c2".to_string(),
        target: Some("cargo test".to_string()),
        diff: None,
        arguments: serde_json::json!({"command": "cargo test"}),
        fallback_reason: None,
        context: None,
    };
    assert_eq!(
        approver.approve(&request).await.unwrap(),
        harness_core::ApprovalDecision::Run
    );
    // The host hook fired, so the OS/device notification can be raised.
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(seen.lock().unwrap()[0].contains("did not answer"));
}
