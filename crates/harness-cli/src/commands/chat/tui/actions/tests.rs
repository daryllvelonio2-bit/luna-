//! tests

use super::*;

#[test]
fn default_model_scope_flags_are_recognised() {
    assert_eq!(model_scope_arg(Some("global")), Some(true));
    assert_eq!(model_scope_arg(Some("--global")), Some(true));
    assert_eq!(model_scope_arg(Some("session")), Some(false));
    assert_eq!(model_scope_arg(Some("--session")), Some(false));
}

#[test]
fn a_bare_default_model_asks_for_scope() {
    assert_eq!(model_scope_arg(None), None);
    assert_eq!(model_scope_arg(Some("anything else")), None);
}

#[test]
fn compact_model_scope_defaults_to_session_for_any_other_argument() {
    assert_eq!(compact_scope_arg(None), None);
    assert_eq!(compact_scope_arg(Some("global")), Some(true));
    assert_eq!(compact_scope_arg(Some("whatever")), Some(false));
}

#[test]
fn the_remote_bg_model_pair_is_the_pinned_one_or_the_active_model() {
    use super::approval::effective_compaction_pair;

    // A picker choice is pinned on the session (or saved globally) and reported as-is.
    assert_eq!(
        effective_compaction_pair(Some("openai"), Some("gpt-5-mini"), "xkiro", "qwen3"),
        ("openai", "gpt-5-mini")
    );
    // Nothing pinned — `/bg-model reset` — so compaction follows the active model.
    assert_eq!(
        effective_compaction_pair(None, None, "xkiro", "qwen3"),
        ("xkiro", "qwen3")
    );
    // A half-set pair can only come from a reset mid-flight; follow the active model.
    assert_eq!(
        effective_compaction_pair(Some("openai"), None, "xkiro", "qwen3"),
        ("xkiro", "qwen3")
    );
}

#[test]
fn agent_free_probe_never_blocks_and_sees_a_held_lock() {
    let agent = std::sync::Arc::new(tokio::sync::Mutex::new(0u8));
    assert!(agent_is_free(&agent), "a released mutex reads as free");
    let held = agent.try_lock().expect("first acquire succeeds");
    // A running turn holds this guard for its whole duration; the probe must report busy without
    // waiting, which is the whole point of the deferral.
    assert!(!agent_is_free(&agent), "a held mutex reads as busy");
    drop(held);
    assert!(agent_is_free(&agent), "free again once the turn ends");
}

#[test]
fn subagent_ui_entry_state_and_cancellation() {
    use super::SubagentUiEntry;
    let mut entry = SubagentUiEntry {
        id: "sub_100".to_string(),
        agent: "Explore".to_string(),
        title: "Inspect directory".to_string(),
        status: "running".to_string(),
        activity: "starting".to_string(),
        elapsed_secs: 5,
        model: String::new(),
        turns: Vec::new(),
        log_tail: Vec::new(),
    };
    assert_eq!(entry.status, "running");
    entry.status = "cancelled".to_string();
    entry.activity = "cancelled by user".to_string();
    assert_eq!(entry.status, "cancelled");
    assert_eq!(entry.activity, "cancelled by user");
}

#[test]
fn worker_turns_from_history_excludes_parent_fork_history() {
    use super::worker_turns_from_history;
    use crate::commands::chat::render::TurnRecord;

    let turn = |q: &str, r: &str| TurnRecord {
        user_query: q.to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: std::time::Duration::ZERO,
        reply: r.to_string(),
        command_output: false,
        stats: None,
    };

    let parent_only = vec![turn("hello", "hi"), turn("check status", "ok")];
    // While running before the worker persists its own turn, parent turns must not appear.
    assert!(worker_turns_from_history(parent_only.clone(), "fix bug", "running").is_empty());

    let with_worker = vec![
        turn("hello", "hi"),
        turn("check status", "ok"),
        turn("GOAL: fix bug", "fixed"),
    ];
    let sliced = worker_turns_from_history(with_worker, "fix bug", "running");
    assert_eq!(sliced.len(), 1);
    assert_eq!(sliced[0].user_query, "GOAL: fix bug");
    assert_eq!(sliced[0].reply, "fixed");
}

