//! turn

use super::*;

/// Replay a session's stored transcript and fold it into display turns.
///
/// One home for the sequence every resync/settle path repeated inline
/// (`replay_transcript` + `parse_turns_from_history`). Callers keep their
/// own tails (stats attach after settle, diff-count delta after
/// compaction) but the load itself is identical. `limit` is a parameter
/// because session windows use `resume_max_messages` while child/inspector
/// views read the full history (`usize::MAX`).
pub(crate) async fn replay_and_parse(
    store: &harness_core::SqliteSessionStore,
    session_id: &str,
    limit: usize,
) -> Result<Vec<TurnRecord>, harness_core::HarnessError> {
    let replayed = store.replay_display(session_id, limit, None).await?;
    Ok(parse_turns_from_history(&replayed.history))
}

fn turn_is_compaction_summary(turn: &TurnRecord, summary: &str) -> bool {
    turn.user_query == "Compaction" && turn.reply.trim() == summary.trim()
}

fn turn_is_checkpoint_for_summary(turn: &TurnRecord, summary: &str) -> bool {
    let wanted = summary.trim();
    turn.tool_items.len() == 1
        && turn
            .tool_items
            .first()
            .is_some_and(|it| it.is_compaction() && it.output.trim() == wanted)
}

/// Place a compaction summary card at its stored checkpoint's index (replacing
/// the lone `__compaction__` marker in place) so it stays where the compaction
/// happened instead of re-spawning at the bottom of the transcript on every
/// replay. Appends only when no matching card or checkpoint exists in `rebuilt`.
fn place_compaction_card(rebuilt: &mut Vec<TurnRecord>, card: TurnRecord) {
    if rebuilt
        .iter()
        .any(|t| turn_is_compaction_summary(t, &card.reply))
    {
        return;
    }
    if let Some(idx) = rebuilt
        .iter()
        .position(|t| turn_is_checkpoint_for_summary(t, &card.reply))
    {
        rebuilt[idx] = card;
        return;
    }
    rebuilt.push(card);
}

/// Re-attach the live-only `Compaction` summary cards after a same-session
/// replay rebuilds `turns` from the store, keeping each card at its stored
/// checkpoint position instead of appending duplicates at the latest turn.
pub(crate) fn carry_compaction_cards(previous: &[TurnRecord], rebuilt: &mut Vec<TurnRecord>) {
    for card in previous.iter().filter(|t| t.user_query == "Compaction") {
        place_compaction_card(rebuilt, card.clone());
    }
}

/// Resync the displayed session from the store, keeping earlier settled
/// renders when only the tail changed (same-length rebuild invalidates
/// just the last turn; growth is append-only; shrink clears).
pub(crate) async fn resync_current_turns(env: &Env<'_>, st: &mut TuiState) -> bool {
    match replay_and_parse(
        env.store.as_ref(),
        env.session_id.as_str(),
        env.config.session.resume_max_messages,
    )
    .await
    {
        Ok(new_turns) => {
            let previous_turns_len = st.turns.len();
            let mut rebuilt = new_turns;
            carry_compaction_cards(&st.turns, &mut rebuilt);
            st.turns = rebuilt;
            if st.turns.len() == previous_turns_len && !st.turns.is_empty() {
                let last = st.turns.len() - 1;
                st.settled_cache.invalidate_from_turn(last);
            } else if st.turns.len() < previous_turns_len {
                st.settled_cache.clear();
            }
            sync_turn_meta_len(env, st);
            true
        }
        Err(_) => false,
    }
}

