//! sessions

use super::*;

pub async fn refresh_tabs(env: &Env<'_>, st: &mut TuiState) {
    // Throttle to at most once per 500ms: bursts coalesce into the first
    // refresh, and the next call after the window picks up the latest
    // store state. The guard is dropped before any await.
    static LAST_TAB_REFRESH: std::sync::OnceLock<std::sync::Mutex<Option<std::time::Instant>>> =
        std::sync::OnceLock::new();
    {
        let mut last = LAST_TAB_REFRESH
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if last.is_some_and(|prev| now.duration_since(prev) < std::time::Duration::from_millis(500))
        {
            return;
        }
        *last = Some(now);
    }
    let sessions = env.store.list().await.unwrap_or_default();
    apply_session_tabs(env, st, sessions).await;
}

/// Pure tab-list derivation from a session listing (split out so the settle
/// path can refresh tabs off-loop without re-deriving inline).
pub(crate) async fn apply_session_tabs(
    env: &Env<'_>,
    st: &mut TuiState,
    sessions: Vec<harness_core::SessionRecord>,
) {
    let non_worker: Vec<_> = sessions
        .into_iter()
        .filter(|s| (s.is_user_visible() && s.message_count > 0) || s.id == *env.session_id)
        .collect();
    st.total_sessions_count = non_worker.len();

    // Show up to 6 most recent non-worker sessions (oldest-to-newest left-to-right, active on right if fresh).
    let mut tabs: Vec<SessionTab> = non_worker
        .iter()
        .take(6)
        .map(|s| {
            let title = if !s.name.is_empty() {
                s.name.clone()
            } else if !s.title.is_empty() {
                s.title.clone()
            } else {
                "+ New session".to_string()
            };
            SessionTab {
                id: s.id.clone(),
                title,
            }
        })
        .collect();
    tabs.reverse();

    if !tabs.iter().any(|t| t.id == *env.session_id) {
        let cur_title = env
            .store
            .get(env.session_id)
            .await
            .map(|s| {
                if !s.name.is_empty() {
                    s.name
                } else if !s.title.is_empty() {
                    s.title
                } else {
                    "+ New session".to_string()
                }
            })
            .unwrap_or_else(|_| "+ New session".to_string());
        tabs.push(SessionTab {
            id: env.session_id.clone(),
            title: cur_title,
        });
    }

    st.tabs = tabs;
}

/// Update `st.slash_popup.matches` for the current composer text.
pub fn sync_slash_popup(env: &Env<'_>, st: &mut TuiState) {
    if !st.composer.text.starts_with('/')
        || st.composer.text.contains('\n')
        || st.composer.text[1..].contains(' ')
    {
        st.slash_popup.matches.clear();
        st.slash_popup.selected = 0;
        st.slash_popup.dismissed = false;
        return;
    }

    let query = st.composer.text.to_ascii_lowercase();
    let skills_arc = env.skills_arc.clone();
    let skills: &[harness_plugins::Skill] = skills_arc.as_deref().map(Vec::as_slice).unwrap_or(&[]);
    let all = command_entries(
        env.config,
        skills,
        env.feature_toggles
            .enabled(crate::commands::chat::commands::Feature::Skills),
    );
    let filtered: Vec<_> = all
        .into_iter()
        .filter(|e| e.name.to_ascii_lowercase().starts_with(&query))
        .collect();
    st.slash_popup.matches = filtered;
    if st.slash_popup.selected >= st.slash_popup.matches.len() {
        st.slash_popup.selected = 0;
    }
}

/// Switch the working mode (`Default` -> `Work` -> `Plan`) and sync the
/// mode flags + UI status.
///
/// Approvals are a separate axis (`/approvals`): this function must never
/// touch `allow_all_session` / the approval policy. The `yolo` badge simply
/// reflects the current approvals state, whatever the mode.
///
/// Announcement invariant: a user-initiated change (mode actually differs)
/// emits one explicit `Working mode changed to X` transient notice so the
/// current mode is never assumed. Reapplies with the same mode (session
/// restore/switch/new carry the client-side mode) stay silent — no spam.
pub fn apply_agent_mode(env: &Env<'_>, st: &mut TuiState, mode: AgentMode) {
    let previous = st.mode;
    st.mode = mode;
    env.plan_mode
        .store(mode == AgentMode::Plan, Ordering::SeqCst);
    env.work_mode
        .store(mode == AgentMode::Work, Ordering::SeqCst);
    env.ui.set_plan_mode(mode == AgentMode::Plan);
    env.ui.set_work_mode(mode == AgentMode::Work);
    env.ui
        .set_yolo(env.allow_all_session.load(Ordering::SeqCst));

    // Leaving Work mode stops the loop; entering it never starts one on its
    // own (that needs an objective: /work <objective>, an active /goal, or a
    // submitted prompt — see handle_turn_end).
    if mode != AgentMode::Work {
        if let Some(mut run) = st.active_work.take() {
            run.phase = harness_core::WorkPhase::Stopped;
            st.work_wake_at = None;
            // Disarm the in-turn persistent controls too: a running persistent
            // turn then ends on its next plain answer instead of being kept
            // open by a run the user just stopped. Web-only: the controls
            // live on the daemon session.
            if let Some(bridge) = &env.web_bridge {
                let sid = env.session_id.clone();
                let b = bridge.clone();
                tokio::spawn(async move {
                    let _ = b
                        .set_session_config(&sid, serde_json::json!({ "persistent_disarm": true }))
                        .await;
                });
            }
        }
    } else if let Some(run) = &st.active_work {
        // Entering Work with an armed run (explicit /work <objective>):
        // arm the agent's persistent controls so the turn stays open. The
        // agent is behind a mutex, so arm from a spawned task; the launch
        // that follows in the same command races it harmlessly (arming is
        // read per model call, so a late arm still applies mid-turn).
        let ws = &env.config.work;
        let body = serde_json::json!({
            "persistent_objective": run.objective,
            "persistent_deadline_secs": ws.deadline_secs,
            "persistent_max_stalled_rounds": ws.max_stalled_rounds.max(1),
            "persistent_max_denials": ws.max_consecutive_approval_denials.max(1),
        });
        if let Some(bridge) = &env.web_bridge {
            let sid = env.session_id.clone();
            let b = bridge.clone();
            tokio::spawn(async move {
                let _ = b.set_session_config(&sid, body).await;
            });
        }
    }
    super::sync_working_mode_remote(env, st);
    if let Some(notice) = mode_change_notice(previous, mode) {
        env.ui.set_transient_error(Some(notice));
    }
}

/// The announcement for a mode transition: `Some` only when the mode
/// actually changed (user-initiated), `None` on same-mode reapplies
/// (session restore/switch/new). Pure so the invariant is unit-testable
/// without a full `Env`.
fn mode_change_notice(previous: AgentMode, next: AgentMode) -> Option<String> {
    if next != previous {
        Some(format!("Working mode changed to {}", next.label()))
    } else {
        None
    }
}

/// Build the [`harness_core::PersistentControls`] for a Work objective from
/// config knobs. Token budget has no config knob today (unbounded); the
/// deadline and stall/denial caps come from `work:` settings.
pub fn persistent_controls_for(
    settings: &harness_core::WorkSettings,
    objective: &str,
) -> harness_core::PersistentControls {
    harness_core::PersistentControls::new(
        objective,
        None,
        settings.deadline_secs,
        settings.max_stalled_rounds.max(1),
        settings.max_consecutive_approval_denials.max(1) as u64,
    )
}