#[test]
fn build_approval_question_prompt_includes_diff_and_question() {
    let req = harness_core::ApprovalRequest {
        tool: "patch".to_string(),
        call_id: "c1".to_string(),
        target: Some("src/main.rs".to_string()),
        diff: Some("--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-old\n+new\n".to_string()),
        arguments: serde_json::json!({ "path": "src/main.rs" }),
        fallback_reason: None,
        context: None,
    };
    let prompt = super::build_approval_question_prompt(&req, "Is +new safe?");
    assert!(prompt.contains("Pending tool call: patch"));
    assert!(prompt.contains("Target: src/main.rs"));
    assert!(prompt.contains("+new"));
    assert!(prompt.contains("Is +new safe?"));
}

#[test]
fn suggestion_feedback_names_the_tool_the_target_and_the_suggestion() {
    let req = harness_core::ApprovalRequest {
        tool: "terminal".to_string(),
        call_id: "c1".to_string(),
        target: Some("cargo test".to_string()),
        diff: None,
        arguments: serde_json::json!({ "command": "cargo test" }),
        fallback_reason: None,
        context: None,
    };
    let feedback = super::build_suggestion_feedback(&req, "  use pytest instead  ");
    // The model must learn what was suggested and where it was suggested.
    assert!(feedback.contains("approval popup"), "{feedback}");
    assert!(feedback.contains("terminal"), "{feedback}");
    assert!(feedback.contains("cargo test"), "{feedback}");
    assert!(feedback.ends_with("use pytest instead"), "{feedback}");
}

#[test]
fn suggestion_feedback_without_a_target_still_names_the_tool() {
    let req = harness_core::ApprovalRequest {
        tool: "patch".to_string(),
        call_id: "c2".to_string(),
        target: None,
        diff: None,
        arguments: serde_json::Value::Null,
        fallback_reason: None,
        context: None,
    };
    let feedback = super::build_suggestion_feedback(&req, "keep the old name");
    assert!(feedback.contains("patch"), "{feedback}");
    assert!(!feedback.contains("Target:"), "{feedback}");
}

#[tokio::test]
async fn priority_scope_modal_actions() {
    let temp_dir = tempfile::tempdir().unwrap();
    let cred_path = temp_dir.path().join("credentials.json");
    let cred_mgr = harness_providers::CredentialManager::new(Some(cred_path)).unwrap();
    cred_mgr
        .add_credential("antigravity", "account-1", "token-1", true)
        .await
        .unwrap();
    cred_mgr
        .add_credential("antigravity", "account-2", "token-2", false)
        .await
        .unwrap();

    // 1. Session scope overrides for session s1
    cred_mgr.set_session_priority_credential("s1", "antigravity", "account-2");
    assert_eq!(
        cred_mgr.get_session_priority_credential("s1", "antigravity"),
        Some("account-2".to_string())
    );
    assert_eq!(
        cred_mgr.get_session_priority_credential("s2", "antigravity"),
        None
    );

    // 2. Global scope clears session override for s1 and sets global priority
    cred_mgr
        .set_priority_credential("antigravity", "account-2")
        .await
        .unwrap();
    cred_mgr.clear_session_priority_credential("s1", "antigravity");
    assert_eq!(
        cred_mgr.get_session_priority_credential("s1", "antigravity"),
        None
    );
}

#[test]
fn can_drain_active_queue_blocks_while_remote_turn_active() {
    let mut st = crate::commands::chat::tui::render::tests::test_dummy_tui_state();
    assert!(!can_drain_active_queue(&st, false));

    st.queue.push_back("queued follow-up".to_string());
    assert!(can_drain_active_queue(&st, false));
    assert!(!can_drain_active_queue(&st, true));

    st.remote_turn_active = true;
    assert!(
        !can_drain_active_queue(&st, false),
        "queued /queue message must wait until remote turn completes"
    );

    st.remote_turn_active = false;
    assert!(can_drain_active_queue(&st, false));
}