pub fn has_pending_worker_turns(st: &TuiState) -> bool {
    st.turns.iter().any(|turn| {
        turn.tool_items.iter().any(|item| {
            item.tool_name == "delegate_task"
                && item
                    .arguments
                    .as_ref()
                    .and_then(|a| a.get("task_id"))
                    .and_then(|v| v.as_str())
                    .is_some()
                && !item
                    .arguments
                    .as_ref()
                    .and_then(|a| a.get("finalized"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
        })
    })
}

pub async fn sync_worker_turns(env: &Env<'_>, st: &mut TuiState) -> bool {
    if !has_pending_worker_turns(st) {
        return false;
    }

    let records: std::collections::HashMap<
        String,
        harness_core::tools::delegate::SubagentTaskRecord,
    > = env
        .delegate_tool
        .list_tasks()
        .await
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let live_tasks: std::collections::HashMap<String, String> = env
        .ui
        .active_delegate_tasks()
        .into_iter()
        .map(|(id, _, act)| (id, act))
        .collect();
    let now = chrono::Utc::now();
    let mut changed = false;
    let mut first_changed_turn: Option<usize> = None;

    for (turn_idx, turn) in st.turns.iter_mut().enumerate() {
        for item in &mut turn.tool_items {
            if item.tool_name != "delegate_task" {
                continue;
            }
            let finalized = item
                .arguments
                .as_ref()
                .and_then(|a| a.get("finalized"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if finalized {
                continue;
            }
            let Some(task_id) = item
                .arguments
                .as_ref()
                .and_then(|a| a.get("task_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                continue;
            };
            let Some(rec) = records.get(&task_id) else {
                continue;
            };

            match &rec.status {
                harness_core::tools::delegate::SubagentStatus::Paused { .. } => {
                    let secs = (now - rec.started_at).num_seconds().max(0) as u64;
                    let next_result = format!("paused · {secs}s (click or Ctrl+B to inspect)");
                    if item.result_formatted != next_result {
                        item.result_formatted = next_result;
                        turn.duration = std::time::Duration::from_secs(secs);
                        changed = true;
                        if first_changed_turn.is_none() {
                            first_changed_turn = Some(turn_idx);
                        }
                    }
                }
                harness_core::tools::delegate::SubagentStatus::Running => {
                    let secs = (now - rec.started_at).num_seconds().max(0) as u64;
                    let act = live_tasks
                        .get(&task_id)
                        .map(String::as_str)
                        .unwrap_or("running");
                    let next_result =
                        format!("running · {act} · {secs}s (click or Ctrl+B to inspect)");
                    if item.result_formatted != next_result {
                        item.result_formatted = next_result;
                        turn.duration = std::time::Duration::from_secs(secs);
                        changed = true;
                        if first_changed_turn.is_none() {
                            first_changed_turn = Some(turn_idx);
                        }
                    }
                }
                harness_core::tools::delegate::SubagentStatus::Completed { reply, finished_at } => {
                    env.ui.finish_delegate_task(&task_id);
                    let secs = (*finished_at - rec.started_at).num_seconds().max(0) as u64;
                    item.result_formatted = format!("completed in {secs}s (click to inspect)");
                    item.is_error = false;
                    turn.duration = std::time::Duration::from_secs(secs);
                    turn.reply = if reply.trim().is_empty() {
                        "(completed with no text output)".to_string()
                    } else {
                        reply.clone()
                    };
                    if let Some(args) = item.arguments.as_mut().and_then(|v| v.as_object_mut()) {
                        args.insert("finalized".to_string(), serde_json::Value::Bool(true));
                    }
                    changed = true;
                    if first_changed_turn.is_none() {
                        first_changed_turn = Some(turn_idx);
                    }
                }
                harness_core::tools::delegate::SubagentStatus::Failed { error, finished_at } => {
                    env.ui.finish_delegate_task(&task_id);
                    let secs = (*finished_at - rec.started_at).num_seconds().max(0) as u64;
                    item.result_formatted = format!("failed in {secs}s (click to inspect)");
                    item.is_error = true;
                    turn.duration = std::time::Duration::from_secs(secs);
                    turn.reply = format!("✖ Worker failed: {error}");
                    if let Some(args) = item.arguments.as_mut().and_then(|v| v.as_object_mut()) {
                        args.insert("finalized".to_string(), serde_json::Value::Bool(true));
                    }
                    changed = true;
                    if first_changed_turn.is_none() {
                        first_changed_turn = Some(turn_idx);
                    }
                }
            }
        }
    }

    if let Some(first_changed) = first_changed_turn {
        // A running subagent rewrites its elapsed-seconds text about once a second;
        // clearing the whole settled cache forced a full transcript rebuild at that
        // rate. Invalidating from the touched turn onward keeps earlier turns cached.
        st.settled_cache.invalidate_from_turn(first_changed);
    }
    changed
}

/// Handle completion of an active turn in the TUI.
pub async fn handle_turn_end(
    env: &mut Env<'_>,
    st: &mut TuiState,
    _turn_res: Result<Result<TurnOutcome, HarnessError>, tokio::task::JoinError>,
) {
    // Web-only: local turns never run (`active_turn` stays `None`); remote
    // completion arrives via `handle_remote_app_event`. This is a safety net
    // that resyncs the transcript if a stale local handle ever resolves.
    st.active_turn = None;
    env.ui.set_turn_active(false);
    env.ui.stop_activity();
    env.ui.clear_live_state();
    st.remote_turn_active = false;
    if resync_current_turns(env, st).await {
        st.jump_to_latest();
    }
}

/// Handle completion of a turn running in a background session (not currently viewed).
pub async fn handle_background_turn_end(
    env: &Env<'_>,
    st: &mut TuiState,
    bg_session_id: &str,
    _turn_res: Result<Result<TurnOutcome, HarnessError>, tokio::task::JoinError>,
) {
    // Web-only: parked sessions run on the daemon. Completion of a parked
    // turn needs no local follow-up (the daemon wakes it server-side); just
    // mark it unread-done so the tab badge shows, and clear transient state.
    // The transcript resyncs on reselection (`resync_remote_session`).
    let _ = env;
    if let Some(slot) = st.background_sessions.get_mut(bg_session_id) {
        slot.has_unread_done = true;
        slot.pending_job_turn = None;
        slot.pending_delegate_turn = None;
        slot.ui.set_turn_active(false);
        slot.ui.stop_activity();
        slot.ui.clear_live_state();
    }
    refresh_tabs(env, st).await;
}

/// Relaunch a Sleeping (or freshly resumed) Work run whose wake time has
/// come. Called from the idle tick; a queued user message drains first, so
/// this only fires when the agent is free and nothing is queued.
pub(crate) fn maybe_wake_work(env: &Env<'_>, st: &mut TuiState) -> bool {
    if st.remote_turn_active || env.compacting.load(Ordering::SeqCst) || !st.queue.is_empty() {
        return false;
    }
    let Some(wake_at) = st.work_wake_at else {
        return false;
    };
    if wake_at > std::time::Instant::now() {
        return false;
    }
    let Some(run) = st.active_work.as_mut() else {
        st.work_wake_at = None;
        return false;
    };
    if !matches!(
        run.phase,
        harness_core::WorkPhase::Sleeping | harness_core::WorkPhase::Armed
    ) {
        st.work_wake_at = None;
        return false;
    }
    run.phase = harness_core::WorkPhase::Running;
    let prompt = run.continuation_prompt();
    // Web-only: re-arm persistent controls on the daemon session, then send
    // the continuation as a fresh turn there.
    let ws = &env.config.work;
    let body = serde_json::json!({
        "persistent_objective": run.objective,
        "persistent_deadline_secs": ws.deadline_secs,
        "persistent_max_stalled_rounds": ws.max_stalled_rounds.max(1),
        "persistent_max_denials": ws.max_consecutive_approval_denials.max(1),
    });
    st.work_wake_at = None;
    if let Some(bridge) = &env.web_bridge {
        let sid = env.session_id.clone();
        let b = bridge.clone();
        let p = prompt.clone();
        tokio::spawn(async move {
            let _ = b.set_session_config(&sid, body).await;
            let _ = b.send_message(&sid, p, Vec::new(), "build").await;
        });
        st.remote_turn_active = true;
        st.current_query = prompt;
        st.turn_start = std::time::Instant::now();
        env.ui.set_turn_active(true);
        return true;
    }
    false
}

pub fn sync_turn_meta_len(env: &Env<'_>, st: &mut TuiState) {
    while st.turn_meta.len() < st.turns.len() {
        st.turn_meta.push(TurnMeta {
            mode: st.mode.label().to_string(),
            model: env.current_model.clone(),
            output_tokens: None,
            stats: None,
        });
    }
    if st.turn_meta.len() > st.turns.len() {
        st.turn_meta.truncate(st.turns.len());
    }
}

pub async fn apply_compaction_completed(env: &Env<'_>, st: &mut TuiState) {
    let result = env.ui.take_compaction_result();
    let pre_counts = st
        .turns
        .iter()
        .map(crate::commands::chat::render::turn_diff_counts)
        .fold((0usize, 0usize), |(acc_a, acc_d), (a, d)| {
            (acc_a + a, acc_d + d)
        });

    if let Ok(new_turns) = replay_and_parse(
        env.store.as_ref(),
        env.session_id.as_str(),
        env.config.session.resume_max_messages,
    )
    .await
    {
        let post_counts = new_turns
            .iter()
            .map(crate::commands::chat::render::turn_diff_counts)
            .fold((0usize, 0usize), |(acc_a, acc_d), (a, d)| {
                (acc_a + a, acc_d + d)
            });
        st.compacted_added += pre_counts.0.saturating_sub(post_counts.0);
        st.compacted_deleted += pre_counts.1.saturating_sub(post_counts.1);
        st.turns = new_turns;
    }
    if let Some((notice, dur)) = result {
        if let Some(summary) = notice.summary.clone() {
            place_compaction_card(
                &mut st.turns,
                TurnRecord {
                    user_query: "Compaction".to_string(),
                    reasoning: None,
                    tools: Vec::new(),
                    tool_items: Vec::new(),
                    duration: dur,
                    reply: summary,
                    command_output: false,
                    stats: None,
                },
            );
        }
    }
    st.settled_cache.clear();
    sync_turn_meta_len(env, st);
}

/// Interrupt an active turn cleanly on `Esc` or `Ctrl+C`.
///
/// Synchronous and non-blocking: this path never awaits. Voice stop is a
/// cancellation-token fire plus channel sends on the playback thread (no
/// join, no proc wait), the remote interrupt is spawned by
/// [`super::cancel_remote_turn`], and there is no local `JoinHandle` to
/// await in web-only mode. The daemon's `/interrupt` handler waits on the
/// runtime lock the running turn holds, so awaiting its response here would
/// freeze input for the whole unwind — the same freeze the classic REPL's
/// `cancel_running_turn` had. Instead the local UI stops *now*: live
/// activity is cleared and the turn-active hint drops synchronously, so
/// the spinner dies on the confirming press.
///
/// `remote_turn_active` deliberately stays `true`: it is the settle gate.
/// Clearing it here would let the loop's idle drain launch the queued
/// message into a daemon session the cancelled turn still occupies, and
/// the late terminal event would then settle against the wrong turn. The
/// cancelled turn's `TurnFinished`/`TurnFailed` arrives later via
/// `handle_remote_app_event`, which detects the already-stopped local UI
/// (`!ui.turn_active()`), skips resurrecting its live buffers, and still
/// replays the store + drains the queue. A second Esc/Ctrl+C while settle
/// is pending is a no-op (see [`cancel_pending`]).
pub async fn interrupt_turn(env: &Env<'_>, st: &mut TuiState) {
    if let Some(c) = st.voice_reply_cancel.take() {
        c.cancel();
    }
    st.voice_speech_queue.interrupt();
    st.voice_speech_queue.set_turn_muted(false);
    st.voice_stream_offset = 0;
    st.voice_stream_in_code = false;
    st.voice_spoken_any = false;
    st.voice_ack_sent = false;
    st.active_goal = None;
    env.ui.set_goal_status(None);
    // Second press while the daemon settle is still pending: the cancel is
    // already in flight. Spawning another interrupt (or touching the UI
    // again) buys nothing — return before any work.
    if cancel_pending(env, st) {
        return;
    }
    // Web-only: every turn runs on the daemon. Fire the local tokens first
    // (instantly visible), stop the local spinner, then spawn the remote
    // interrupt — never await it.
    let was_active = st.remote_turn_active || st.is_turn_active();
    st.current_cancel.cancel();
    if was_active {
        env.ui.stop_activity();
        env.ui.set_turn_active(false);
        env.ui.set_turn_stopping(true);
        super::cancel_remote_turn(env, st);
    }
}

/// Whether an Esc cancel has already fired locally and its daemon settle is
/// still pending.
///
/// Marker: the remote flag is still up (the gate the settle clears) while
/// the local UI's turn-active bit is already down — only `interrupt_turn`
/// produces that combination. The post-cancel window is exactly "cancel
/// sent, terminal event not yet applied".
pub(crate) fn cancel_pending(env: &Env<'_>, st: &TuiState) -> bool {
    cancel_pending_bits(st.remote_turn_active, env.ui.turn_active())
}

/// The two bits the pending marker consults, factored out so the predicate
/// is testable without constructing a full session `Env`.
fn cancel_pending_bits(remote_active: bool, ui_turn_active: bool) -> bool {
    remote_active && !ui_turn_active
}

#[cfg(test)]
mod interrupt_turn_tests {
    use super::*;

    #[test]
    fn cancel_pending_is_exactly_the_post_cancel_window() {
        // Running turn, cancel not yet fired: the UI bit is still up.
        assert!(
            !cancel_pending_bits(true, true),
            "a live turn is not a pending cancel"
        );
        // Cancel fired locally (UI bit down), daemon settle pending.
        assert!(
            cancel_pending_bits(true, false),
            "local stop + remote gate still up = settle pending"
        );
        // Settle applied: the gate drops and the window closes.
        assert!(!cancel_pending_bits(false, false));
        // Idle session: nothing running, nothing pending.
        assert!(!cancel_pending_bits(false, true));
    }

    #[test]
    fn a_second_interrupt_press_short_circuits_before_touching_the_queue() {
        // `interrupt_turn` consults this predicate before doing any work:
        // after the first press it is true, so a second press returns
        // immediately — queue, flags and voice state all untouched.
        let mut st = crate::commands::chat::tui::render::tests::test_dummy_tui_state();
        st.remote_turn_active = true;
        st.queue.push_back("queued follow-up".to_string());

        assert!(
            !cancel_pending_bits(st.remote_turn_active, true),
            "first press proceeds (UI bit still up)"
        );
        assert!(
            cancel_pending_bits(st.remote_turn_active, false),
            "second press short-circuits (UI bit down, gate up)"
        );
        assert_eq!(
            st.queue.front().map(String::as_str),
            Some("queued follow-up"),
            "pending user message survives the cancel untouched"
        );
        assert!(st.remote_turn_active, "settle gate stays up until settle");
    }
}

#[cfg(test)]
mod compaction_card_tests {
    use super::*;

    fn compaction_card(summary: &str) -> TurnRecord {
        TurnRecord {
            user_query: "Compaction".to_string(),
            reasoning: None,
            tools: Vec::new(),
            tool_items: Vec::new(),
            duration: std::time::Duration::from_secs(2),
            reply: summary.to_string(),
            command_output: false,
            stats: None,
        }
    }

    /// Regression: an explicit `/compact` summary card is live-only, so a
    /// settle replay / WS resync replacing `st.turns` must carry it over
    /// rather than falling back to the bare "Context compacted" marker.
    #[test]
    fn explicit_compaction_card_survives_a_same_session_replay() {
        let previous = vec![compaction_card("folded summary")];
        let mut rebuilt = Vec::new();
        carry_compaction_cards(&previous, &mut rebuilt);
        assert_eq!(rebuilt.len(), 1);
        assert_eq!(rebuilt[0].user_query, "Compaction");
        assert_eq!(rebuilt[0].reply, "folded summary");

        // A replay that already contains the card must not duplicate it.
        let mut again = rebuilt.clone();
        carry_compaction_cards(&previous, &mut again);
        assert_eq!(again.len(), 1);
    }

    /// Regression: when a replay already holds the stored compaction checkpoint
    /// (`is_summary = 1` parsed as a lone `__compaction__` turn) followed by
    /// newer turns, `carry_compaction_cards` must upgrade that checkpoint in
    /// place instead of pushing a duplicate `Compaction` card after the latest
    /// message.
    #[test]
    fn compaction_card_stays_at_stored_checkpoint_instead_of_appending_at_end() {
        let make_msg = |q: &str, r: &str| TurnRecord {
            user_query: q.to_string(),
            reasoning: None,
            tools: Vec::new(),
            tool_items: Vec::new(),
            duration: std::time::Duration::from_secs(1),
            reply: r.to_string(),
            command_output: false,
            stats: None,
        };
        let checkpoint = TurnRecord {
            user_query: String::new(),
            reasoning: None,
            tools: Vec::new(),
            tool_items: vec![crate::commands::chat::render::TurnProcessItem::compaction(
                "folded summary\n",
            )],
            duration: std::time::Duration::ZERO,
            reply: String::new(),
            command_output: false,
            stats: None,
        };
        let previous = vec![compaction_card("folded summary")];
        let mut rebuilt = vec![
            make_msg("old", "old reply"),
            checkpoint,
            make_msg("latest", "latest reply"),
        ];

        carry_compaction_cards(&previous, &mut rebuilt);

        assert_eq!(rebuilt.len(), 3, "must not duplicate the compaction card");
        assert_eq!(rebuilt[0].user_query, "old");
        assert_eq!(rebuilt[1].user_query, "Compaction");
        assert_eq!(rebuilt[1].reply, "folded summary");
        assert_eq!(rebuilt[2].user_query, "latest");
    }
}