/// Set the approval level for this session (`/approvals`, popup `[a]`,
/// `/yolo`, Tab). Approval-only: never touches the working mode. Callers
/// sync the change to the daemon via `sync_approval_level_remote`, which
/// persists it on the session row so it restores on reopen/switch like
/// thinking level and working mode. Silent on success: the level token beside
/// the thinking level already shows the new level, so no status text is
/// spawned into the conversation. An error is returned when a hard config
/// deny keeps the gate on regardless.
pub fn set_approval_level(env: &Env<'_>, level: harness_core::ApprovalLevel) -> Result<(), String> {
    use harness_core::{ApprovalLevel, ApprovalMode};
    if level == ApprovalLevel::Yolo && env.config.tools.approval == ApprovalMode::Deny {
        return Err(
            "approval level cannot be yolo: tools.approval=deny is a hard deny in config"
                .to_string(),
        );
    }
    env.set_approval_level(level);
    Ok(())
}

/// Sync the current local approval level to `luna web` when a remote bridge is attached.
pub(crate) fn sync_approval_level_remote(env: &Env<'_>, _st: &TuiState) {
    let Some(bridge) = env.web_bridge.clone() else {
        return;
    };
    let sid = env.session_id.clone();
    let level = env.approval_level();
    let ui = env.ui.clone();
    tokio::spawn(async move {
        if let Err(err) = bridge.set_session_approvals(&sid, level).await {
            ui.set_transient_error(Some(err));
        }
    });
}

/// Turn approvals on/off for this session (`/approvals on|off`, popup `[a]`).
/// `on` maps to `ask`, `off` maps to `yolo` (back-compat).
pub fn set_approvals(env: &Env<'_>, enabled: bool) -> Result<(), String> {
    use harness_core::ApprovalMode;
    if !enabled && env.config.tools.approval == ApprovalMode::Deny {
        return Err(
            "approvals cannot be turned off: tools.approval=deny is a hard deny in config"
                .to_string(),
        );
    }
    set_approval_level(
        env,
        if enabled {
            harness_core::ApprovalLevel::Ask
        } else {
            harness_core::ApprovalLevel::Yolo
        },
    )
}

/// Cycle ask -> auto -> yolo -> ask for this session (Tab, bare
/// `/approvals`); see [`set_approval_level`].
pub fn cycle_approvals(env: &Env<'_>) -> Result<(), String> {
    use harness_core::ApprovalMode;
    if env.config.tools.approval == ApprovalMode::Deny {
        return Err(
            "approval level cannot be changed: tools.approval=deny is a hard deny in config"
                .to_string(),
        );
    }
    env.cycle_approval_level();
    Ok(())
}

/// Park the currently displayed session into `st.background_sessions` so we can switch away
/// without interrupting an active turn or losing its live state.
pub(crate) fn park_current_session(env: &Env<'_>, st: &mut TuiState) {
    let old_id = env.session_id.clone();
    let fresh_idle = IdleMemoryPass::new(0);
    let mut pending_modals = std::mem::take(&mut st.pending_modals);
    // Park any open modal for handoff to the backend slot: interactive
    // (Approval/Clarify/Sudo) go to `pending_modals` so the blocked oneshot
    // survives the switch; anything else (SessionPicker, CommandPalette, ...)
    // is transient picker state belonging to the old session and is dropped.
    // Leaving a picker in `st.modal` after parking would block
    // `promote_pending_modal()` on the next session forever: guard checks
    // `ActiveModal::None`, so a stale picker hides the restored session's
    // queued popup (the "no popup appeared when I got back" bug).
    {
        let modal = std::mem::replace(&mut st.modal, ActiveModal::None);
        match modal {
            ActiveModal::Approval {
                request_id,
                req,
                resp_tx,
                ..
            } => {
                pending_modals.push_front(
                    crate::commands::chat::tui::state::PendingModal::Approval {
                        request_id,
                        req,
                        resp_tx,
                    },
                );
            }
            ActiveModal::Clarify {
                request_id,
                req,
                resp_tx,
                ..
            } => {
                pending_modals.push_front(
                    crate::commands::chat::tui::state::PendingModal::Clarify {
                        request_id,
                        req,
                        resp_tx,
                    },
                );
            }
            ActiveModal::Sudo {
                request_id,
                prompt,
                resp_tx,
                ..
            } => {
                pending_modals.push_front(crate::commands::chat::tui::state::PendingModal::Sudo {
                    request_id,
                    prompt,
                    resp_tx,
                });
            }
            _ => {}
        }
    }

    let slot = BackgroundSession {
        session_id: old_id.clone(),
        ui: env.ui.clone(),
        in_flight_tools: env.in_flight_tools.clone(),
        compacting: env.compacting.clone(),
        provider: env.current_provider.clone(),
        model: env.current_model.clone(),
        reasoning_effort: st.reasoning_effort,
        mode: st.mode,
        approval_level: env.approval_level(),
        turns: std::mem::take(&mut st.turns),
        turn_meta: std::mem::take(&mut st.turn_meta),
        settled_cache: std::mem::take(&mut st.settled_cache),
        expanded_thinking: std::mem::take(&mut st.expanded_thinking),
        expanded_tools: std::mem::take(&mut st.expanded_tools),
        expanded_turns: std::mem::take(&mut st.expanded_turns),
        collapsed_turns: std::mem::take(&mut st.collapsed_turns),
        expanded_live_thinking: std::mem::take(&mut st.expanded_live_thinking),
        expanded_live_tools: std::mem::take(&mut st.expanded_live_tools),
        live_thinking_view: st.live_thinking_view,
        scroll_from_bottom: st.scroll_from_bottom,
        scroll_anchor_top: st.scroll_anchor_top,
        queue: std::mem::take(&mut st.queue),
        deferred_commands: std::mem::take(&mut st.deferred_commands),
        decision_gate: st.decision_gate.take(),
        remote_turn_active: st.remote_turn_active,
        settle_replay: st.settle_replay.take(),
        active_goal: st.active_goal.take(),
        active_work: st.active_work.take(),
        work_wake_at: st.work_wake_at.take(),
        current_query: std::mem::take(&mut st.current_query),
        turn_start: st.turn_start,
        idle_pass: std::mem::replace(&mut st.idle_pass, fresh_idle),
        pending_images: st.pending_images.clone(),
        pending_job_turn: st.pending_job_turn.take(),
        pending_delegate_turn: st.pending_delegate_turn.take(),
        last_watchdog_sweep: st.last_watchdog_sweep.take(),
        watchdog_known_jobs: std::mem::take(&mut st.watchdog_known_jobs),
        watchdog_known_subs: std::mem::take(&mut st.watchdog_known_subs),
        memory_project_filter: st.memory_project_filter.take(),
        feature_toggles: env.feature_toggles.snapshot(),
        compacted_added: st.compacted_added,
        compacted_deleted: st.compacted_deleted,
        session_max_added: st.session_max_added,
        session_max_deleted: st.session_max_deleted,
        pending_modals,
        has_unread_done: false,
        active_orchestrator: st.active_orchestrator.take(),
        phase: st.phase,
        handoff_streak: st.handoff_streak,
        session_lock: st.session_lock.take(),
    };
    st.background_sessions.insert(old_id, slot);
}

/// Park the current session if it contains conversation messages; otherwise discard and delete
/// it from the session store so abandoned/empty sessions never pollute history.
pub(crate) async fn park_or_discard_current_session(env: &Env<'_>, st: &mut TuiState) {
    let old_id = env.session_id.clone();
    let old_is_empty = st.turns.is_empty()
        && !st.is_turn_active()
        && st.queue.is_empty()
        && env
            .store
            .get(&old_id)
            .await
            .map(|r| r.message_count == 0)
            .unwrap_or(true);

    if old_is_empty {
        let _ = env.store.delete_session(&old_id).await;
        st.tabs.retain(|t| t.id != old_id);
        // The discarded session's deferred commands/gate die with it — they
        // are per-session state and must never drain into the next session.
        st.deferred_commands.clear();
        st.decision_gate = None;
    } else {
        park_current_session(env, st);
    }
}

