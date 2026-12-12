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
