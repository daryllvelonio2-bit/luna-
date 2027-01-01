//! The `auto` setup gate: hold a message until a decision model is configured.
//!
//! In `auto`, the decision model judges every mutating call. With no explicit approval model,
//! a message is parked in [`TuiState::decision_gate`] and this popup offers the two ways to
//! configure it:
//!
//! - **Connect a provider first** → the existing Settings → Providers screen;
//! - **I already have a decision model** → the approval-model picker.
//!
//! Cancelling restores the exact text (and images) to the composer, so nothing is lost.

use super::*;

/// Whether `auto` is missing a decision model before a message may send.
pub(crate) fn needs_decision_gate(env: &Env<'_>) -> bool {
    if env.approval_level() != harness_core::ApprovalLevel::Auto {
        return false;
    }
    env.config.tools.explicit_approval_model().is_none()
}

/// What the popup is waiting for, from the held gate.
pub(crate) fn gate_needs(st: &TuiState) -> bool {
    matches!(&st.decision_gate, Some(gate) if gate.needs_model)
}

pub(crate) fn open_decision_gate_popup(_env: &Env<'_>, st: &mut TuiState) {
    let needs_model = gate_needs(st);
    let mut items = Vec::new();
    if needs_model {
        items.push("Connect a provider (add an API key)".to_string());
        items.push("I already have a decision model — pick it".to_string());
    }
    items.push("Cancel — put my message back in the composer".to_string());
    st.modal = ActiveModal::SelectModal {
        title: "Auto mode needs a decision model".to_string(),
        items,
        selected: 0,
        action: SelectAction::DecisionGate,
    };
}

/// Drop the gate and restore the parked message to the composer.
pub(crate) fn cancel_decision_gate(st: &mut TuiState) {
    let Some(gate) = st.decision_gate.take() else {
        return;
    };
    st.pending_images
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(gate.images);
    st.composer.set_text(gate.query);
}
/// Release a held message once the gate is satisfied: repark it on the normal queue and let the
/// standard drain launch it. No-op while anything is still missing (or no gate is open).
pub(crate) fn flush_decision_gate(env: &Env<'_>, st: &mut TuiState) -> bool {
    if st.decision_gate.is_none() || needs_decision_gate(env) {
        return false;
    }
    let Some(gate) = st.decision_gate.take() else {
        return false;
    };
    st.pending_images
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(gate.images);
    st.queue.push_back(gate.query);
    env.ui.set_queue_depth(st.queue.len());
    env.ui
        .emit_above("✔ Decision model configured — sending your held message");
    super::drain_active_queue(env, st);
    true
}