/// Replace per-session shared handles (`ui`, `in_flight_tools`, `compacting`) so a cold or new
/// session never shares live buffers or flags with the outgoing parked session.
fn reset_session_env_slots(env: &mut Env<'_>) {
    let tui_notify = env.ui.tui_notifier();
    let fresh_ui = Arc::new(crate::commands::chat::ui::ChatUi::new_with_tui_notify(
        true, tui_notify,
    ));
    fresh_ui.set_tui_mode(env.ui.is_tui_mode());
    env.ui = fresh_ui;
    env.in_flight_tools = Arc::new(std::sync::Mutex::new(Vec::new()));
    env.compacting = Arc::new(std::sync::atomic::AtomicBool::new(false));
}

async fn sync_sticky_reasoning_effort(
    env: &Env<'_>,
    session_id: &str,
    previous: Option<harness_core::ReasoningEffort>,
    sticky: Option<harness_core::ReasoningEffort>,
) {
    if previous == sticky {
        return;
    }
    env.agent.lock().await.set_reasoning_effort(sticky);
    if let Some(bridge) = env.web_bridge.clone() {
        let sid = session_id.to_string();
        let eff = sticky.map(|e| e.to_string());
        tokio::spawn(async move {
            let _ = bridge.set_session_reasoning(&sid, eff).await;
        });
    }
}

pub(crate) async fn restore_background_session(
    env: &mut Env<'_>,
    st: &mut TuiState,
    slot: BackgroundSession,
) {
    *env.session_id = slot.session_id;
    env.ui = slot.ui;
    env.in_flight_tools = slot.in_flight_tools;
    env.compacting = slot.compacting;
    *env.current_provider = slot.provider;
    *env.current_model = slot.model;
    // Keep `st.reasoning_effort` sticky across session switches (like
    // `process_expanded`): sync the live agents instead of restoring the slot.
    let sid = env.session_id.clone();
    sync_sticky_reasoning_effort(env, &sid, slot.reasoning_effort, st.reasoning_effort).await;
    st.mode = slot.mode;
    env.set_approval_level(slot.approval_level);
    env.ui
        .set_yolo(slot.approval_level == harness_core::ApprovalLevel::Yolo);
    st.turns = slot.turns;
    st.turn_meta = slot.turn_meta;
    st.settled_cache = slot.settled_cache;
    st.live_content_cache = crate::commands::chat::tui::state::LiveContentCache::default();
    st.live_reasoning_cache = crate::commands::chat::tui::state::LiveReasoningCache::default();
    st.active_item_cache.clear();
    st.expanded_thinking = slot.expanded_thinking;
    st.expanded_tools = slot.expanded_tools;
    st.expanded_turns = slot.expanded_turns;
    st.collapsed_turns = slot.collapsed_turns;
    st.expanded_live_thinking = slot.expanded_live_thinking;
    st.expanded_live_tools = slot.expanded_live_tools;
    st.live_thinking_view = slot.live_thinking_view;
    // `process_expanded` is sticky TuiState, not per-parked-session state:
    // never restore an older slot value over the user's current choice.
    st.scroll_from_bottom = slot.scroll_from_bottom;
    st.scroll_anchor_top = slot.scroll_anchor_top;
    st.selection = None;
    st.pending_transcript_click = None;
    st.selection_notice = None;
    st.queue = slot.queue;
    st.deferred_commands = slot.deferred_commands;
    st.decision_gate = slot.decision_gate;
    st.current_cancel = CancellationToken::new();
    st.active_turn = None;
    st.active_goal = slot.active_goal;
    st.active_work = slot.active_work;
    st.work_wake_at = slot.work_wake_at;
    st.current_query = slot.current_query;
    st.turn_start = slot.turn_start;
    st.idle_pass = slot.idle_pass;
    st.pending_images = slot.pending_images;
    st.pending_job_turn = slot.pending_job_turn;
    st.pending_delegate_turn = slot.pending_delegate_turn;
    st.last_watchdog_sweep = slot.last_watchdog_sweep;
    st.watchdog_known_jobs = slot.watchdog_known_jobs;
    st.watchdog_known_subs = slot.watchdog_known_subs;
    st.memory_project_filter = slot.memory_project_filter;
    st.compacted_added = slot.compacted_added;
    st.compacted_deleted = slot.compacted_deleted;
    st.session_max_added = slot.session_max_added;
    st.session_max_deleted = slot.session_max_deleted;
    st.diff_anim_from_added = slot.session_max_added;
    st.diff_anim_from_deleted = slot.session_max_deleted;
    st.diff_anim_target_added = slot.session_max_added;
    st.diff_anim_target_deleted = slot.session_max_deleted;
    st.diff_anim_start = None;
    st.pending_modals = slot.pending_modals;
    if let Some(mut orphans) = st.orphan_pending_modals.remove(env.session_id.as_str()) {
        // Orphans arrived while this session was neither displayed nor
        // parked (or before its slot existed); they retain arrival order
        // ahead of anything queued since restore began.
        let mut adopted = std::mem::take(&mut st.pending_modals);
        orphans.append(&mut adopted);
        st.pending_modals = orphans;
    }
    st.session_lock = slot.session_lock;
    st.remote_turn_active = slot.remote_turn_active;
    st.settle_replay = slot.settle_replay;
    if let Some(ref bridge) = env.web_bridge {
        bridge.set_session(env.session_id.as_str());
    }
    st.active_orchestrator = slot
        .active_orchestrator
        .or_else(|| super::orchestrator::load_session_orchestrator(env.config, env.session_id));
    if let Some(ref name) = st.active_orchestrator {
        if let Some(orch) = env.config.orchestrators.get(name) {
            // No subagent pool: the executor model takes over this session by provider switch
            // (`enter_phase`), it is never spawned as a `delegate_task` child.
            // Resume in the phase the session was parked in: a hand-off may have landed (or be
            // about to) while it was in the background, and relabelling it planner here would
            // run the executor's stint on the planner's prompt and tools.
            st.phase = slot.phase;
            st.handoff_streak = slot.handoff_streak;
            let prompt_block = match slot.phase {
                super::orchestrator::Phase::Executor => {
                    super::orchestrator::build_phase_block(name, orch, slot.phase)
                }
                super::orchestrator::Phase::Planner => {
                    super::orchestrator::build_orchestrator_prompt_block(name, orch)
                }
            };
            // Web-only: prompt block + phase toolset live on the daemon session.
            // Spawned: the bridge round-trip must not block the loop (the
            // `session_switching` flag stays set until the deferred resync
            // lands, but the in-memory swap itself is instant).
            if let Some(bridge) = &env.web_bridge {
                let prompt_key = match slot.phase {
                    super::orchestrator::Phase::Planner => "orchestrator_prompt",
                    super::orchestrator::Phase::Executor => "orchestrator_plain_prompt",
                };
                let tools_mode = match slot.phase {
                    super::orchestrator::Phase::Planner => "planner",
                    super::orchestrator::Phase::Executor => "executor",
                };
                let b = bridge.clone();
                let sid = env.session_id.clone();
                tokio::spawn(async move {
                    let _ = b
                        .set_session_config(
                            &sid,
                            serde_json::json!({
                                "subagent_pool": [],
                                prompt_key: prompt_block,
                                "orchestrator_tools": tools_mode,
                            }),
                        )
                        .await;
                });
            }
        }
    } else {
        // Web-only: clear any parked orchestrator state on the daemon session.
        // Spawned: must not block the loop (see above).
        if let Some(bridge) = &env.web_bridge {
            let b = bridge.clone();
            let sid = env.session_id.clone();
            tokio::spawn(async move {
                let _ = b
                    .set_session_config(
                        &sid,
                        serde_json::json!({
                            "subagent_pool": [],
                            "orchestrator_clear": true,
                            "orchestrator_tools": "off",
                        }),
                    )
                    .await;
            });
        }
    }
    st.promote_pending_modal();
    st.diff_anim_from_added = slot.session_max_added;
    st.diff_anim_from_deleted = slot.session_max_deleted;
    st.diff_anim_start = None;
    env.feature_toggles.restore(slot.feature_toggles);

    env.todo_scope.set_session(env.session_id.as_str());
    todo::refresh_panel(&env.ui, &env.todo_scope);
    apply_agent_mode(env, st, st.mode);
    if env.web_bridge.is_some() && st.active_turn.is_none() {
        // Deferred: the full replay+parse runs on a background task and
        // lands as a same-session `Prepared` load (see `spawn_cached_resync`).
        // The caller set `session_switching` before this restore, so the
        // loop paints the loading screen — never a frozen old frame — while
        // a busy long session's transcript replays.
        spawn_cached_resync(env, st);
    } else {
        // No web bridge: nothing to resync from the daemon, and no deferred
        // replay is coming to clear the flag — hydrate is an immediate
        // no-op here (it early-returns without a bridge), then drop the
        // flag the caller set so the loading screen cannot stick.
        super::hydrate_remote_active_turn(env, st).await;
        let target = env.session_id.clone();
        clear_switching_if_mine(&mut st.session_switching, &target);
    }
}