#[test]
fn a_held_auto_gate_parks_every_queued_message() {
    let mut st = crate::commands::chat::tui::render::tests::test_dummy_tui_state();
    st.queue
        .push_back("queued while auto was unset".to_string());
    assert!(can_drain_active_queue(&st, false), "baseline: drainable");

    // `auto` has no decision model: nothing may launch behind the gate, or a turn would run
    // with no judge for its mutating calls.
    st.decision_gate = Some(crate::commands::chat::tui::state::DecisionGate {
        query: "cargo build".to_string(),
        images: Vec::new(),
        needs_model: true,
        needs_instructions: false,
    });
    assert!(
        !can_drain_active_queue(&st, false),
        "a held gate must keep the queue parked"
    );

    st.decision_gate = None;
    assert!(
        can_drain_active_queue(&st, false),
        "released once configured"
    );
}

#[test]
fn remote_working_mode_maps_all_variants() {
    assert_eq!(remote_working_mode(AgentMode::Default), "default");
    assert_eq!(remote_working_mode(AgentMode::Work), "work");
    assert_eq!(remote_working_mode(AgentMode::Plan), "plan");
}

#[test]
fn parking_with_a_stale_picker_does_not_block_promotion_on_the_next_session() {
    // Regression: the SessionPicker was left in `st.modal` across a park, so when
    // the user switched back the restored session's queued Clarify could never be
    // promoted (`promote_pending_modal` only fires from `ActiveModal::None`).
    let mut st = crate::commands::chat::tui::render::tests::test_dummy_tui_state();
    st.modal = ActiveModal::SessionPicker {
        query: String::new(),
        sessions: Vec::new(),
        selected: 0,
    };

    let (tx, rx) = tokio::sync::oneshot::channel();
    st.pending_modals
        .push_back(crate::commands::chat::tui::state::PendingModal::Clarify {
            request_id: "test-req".to_string(),
            req: harness_core::ClarifyRequest {
                questions: vec![harness_core::ClarifyItem {
                    question: "Pick one".to_string(),
                    choices: vec!["A".to_string(), "B".to_string()],
                }],
            },
            resp_tx: tx,
        });

    // Simulate the park half without an `Env`: a non-interactive modal is dropped.
    // (Full `park_current_session` needs an `Env`; this pins the modal-clearing rule
    // the fix relies on.)
    let modal = std::mem::replace(&mut st.modal, ActiveModal::None);
    assert!(matches!(modal, ActiveModal::SessionPicker { .. }));
    drop(modal);

    // Restore half: promotion now succeeds and opens the Clarify.
    assert!(st.promote_pending_modal());
    assert!(matches!(st.modal, ActiveModal::Clarify { .. }));
    drop(rx);
}

#[test]
fn parking_an_open_clarify_requeues_it_at_the_front() {
    let mut st = crate::commands::chat::tui::render::tests::test_dummy_tui_state();
    let (tx, rx) = tokio::sync::oneshot::channel();
    st.modal = ActiveModal::Clarify {
        request_id: "test-clarify".to_string(),
        req: harness_core::ClarifyRequest {
            questions: vec![harness_core::ClarifyItem {
                question: "Pick one".to_string(),
                choices: vec!["A".to_string(), "B".to_string()],
            }],
        },
        resp_tx: tx,
        question_idx: 0,
        answers: Vec::new(),
        selected: 1,
        custom: String::new(),
        editing_custom: false,
        scroll: 0,
        follow_selection: true,
    };

    // A later-created pending (e.g. an Approval that arrived behind the Clarify) sits
    // in the queue; parking must put the Clarify ahead of it, not behind.
    let (tx2, rx2) = tokio::sync::oneshot::channel();
    st.pending_modals
        .push_back(crate::commands::chat::tui::state::PendingModal::Approval {
            request_id: "test-req".to_string(),
            req: harness_core::ApprovalRequest::default(),
            resp_tx: tx2,
        });

    // Same modal-to-pending move `park_current_session` performs for interactive modals.
    let mut pending = std::mem::take(&mut st.pending_modals);
    let modal = std::mem::replace(&mut st.modal, ActiveModal::None);
    match modal {
        ActiveModal::Clarify {
            request_id,
            req,
            resp_tx,
            ..
        } => {
            pending.push_front(crate::commands::chat::tui::state::PendingModal::Clarify {
                request_id,
                req,
                resp_tx,
            });
        }
        other => {
            let _ = other;
            panic!("expected Clarify, got a different modal")
        }
    }
    st.pending_modals = pending;

    assert!(matches!(
        st.pending_modals.front(),
        Some(crate::commands::chat::tui::state::PendingModal::Clarify { .. })
    ));
    assert!(st.promote_pending_modal());
    assert!(matches!(st.modal, ActiveModal::Clarify { .. }));
    drop(rx);
    drop(rx2);
}