/// Whether `pending` is the in-flight switch for `target_id`.
fn switching_is_mine(
    pending: Option<&crate::commands::chat::tui::state::SessionSwitching>,
    target_id: &str,
) -> bool {
    pending.is_some_and(|p| p.target_id == target_id)
}

/// Clear the loading flag only when it belongs to `target_id`'s switch. A
/// stale/duplicate load landing must never clear a newer switch's flag (the
/// old `take()`-at-entry did exactly that).
fn clear_switching_if_mine(
    pending: &mut Option<crate::commands::chat::tui::state::SessionSwitching>,
    target_id: &str,
) {
    if switching_is_mine(pending.as_ref(), target_id) {
        *pending = None;
    }
}

/// Begin a session switch: set the loading flag (title captured from the tab
/// strip, target id as fallback) BEFORE any load work is spawned/applied, so
/// the loop's next frame paints the loading screen. Returns `false` without
/// touching state when a switch is already in flight (one at a time).
fn begin_session_switching(
    pending: &mut Option<crate::commands::chat::tui::state::SessionSwitching>,
    tabs: &[SessionTab],
    target_id: &str,
) -> bool {
    if pending.is_some() {
        return false;
    }
    let title = tabs
        .iter()
        .find(|t| t.id == target_id)
        .map(|t| t.title.clone())
        .unwrap_or_else(|| target_id.to_string());
    *pending = Some(crate::commands::chat::tui::state::SessionSwitching {
        target_id: target_id.to_string(),
        title,
        started: std::time::Instant::now(),
    });
    true
}

/// How `apply_session_load` must route a prepared load. Pure so the
/// flag-ordering invariants are unit-testable without a full `Env`/`TuiState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreparedAction {
    /// A different switch is pending (or this load is a leftover): drop the
    /// load and leave the pending switch's flag alone.
    Stale,
    /// Target is already the displayed session: this is the deferred resync
    /// of a parked restore landing — swap transcripts in place, no re-park.
    RefreshSameSession,
    /// Normal cold switch: park the outgoing session and swap.
    ApplyCold,
}

fn prepared_action(
    pending: Option<&crate::commands::chat::tui::state::SessionSwitching>,
    target_id: &str,
    current_id: &str,
) -> PreparedAction {
    if let Some(p) = pending {
        if p.target_id != target_id {
            return PreparedAction::Stale;
        }
    }
    if target_id == current_id {
        PreparedAction::RefreshSameSession
    } else {
        PreparedAction::ApplyCold
    }
}

/// Refresh the delegate-task list for the (newly) current session on a
/// background task instead of awaiting the daemon HTTP fetch on the event
/// loop.
fn spawn_delegate_sync(env: &Env<'_>) {
    let Some(bridge) = env.web_bridge.clone() else {
        env.ui.set_transient_error(Some(
            "luna web daemon is not connected; subagent list unavailable".into(),
        ));
        return;
    };
    let ui = env.ui.clone();
    let sid = env.session_id.clone();
    tokio::spawn(async move {
        if let Some(tasks) = bridge.fetch_session_tasks(&sid).await {
            for rec in &tasks {
                use harness_core::tools::delegate::SubagentStatus;
                let label = match super::settings::worker_label_from_context(rec.context.as_deref())
                {
                    Some(worker) => {
                        let name = worker.strip_prefix("worker:").unwrap_or(&worker);
                        format!("[{name}] {}", rec.goal)
                    }
                    None => rec.goal.clone(),
                };
                if matches!(rec.status, SubagentStatus::Running) {
                    ui.start_delegate_task(&rec.id, &label);
                } else {
                    ui.finish_delegate_task(&rec.id);
                }
            }
        }
    });
}

/// Refresh the tab strip off-loop (list on a spawned task, applied by the
/// loop's `tabs_refresh_rx` arm) instead of awaiting the all-sessions
/// listing inside a switch. Mirrors `refresh_tabs_after_settle` (remote.rs).
fn spawn_tabs_refresh(env: &Env<'_>, st: &TuiState) {
    let store = env.store.clone();
    let tx = st.tabs_refresh_tx.clone();
    tokio::spawn(async move {
        if let Ok(sessions) = store.list().await {
            let _ = tx.send(sessions);
        }
    });
}

/// Deferred transcript resync for a parked-session restore: replay + parse
/// the target's transcript on a background task (parse on the blocking pool)
/// and hand the result to the loop as a same-session `Prepared` load, which
/// `apply_session_load` swaps in without re-parking. The loading flag set by
/// the caller stays up until that lands, so retrying a busy long session
/// never freezes the loop on a store replay. Also refreshes the bridge's
/// busy-session map (tab badges) off-loop, as the old inline resync did.
fn spawn_cached_resync(env: &Env<'_>, st: &TuiState) {
    let tx = st.session_load_tx.clone();
    let store = env.store.clone();
    let config = env.config.clone();
    let discovery = env.discovery.clone();
    let cred_manager = env.cred_manager.clone();
    let current_provider = env.current_provider.clone();
    let current_model = env.current_model.clone();
    let bridge = env.web_bridge.clone();
    let mode_label = st.mode.label().to_string();
    let target = env.session_id.clone();
    tokio::spawn(async move {
        let load = async {
            let record = store.get(&target).await?;
            for (prov, cred_id) in &record.credential_priorities {
                cred_manager.set_session_priority_credential(&target, prov, cred_id);
            }
            let (target_provider, target_model) = match record.model.clone() {
                Some((p, m)) if !p.is_empty() && !m.is_empty() => (p, m),
                _ => (current_provider.clone(), current_model.clone()),
            };
            let replayed = store
                .replay_display(&target, config.session.resume_max_messages, None)
                .await?;
            let history = replayed.history;
            let turns = tokio::task::spawn_blocking(move || parse_turns_from_history(&history))
                .await
                .map_err(|e| HarnessError::Io(format!("transcript parse task failed: {e}")))?;
            let ctx_max =
                context_window_for(&config, discovery.as_ref(), &target_provider, &target_model);
            let turn_meta: Vec<TurnMeta> = turns
                .iter()
                .map(|_| TurnMeta {
                    mode: mode_label.clone(),
                    model: target_model.clone(),
                    output_tokens: None,
                    stats: None,
                })
                .collect();
            Ok::<_, HarnessError>(crate::commands::chat::tui::state::SessionLoad::Prepared {
                target_id: target.clone(),
                record: Box::new(record),
                target_provider,
                target_model,
                turns,
                turn_meta,
                ctx_max,
            })
        }
        .await;
        if let Some(b) = &bridge {
            b.refresh_busy_sessions().await;
        }
        let msg = match load {
            Ok(prepared) => prepared,
            Err(e) => crate::commands::chat::tui::state::SessionLoad::Failed {
                target_id: target,
                error: e.to_string(),
            },
        };
        let _ = tx.send(msg);
    });
}

/// Switch the active TUI session in-place without leaving the alternate screen.
/// Works even while the current session is running a turn in the background.
///
/// Both paths set `session_switching` first, so the loop paints the
/// chilling-Luna loading screen (`main_activity` ticks the spinner) before
/// any load result can apply:
/// - Cold sessions spawn lock/get/replay/parse on a background task and
///   return immediately; [`apply_session_load`] swaps when it lands.
/// - Cached (parked) sessions restore their in-memory slot synchronously
///   (moves only, no replay), then defer the transcript resync to
///   [`spawn_cached_resync`]; the flag stays up until that same-session
///   refresh lands. The parked path previously skipped the flag entirely
///   and awaited the full resync inline — the "loading worked once, then
///   froze" bug (first visit = cold/spinner, revisits = parked/freeze).
///
/// Failure surfaces as a transient error and clears the flag; the picker the
/// user came from is the caller's to restore (same contract as before).
pub async fn switch_to_session(
    env: &mut Env<'_>,
    st: &mut TuiState,
    target_id: &str,
) -> Result<(), HarnessError> {
    if target_id == *env.session_id {
        return Ok(());
    }
    // One switch at a time: a second click while loading is ignored rather
    // than racing two applies onto the same loop.
    if st.session_switching.is_some() {
        return Ok(());
    }

    if let Some(existing) = st.background_sessions.remove(target_id) {
        begin_session_switching(&mut st.session_switching, &st.tabs, target_id);
        park_or_discard_current_session(env, st).await;
        restore_background_session(env, st, existing).await;
        st.promote_pending_modal();
        spawn_delegate_sync(env);
        let ui_bg = env.ui.clone();
        let prov_bg = env.current_provider.clone();
        let mod_bg = env.current_model.clone();
        let cred_bg = env.cred_manager.clone();
        let sid_bg = env.session_id.clone();
        tokio::spawn(async move {
            refresh_antigravity_status_if_needed(
                &ui_bg,
                &prov_bg,
                &mod_bg,
                &cred_bg,
                Some(&sid_bg),
            )
            .await;
        });
        if !st.tabs.iter().any(|t| t.id == *env.session_id) {
            spawn_tabs_refresh(env, st);
        }
        return Ok(());
    }

    // Cold path: set the loading flag, then hand the slow work to a
    // background task. Nothing loop-owned is touched here.
    begin_session_switching(&mut st.session_switching, &st.tabs, target_id);
    spawn_session_load(env, st, target_id);
    Ok(())
}

/// Spawn the cold load (lock holder is acquired on apply; here: record +
/// replay + parse) on a background task. Mirrors the picker loads: the
/// loop never awaits this, it applies the result when it lands.
fn spawn_session_load(env: &Env<'_>, st: &TuiState, target_id: &str) {
    let tx = st.session_load_tx.clone();
    let store = env.store.clone();
    let config = env.config.clone();
    let discovery = env.discovery.clone();
    let cred_manager = env.cred_manager.clone();
    let current_provider = env.current_provider.clone();
    let current_model = env.current_model.clone();
    let mode_label = st.mode.label().to_string();
    let target = target_id.to_string();
    tokio::spawn(async move {
        let load = async {
            let record = store.get(&target).await?;
            for (prov, cred_id) in &record.credential_priorities {
                cred_manager.set_session_priority_credential(&target, prov, cred_id);
            }
            let (target_provider, target_model) = match record.model.clone() {
                Some((p, m)) if !p.is_empty() && !m.is_empty() => (p, m),
                _ => (current_provider.clone(), current_model.clone()),
            };
            let replayed = store
                .replay_display(&target, config.session.resume_max_messages, None)
                .await?;
            let history = replayed.history;
            // Parse is CPU-bound over the whole history; keep it off the
            // runtime workers too, so a long busy session's replay cannot
            // starve the event loop's spinner tick.
            let turns = tokio::task::spawn_blocking(move || parse_turns_from_history(&history))
                .await
                .map_err(|e| HarnessError::Io(format!("transcript parse task failed: {e}")))?;
            let ctx_max =
                context_window_for(&config, discovery.as_ref(), &target_provider, &target_model);
            let turn_meta: Vec<TurnMeta> = turns
                .iter()
                .map(|_| TurnMeta {
                    mode: mode_label.clone(),
                    model: target_model.clone(),
                    output_tokens: None,
                    stats: None,
                })
                .collect();
            Ok::<_, HarnessError>(crate::commands::chat::tui::state::SessionLoad::Prepared {
                target_id: target.clone(),
                record: Box::new(record),
                target_provider,
                target_model,
                turns,
                turn_meta,
                ctx_max,
            })
        }
        .await;
        let msg = match load {
            Ok(prepared) => prepared,
            Err(e) => crate::commands::chat::tui::state::SessionLoad::Failed {
                target_id: target,
                error: e.to_string(),
            },
        };
        let _ = tx.send(msg);
    });
}

/// Context-window lookup for the background loader (same helper the inline
/// path used; kept as a tiny adapter so the spawn stays readable).
fn context_window_for(
    config: &harness_core::Config,
    discovery: &harness_providers::ModelDiscovery,
    provider: &str,
    model: &str,
) -> u32 {
    crate::commands::context_window::context_window(config, discovery, provider, model)
}