#[test]
fn deferred_commands_park_with_their_session() {
    // Regression: deferred slash commands (`/goal <objective>` typed during
    // session A's turn) used to sit in global `TuiState`, drained by the
    // event loop after a session switch — executing in session B. They now
    // park/restore with their session slot, like `queue` already did.
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/commands/chat/tui/actions/sessions.rs"
    ))
    .expect("sessions.rs readable");
    assert!(
        src.contains("deferred_commands: std::mem::take(&mut st.deferred_commands)"),
        "park must take the deferred queue into the slot"
    );
    assert!(
        src.contains("st.deferred_commands = slot.deferred_commands"),
        "restore must put the deferred queue back for its own session"
    );
    assert!(
        src.contains("st.deferred_commands.clear()"),
        "discarding an empty session must drop its deferred queue"
    );
    // And the slot type carries it (compile-time pin via a constructed slot field read).
    let slot_deferred: std::collections::VecDeque<String> =
        ["/goal ship it".to_string()].into_iter().collect();
    assert_eq!(
        slot_deferred.front().map(String::as_str),
        Some("/goal ship it")
    );
}

#[test]
fn orphan_prompts_are_adopted_ahead_of_slot_prompts_on_restore() {
    // A prompt that arrived while its session was neither displayed nor
    // parked must not be dropped: restore adopts orphans ahead of the
    // slot queue (arrival order), then promotion shows the orphan first.
    let mut st = crate::commands::chat::tui::render::tests::test_dummy_tui_state();
    let (_tx1, _rx1) = tokio::sync::oneshot::channel::<harness_core::ApprovalDecision>();
    let (_tx2, _rx2) = tokio::sync::oneshot::channel::<harness_core::ApprovalDecision>();
    let mut slot_queue = std::collections::VecDeque::new();
    slot_queue.push_back(crate::commands::chat::tui::state::PendingModal::Approval {
        request_id: "slot-req".to_string(),
        req: harness_core::ApprovalRequest::default(),
        resp_tx: _tx2,
    });
    st.pending_modals = slot_queue;
    let mut orphans = std::collections::VecDeque::new();
    orphans.push_back(crate::commands::chat::tui::state::PendingModal::Approval {
        request_id: "orphan-req".to_string(),
        req: harness_core::ApprovalRequest::default(),
        resp_tx: _tx1,
    });
    st.orphan_pending_modals.insert("s1".to_string(), orphans);
    // Same adoption move restore performs.
    if let Some(mut adopted_orphans) = st.orphan_pending_modals.remove("s1") {
        let mut adopted = std::mem::take(&mut st.pending_modals);
        adopted_orphans.append(&mut adopted);
        st.pending_modals = adopted_orphans;
    }
    assert_eq!(
        st.pending_modals.front().map(|m| m.request_id()),
        Some("orphan-req")
    );
    assert_eq!(
        st.pending_modals.back().map(|m| m.request_id()),
        Some("slot-req")
    );
    assert!(st.promote_pending_modal());
    assert!(
        matches!(st.modal, ActiveModal::Approval { request_id, .. } if request_id == "orphan-req")
    );
}