/// Apply a finished background session load on the event loop.
///
/// The loading flag is cleared only when the swap commits (or the load is
/// stale/failed) — never at entry. The old `take()`-at-entry cleared it
/// before the delegate/hydrate awaits, so the loop drew the previous frame
/// with a stuck spinner-freeze while those ran. Non-essential follow-ups
/// (delegate wiring, tab listing, context-token fetch) are spawned rather
/// than awaited; only the swap itself (park + state moves + setters) runs
/// inline, which is moves, not I/O. On failure: clear the flag and surface
/// the error (the caller restores its picker; the mouse path just shows
/// the transient error).
pub async fn apply_session_load(
    env: &mut Env<'_>,
    st: &mut TuiState,
    load: crate::commands::chat::tui::state::SessionLoad,
) {
    use crate::commands::chat::tui::state::SessionLoad;
    match load {
        SessionLoad::Prepared {
            target_id,
            record,
            target_provider,
            target_model,
            turns,
            turn_meta,
            ctx_max,
        } => {
            match prepared_action(
                st.session_switching.as_ref(),
                &target_id,
                env.session_id.as_str(),
            ) {
                // A load for a session the user already left (switch
                // restarted) — drop it and leave the pending flag alone.
                PreparedAction::Stale => (),
                // Deferred resync of a parked restore: the slot is already
                // installed; just refresh provider/model/transcript in place
                // and drop the flag. No re-park, no lock churn.
                PreparedAction::RefreshSameSession => {
                    *env.current_provider = target_provider;
                    *env.current_model = target_model.clone();
                    sync_sticky_reasoning_effort(
                        env,
                        &target_id,
                        record.reasoning_effort,
                        st.reasoning_effort,
                    )
                    .await;
                    let persisted_mode = AgentMode::from(record.working_mode);
                    st.mode = persisted_mode;
                    env.plan_mode
                        .store(persisted_mode == AgentMode::Plan, Ordering::SeqCst);
                    env.work_mode
                        .store(persisted_mode == AgentMode::Work, Ordering::SeqCst);
                    env.ui.set_plan_mode(persisted_mode == AgentMode::Plan);
                    env.ui.set_work_mode(persisted_mode == AgentMode::Work);
                    env.set_approval_level(
                        record
                            .approval_policy
                            .effective_level(env.config.tools.approval),
                    );
                    env.ui
                        .set_yolo(env.approval_level() == harness_core::ApprovalLevel::Yolo);
                    st.turns = turns;
                    st.turn_meta = turn_meta;
                    st.settled_cache.clear();
                    st.live_content_cache = Default::default();
                    st.live_reasoning_cache = Default::default();
                    st.active_item_cache.clear();
                    st.expanded_thinking.clear();
                    st.expanded_tools.clear();
                    st.expanded_turns.clear();
                    st.collapsed_turns.clear();
                    st.expanded_live_thinking.clear();
                    st.expanded_live_tools.clear();
                    st.live_thinking_view = LiveThinkingView::Tail;
                    // Keep `process_expanded` sticky across switches and resyncs.
                    st.jump_to_latest();
                    st.selection = None;
                    st.pending_transcript_click = None;
                    st.selection_notice = None;
                    env.ui.set_status(&target_model, 0, ctx_max);
                    env.ui.set_session_name(&record.name);
                    env.ui.clear_live_state();
                    env.ui.clear_transient_error();
                    if let Some(mut orphans) = st.orphan_pending_modals.remove(&target_id) {
                        let mut adopted = std::mem::take(&mut st.pending_modals);
                        orphans.append(&mut adopted);
                        st.pending_modals = orphans;
                    }
                    st.promote_pending_modal();
                    super::hydrate_remote_active_turn(env, st).await;
                    clear_switching_if_mine(&mut st.session_switching, &target_id);
                }
                // Normal cold switch: park the outgoing session and swap.
                PreparedAction::ApplyCold => {
                    let new_lock =
                        match crate::commands::chat::tui::session_lock::TuiSessionLock::acquire(
                            &crate::commands::web::runtime_dir(env.config),
                            &target_id,
                        ) {
                            Ok(lock) => lock,
                            Err(e) => {
                                clear_switching_if_mine(&mut st.session_switching, &target_id);
                                env.ui.set_transient_error(Some(format!(
                                    "Session switch failed: {e}"
                                )));
                                return;
                            }
                        };
                    let initial_len = turns.len();
                    park_or_discard_current_session(env, st).await;
                    reset_session_env_slots(env);
                    *env.session_id = target_id.clone();
                    st.session_lock = Some(new_lock);
                    st.remote_turn_active = false;
                    st.active_turn = None;
                    st.settle_replay = None;
                    st.current_cancel = CancellationToken::new();
                    st.current_query.clear();
                    if let Some(ref bridge) = env.web_bridge {
                        bridge.set_session(&target_id);
                    }
                    *env.current_provider = target_provider.clone();
                    *env.current_model = target_model.clone();
                    // `record` is already loaded for this switch; hydrating
                    // working mode and approval level from it is a field copy,
                    // while thinking level stays sticky to the user's preference.
                    sync_sticky_reasoning_effort(
                        env,
                        &target_id,
                        record.reasoning_effort,
                        st.reasoning_effort,
                    )
                    .await;
                    let persisted_mode = AgentMode::from(record.working_mode);
                    st.mode = persisted_mode;
                    env.plan_mode
                        .store(persisted_mode == AgentMode::Plan, Ordering::SeqCst);
                    env.work_mode
                        .store(persisted_mode == AgentMode::Work, Ordering::SeqCst);
                    env.ui.set_plan_mode(persisted_mode == AgentMode::Plan);
                    env.ui.set_work_mode(persisted_mode == AgentMode::Work);
                    env.set_approval_level(
                        record
                            .approval_policy
                            .effective_level(env.config.tools.approval),
                    );
                    env.ui
                        .set_yolo(env.approval_level() == harness_core::ApprovalLevel::Yolo);
                    env.todo_scope.set_session(&target_id);
                    todo::refresh_panel(&env.ui, &env.todo_scope);
                    // Spawned, not awaited: delegate wiring is a daemon HTTP
                    // fetch and must never hold the swap (or the flag) hostage.
                    spawn_delegate_sync(env);
                    st.turns = turns;
                    st.turn_meta = turn_meta;
                    st.settled_cache.clear();
                    st.live_content_cache = Default::default();
                    st.live_reasoning_cache = Default::default();
                    st.active_item_cache.clear();
                    st.expanded_thinking.clear();
                    st.expanded_tools.clear();
                    st.expanded_turns.clear();
                    st.collapsed_turns.clear();
                    st.expanded_live_thinking.clear();
                    st.expanded_live_tools.clear();
                    st.live_thinking_view = LiveThinkingView::Tail;
                    // Keep `process_expanded` sticky across switches and resyncs.
                    st.jump_to_latest();
                    st.selection = None;
                    st.pending_transcript_click = None;
                    st.selection_notice = None;
                    st.idle_pass = IdleMemoryPass::new(initial_len);
                    st.pending_images = Arc::new(Mutex::new(Vec::new()));
                    st.memory_project_filter = None;
                    st.reset_diff_counter();
                    env.ui.set_status(&target_model, 0, ctx_max);
                    env.ui.set_session_name(&record.name);
                    env.ui.clear_live_state();
                    env.ui.clear_transient_error();
                    if let Some(mut orphans) = st.orphan_pending_modals.remove(&target_id) {
                        let mut adopted = std::mem::take(&mut st.pending_modals);
                        orphans.append(&mut adopted);
                        st.pending_modals = orphans;
                    }
                    st.promote_pending_modal();
                    // Hydrate active turn & tasks in the background so switching
                    // to a busy long session never freezes the event loop or
                    // stalls the loading spinner.
                    clear_switching_if_mine(&mut st.session_switching, &target_id);
                    if let Some(bridge) = env.web_bridge.clone() {
                        let sid = target_id.clone();
                        let ui = env.ui.clone();
                        let in_flight = env.in_flight_tools.clone();
                        let obs = crate::commands::chat::observers::agent_observer(
                            ui.clone(),
                            in_flight.clone(),
                            env.interruptions.clone(),
                            env.todo_scope.clone(),
                            env.compacting.clone(),
                        );
                        tokio::spawn(async move {
                            if let Some(snap) = bridge.fetch_active_turn(&sid).await {
                                if !snap.active {
                                    ui.set_turn_active(false);
                                    ui.clear_live_state();
                                    in_flight.lock().unwrap_or_else(|e| e.into_inner()).clear();
                                    if let Some(tasks) = bridge.fetch_session_tasks(&sid).await {
                                        ui.sync_remote_delegate_tasks(&tasks);
                                    }
                                    return;
                                }
                                ui.clear_memory_notices();
                                ui.clear_live_state();
                                in_flight.lock().unwrap_or_else(|e| e.into_inner()).clear();
                                ui.set_turn_active(true);
                                for tool in snap.tool_calls {
                                    obs(harness_core::AgentEvent::ToolExecuting {
                                        name: tool.name.clone(),
                                        arguments: tool.arguments,
                                    });
                                    if tool.finished {
                                        obs(harness_core::AgentEvent::ToolExecuted {
                                            name: tool.name,
                                            is_error: tool.is_error.unwrap_or(false),
                                            output: tool.output,
                                            elapsed_secs: tool.elapsed_secs.unwrap_or(0.0),
                                        });
                                    } else if !tool.output.is_empty() {
                                        obs(harness_core::AgentEvent::ToolOutput {
                                            name: tool.name,
                                            chunk: tool.output,
                                        });
                                    }
                                }
                                if !snap.reasoning.is_empty() {
                                    ui.push_reasoning(&snap.reasoning);
                                }
                                if !snap.content.is_empty() {
                                    ui.push_content(&snap.content);
                                }
                            } else if let Some(tasks) = bridge.fetch_session_tasks(&sid).await {
                                ui.sync_remote_delegate_tasks(&tasks);
                            }
                        });
                    }
                    if let Some(bridge) = &env.web_bridge {
                        let ui_tokens = env.ui.clone();
                        let b = bridge.clone();
                        let sid = target_id.clone();
                        tokio::spawn(async move {
                            if let Ok(state) = b.fetch_session_state(&sid).await {
                                if let Some(used) =
                                    state.get("context_tokens").and_then(|v| v.as_u64())
                                {
                                    ui_tokens.update_status(used as u32, ctx_max);
                                }
                            }
                        });
                    }
                    let ui_bg = env.ui.clone();
                    let prov_bg = target_provider.clone();
                    let mod_bg = target_model.clone();
                    let cred_bg = env.cred_manager.clone();
                    let sid_bg = target_id.clone();
                    tokio::spawn(async move {
                        refresh_antigravity_status_if_needed(
                            &ui_bg,
                            &prov_bg,
                            &mod_bg,
                            &cred_bg,
                            Some(&sid_bg),
                        )
                        .await;
                    });
                    if !st.tabs.iter().any(|t| t.id == *env.session_id) {
                        // Spawned: the all-sessions listing must not delay
                        // the first frame of the new session.
                        spawn_tabs_refresh(env, st);
                    }
                    // The swap is committed in state; only now may the flag
                    // drop — the loop's next draw follows this return.
                    clear_switching_if_mine(&mut st.session_switching, &target_id);
                    // Restored-mode announcement: the switch itself is the user
                    // action, so say which mode the session came back in, once.
                    env.ui
                        .set_transient_error(Some(format!("Working mode: {}", st.mode.label())));
                }
            }
        }
        SessionLoad::Failed { target_id, error } => {
            // A stale failure (a newer switch superseded this one) must not
            // clobber the pending switch's flag or error text.
            let stale = !switching_is_mine(st.session_switching.as_ref(), &target_id)
                && st.session_switching.is_some();
            if !stale {
                clear_switching_if_mine(&mut st.session_switching, &target_id);
                env.ui
                    .set_transient_error(Some(format!("Session switch failed: {error}")));
            }
        }
    }
}

/// Open a brand new session tab and switch into it (works even while another session is busy).
pub async fn create_new_session(env: &mut Env<'_>, st: &mut TuiState) -> Result<(), HarnessError> {
    // Web-only: the daemon creates the session row; this client just adopts it.
    let new_id = match &env.web_bridge {
        Some(bridge) => bridge.create_session().await.map_err(|e| {
            HarnessError::ConfigurationError(format!("create session via luna web failed: {e}"))
        })?,
        None => {
            return Err(HarnessError::ConfigurationError(
                "luna web daemon is not connected - cannot create a session".to_string(),
            ));
        }
    };
    let provider = env.current_provider.clone();
    let model = env.current_model.clone();
    let _ = env.store.set_model(&new_id, &provider, &model).await;
    let ctx_max = context_window(env.config, env.discovery.as_ref(), &provider, &model);

    let saved_toggles = env.feature_toggles.snapshot();
    env.feature_toggles.sync_from_config(env.config);
    let new_toggles = env.feature_toggles.snapshot();
    env.feature_toggles.restore(saved_toggles);

    let new_lock = crate::commands::chat::tui::session_lock::TuiSessionLock::acquire(
        &crate::commands::web::runtime_dir(env.config),
        &new_id,
    )?;

    park_or_discard_current_session(env, st).await;
    install_fresh_session(
        env,
        st,
        &new_id,
        new_lock,
        new_toggles,
        &provider,
        &model,
        ctx_max,
    );
    Ok(())
}

/// Permanently delete the current session (both in SQLite and in `luna web`'s
/// in-memory caches) and immediately switch into a fresh session with the
/// WebBridge, session lock, and all per-session TUI state rebound.
///
/// Going through `execute_slash_command` -> `handle_delete_command` previously
/// mutated `*env.session_id` without calling `bridge.set_session(&new_id)`, so
/// `WebBridge::spawn_ws_listener` silently dropped every WebSocket event for
/// the new session and left the TUI stuck at "thinking" while the daemon made
/// progress in the background.
pub async fn delete_current_session(
    env: &mut Env<'_>,
    st: &mut TuiState,
) -> Result<(), HarnessError> {
    let bridge = env.web_bridge.clone().ok_or_else(|| {
        HarnessError::ConfigurationError(
            "luna web daemon is not connected - cannot delete/create a session".to_string(),
        )
    })?;
    let old_id = env.session_id.clone();
    let old_name = env
        .store
        .get(&old_id)
        .await
        .map(|s| s.name)
        .unwrap_or_default();

    // Create the replacement before deleting the old row so a failed create
    // leaves the user on an intact session.
    let new_id = bridge.create_session().await.map_err(|e| {
        HarnessError::ConfigurationError(format!("create session via luna web failed: {e}"))
    })?;
    let provider = env.current_provider.clone();
    let model = env.current_model.clone();
    let _ = env.store.set_model(&new_id, &provider, &model).await;
    let ctx_max = context_window(env.config, env.discovery.as_ref(), &provider, &model);

    let saved_toggles = env.feature_toggles.snapshot();
    env.feature_toggles.sync_from_config(env.config);
    let new_toggles = env.feature_toggles.snapshot();
    env.feature_toggles.restore(saved_toggles);

    let new_lock = crate::commands::chat::tui::session_lock::TuiSessionLock::acquire(
        &crate::commands::web::runtime_dir(env.config),
        &new_id,
    )?;

    // Stop any running turn on the session being deleted so it stops consuming
    // tokens before the daemon drops its handle.
    let had_active_turn = st.remote_turn_active || st.active_turn.is_some();
    st.current_cancel.cancel();
    if had_active_turn {
        super::cancel_remote_turn(env, st);
    }

    bridge.delete_session(&old_id).await.map_err(|e| {
        HarnessError::ConfigurationError(format!("delete session via luna web failed: {e}"))
    })?;

    st.background_sessions.remove(&old_id);
    st.orphan_pending_modals.remove(&old_id);
    st.tabs.retain(|t| t.id != old_id);
    st.modal = ActiveModal::None;
    st.pending_modals.clear();
    st.queue.clear();
    st.deferred_commands.clear();
    st.decision_gate = None;
    st.active_goal = None;
    st.active_work = None;
    st.work_wake_at = None;
    st.pending_job_turn = None;
    st.pending_delegate_turn = None;
    st.last_watchdog_sweep = None;
    st.watchdog_known_jobs.clear();
    st.watchdog_known_subs.clear();
    st.active_orchestrator = None;
    st.phase = super::orchestrator::Phase::Planner;
    st.handoff_streak = 0;

    install_fresh_session(
        env,
        st,
        &new_id,
        new_lock,
        new_toggles,
        &provider,
        &model,
        ctx_max,
    );

    let desc = if old_name.is_empty() {
        old_id
    } else {
        format!("'{old_name}' ({old_id})")
    };
    env.ui.set_transient_error(Some(format!(
        "Deleted session {desc} — started fresh session {new_id}"
    )));
    Ok(())
}

/// Bind a newly created session into `env`, `web_bridge`, and `TuiState` after
/// the outgoing session has already been parked or deleted.
#[allow(clippy::too_many_arguments)]
fn install_fresh_session(
    env: &mut Env<'_>,
    st: &mut TuiState,
    new_id: &str,
    new_lock: crate::commands::chat::tui::session_lock::TuiSessionLock,
    new_toggles: (bool, bool, bool, bool),
    provider: &str,
    model: &str,
    ctx_max: u32,
) {
    reset_session_env_slots(env);
    env.feature_toggles.restore(new_toggles);

    *env.session_id = new_id.to_string();
    st.session_lock = Some(new_lock);
    st.remote_turn_active = false;
    st.active_turn = None;
    st.settle_replay = None;
    st.current_cancel = CancellationToken::new();
    st.current_query.clear();
    if let Some(ref bridge) = env.web_bridge {
        bridge.set_session(new_id);
    }

    env.todo_scope.set_session(new_id);
    env.ui.set_todo_panel(None);
    apply_agent_mode(env, st, st.mode);
    sync_approval_level_remote(env, st);
    spawn_delegate_sync(env);

    st.turns.clear();
    st.turn_meta.clear();
    st.settled_cache.clear();
    st.live_content_cache = Default::default();
    st.live_reasoning_cache = Default::default();
    st.active_item_cache.clear();
    st.expanded_thinking.clear();
    st.expanded_tools.clear();
    st.expanded_turns.clear();
    st.collapsed_turns.clear();
    st.expanded_live_thinking.clear();
    st.expanded_live_tools.clear();
    st.live_thinking_view = LiveThinkingView::Tail;
    st.process_expanded = false;
    st.jump_to_latest();
    st.selection = None;
    st.pending_transcript_click = None;
    st.selection_notice = None;
    st.idle_pass = IdleMemoryPass::new(0);
    st.pending_images = Arc::new(Mutex::new(Vec::new()));
    st.memory_project_filter = None;
    st.reset_diff_counter();

    env.ui.set_status(model, 0, ctx_max);
    env.ui.set_session_name("");
    env.ui.clear_live_state();
    env.ui.clear_transient_error();
    st.promote_pending_modal();
    {
        let ui_bg = env.ui.clone();
        let prov_bg = provider.to_string();
        let mod_bg = model.to_string();
        let cred_bg = env.cred_manager.clone();
        let sid_bg = new_id.to_string();
        tokio::spawn(async move {
            refresh_antigravity_status_if_needed(
                &ui_bg,
                &prov_bg,
                &mod_bg,
                &cred_bg,
                Some(&sid_bg),
            )
            .await;
        });
    }
    spawn_tabs_refresh(env, st);
}

pub async fn open_session_picker(env: &Env<'_>, st: &mut TuiState) {
    let sessions: Vec<_> = env
        .store
        .list()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.is_user_visible() && s.message_count > 0)
        .collect();
    let selected = sessions
        .iter()
        .position(|s| s.id == *env.session_id)
        .unwrap_or(0);
    st.modal = ActiveModal::SessionPicker {
        query: String::new(),
        sessions,
        selected,
    };
}

#[cfg(test)]
mod switch_loading_tests {
    use super::{
        begin_session_switching, clear_switching_if_mine, prepared_action, switching_is_mine,
        PreparedAction,
    };
    use crate::commands::chat::tui::actions::sessions::SessionTab;
    use crate::commands::chat::tui::state::SessionSwitching;

    fn pending(target: &str) -> Option<SessionSwitching> {
        Some(SessionSwitching {
            target_id: target.to_string(),
            title: format!("title-{target}"),
            started: std::time::Instant::now(),
        })
    }

    fn tab(id: &str) -> SessionTab {
        SessionTab {
            id: id.to_string(),
            title: format!("{id} title"),
        }
    }

    #[test]
    fn loading_flag_is_set_before_any_load_result_can_apply() {
        // The switch entry point sets the flag synchronously; the loop's
        // next frame (before any `Prepared` lands) paints the loading
        // screen. A second begin while loading is refused (one switch).
        let mut p: Option<SessionSwitching> = None;
        let tabs = vec![tab("s_big")];
        assert!(begin_session_switching(&mut p, &tabs, "s_big"));
        assert_eq!(p.as_ref().unwrap().target_id, "s_big");
        assert_eq!(p.as_ref().unwrap().title, "s_big title");
        assert!(!begin_session_switching(&mut p, &tabs, "s_big"));
        assert_eq!(p.as_ref().unwrap().target_id, "s_big");
        // Title falls back to the id when the tab is unknown.
        let mut q: Option<SessionSwitching> = None;
        assert!(begin_session_switching(&mut q, &[], "s_lonely"));
        assert_eq!(q.as_ref().unwrap().title, "s_lonely");
    }

    #[test]
    fn prepared_routing_keeps_pending_flag_until_same_session_refresh() {
        // Pending switch to s_big, load for s_big, displayed session is
        // s_small (cold): apply as a cold switch.
        assert_eq!(
            prepared_action(pending("s_big").as_ref(), "s_big", "s_small"),
            PreparedAction::ApplyCold
        );
        // Deferred resync of a parked restore: slot already installed for
        // s_big, so the prepared load refreshes in place.
        assert_eq!(
            prepared_action(pending("s_big").as_ref(), "s_big", "s_big"),
            PreparedAction::RefreshSameSession
        );
        // A load for a different session than the pending one is stale:
        // dropped without touching the pending flag.
        assert_eq!(
            prepared_action(pending("s_big").as_ref(), "s_other", "s_small"),
            PreparedAction::Stale
        );
        // No pending switch: a same-session load still refreshes (defensive
        // against duplicate deliveries), a cross-session one applies cold.
        assert_eq!(
            prepared_action(None, "s_big", "s_big"),
            PreparedAction::RefreshSameSession
        );
        assert_eq!(
            prepared_action(None, "s_big", "s_small"),
            PreparedAction::ApplyCold
        );
    }

    #[test]
    fn stale_load_never_clears_a_newer_switches_flag() {
        // The old `take()`-at-entry cleared whatever flag was present.
        // `clear_switching_if_mine` only clears its own switch.
        let mut p = pending("s_new");
        clear_switching_if_mine(&mut p, "s_old");
        assert!(switching_is_mine(p.as_ref(), "s_new"), "newer flag intact");
        clear_switching_if_mine(&mut p, "s_new");
        assert!(p.is_none(), "own flag cleared on commit");
        assert!(!switching_is_mine(p.as_ref(), "s_new"));
    }

    #[test]
    fn switch_completion_requires_no_blocking_parse_on_the_loop() {
        // Ordering invariant (no timing/sleep): begin (flag set) → routing
        // decides RefreshSameSession for a parked restore → the background
        // replay result lands as `Prepared` → only then is the flag cleared.
        // The parse itself happens in `spawn_cached_resync`/`spawn_session_load`
        // off-loop; here we assert the state machine that replaces the old
        // inline `resync_remote_session(...).await` on the parked path.
        let mut p: Option<SessionSwitching> = None;
        let tabs = vec![tab("s_busy")];
        assert!(begin_session_switching(&mut p, &tabs, "s_busy"));
        // Parked restore installs the slot BEFORE the replay lands.
        assert_eq!(
            prepared_action(p.as_ref(), "s_busy", "s_busy"),
            PreparedAction::RefreshSameSession,
            "deferred replay result must route to in-place refresh, not a re-park"
        );
        assert!(
            switching_is_mine(p.as_ref(), "s_busy"),
            "flag stays up while the off-loop replay runs"
        );
        clear_switching_if_mine(&mut p, "s_busy");
        assert!(p.is_none(), "flag drops only when the refresh commits");
    }
}

#[cfg(test)]
mod mode_notice_tests {
    use super::*;

    #[test]
    fn mode_change_announces_exactly_once_and_reapply_is_silent() {
        assert_eq!(
            mode_change_notice(AgentMode::Default, AgentMode::Plan).as_deref(),
            Some("Working mode changed to Plan")
        );
        assert_eq!(
            mode_change_notice(AgentMode::Plan, AgentMode::Work).as_deref(),
            Some("Working mode changed to Work")
        );
        // Restore/switch/new reapply paths pass the current mode: silent.
        for mode in [AgentMode::Default, AgentMode::Work, AgentMode::Plan] {
            assert_eq!(mode_change_notice(mode, mode), None, "{mode:?} reapply");
        }
    }
}
