//! subagents

use super::super::state::{DrawerTab, SubagentRefreshSnapshot};
use super::*;

/// Owned snapshot of everything the subagent drawer/inspector collection needs
/// from `Env`, so the slow part (daemon RPCs, transcript replay, model lookup,
/// log-tail reads) can run on a spawned task instead of the UI event loop.
#[derive(Clone)]
pub(crate) struct SubagentRefreshContext {
    web_bridge: Option<crate::commands::chat::tui::web_bridge::WebBridge>,
    ui: Arc<crate::commands::chat::ui::ChatUi>,
    store: Arc<harness_core::SqliteSessionStore>,
    session_id: String,
    resume_max_messages: usize,
    default_provider: String,
    default_model: String,
}

impl SubagentRefreshContext {
    fn from_env(env: &Env<'_>) -> Self {
        Self {
            web_bridge: env.web_bridge.clone(),
            ui: env.ui.clone(),
            store: env.store.clone(),
            session_id: env.session_id.clone(),
            resume_max_messages: env.config.session.resume_max_messages,
            default_provider: env.config.model.provider.clone(),
            default_model: env.config.model.default.clone(),
        }
    }

    async fn collect(
        &self,
    ) -> (
        Vec<SubagentUiEntry>,
        std::collections::HashMap<String, harness_core::tools::delegate::SubagentTaskRecord>,
    ) {
        // Web-only: the daemon owns subagents/jobs. Local queues stay empty.
        let mut entries = Vec::new();
        let mut tasks: Vec<harness_core::tasks::JobSummary> = Vec::new();
        let mut sub_records: std::collections::HashMap<
            String,
            harness_core::tools::delegate::SubagentTaskRecord,
        > = std::collections::HashMap::new();

        if let Some(bridge) = self.web_bridge.as_ref() {
            if let Some(remote_tasks) = bridge.fetch_session_tasks(self.session_id.as_str()).await {
                let now = chrono::Utc::now();
                for rec in remote_tasks {
                    tasks.push(crate::commands::chat::viewer::subagent_record_to_summary(
                        &rec, now,
                    ));
                    sub_records.insert(rec.id.clone(), rec);
                }
            }
        }

        let live_tasks: std::collections::HashMap<String, (String, String)> = self
            .ui
            .active_delegate_tasks()
            .into_iter()
            .map(|(id, goal, act)| (id, (goal, act)))
            .collect();

        let mut seen_ids = std::collections::HashSet::new();
        for task in tasks {
            seen_ids.insert(task.id.clone());
            let is_worker = task.command.starts_with("worker:");
            let is_sub =
                task.id.starts_with("sub_") || is_worker || task.command.starts_with("subagent:");

            let agent = if is_worker {
                sub_records
                    .get(&task.id)
                    .and_then(|rec| worker_label_from_context(rec.context.as_deref()))
                    .unwrap_or_else(|| "Worker".to_string())
            } else if let Some(stripped) = task.command.strip_prefix("subagent: ") {
                if let Some(pos) = stripped.find(':') {
                    let cand = stripped[..pos].trim();
                    if !cand.is_empty()
                        && cand
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
                    {
                        cand.to_string()
                    } else {
                        "Subagent".to_string()
                    }
                } else {
                    "Subagent".to_string()
                }
            } else if task.id.starts_with("sub_") {
                "Subagent".to_string()
            } else {
                "Job".to_string()
            };

            let title = task
                .command
                .strip_prefix("worker: ")
                .or_else(|| task.command.strip_prefix("subagent: "))
                .unwrap_or(&task.command)
                .to_string();

            let live_act = live_tasks.get(&task.id).map(|(_, a)| a.clone());
            let activity = live_act.unwrap_or_else(|| {
                if task.status == "running" {
                    "running".to_string()
                } else {
                    task.status.clone()
                }
            });

            let mut turns = Vec::new();
            let mut log_tail = Vec::new();
            if is_sub {
                if let Ok(outcome) = self
                    .store
                    .replay_display(&task.id, self.resume_max_messages, None)
                    .await
                {
                    let parsed = parse_turns_from_history(&outcome.history);
                    turns = if is_worker {
                        worker_turns_from_history(parsed, &title, &task.status)
                    } else {
                        parsed
                    };
                }
                if turns.is_empty() || task.status == "running" {
                    log_tail = read_subagent_log_tail(&task.log_path, 80);
                }
            } else {
                let log_body = std::fs::read_to_string(&task.log_path).unwrap_or_default();
                turns.push(TurnRecord {
                    user_query: task.command.clone(),
                    reasoning: None,
                    tools: Vec::new(),
                    tool_items: Vec::new(),
                    duration: std::time::Duration::from_secs(task.elapsed_secs),
                    reply: if log_body.is_empty() {
                        "(no output yet)".to_string()
                    } else {
                        log_body
                    },
                    command_output: false,
                    stats: None,
                });
            }

            let model = resolve_subagent_model(
                self.store.as_ref(),
                &task.id,
                self.session_id.as_str(),
                &self.default_provider,
                &self.default_model,
            )
            .await;

            entries.push(SubagentUiEntry {
                id: task.id,
                agent,
                title,
                status: task.status,
                activity,
                elapsed_secs: task.elapsed_secs,
                model,
                turns,
                log_tail,
            });
        }

        for rec in self.ui.delegate_task_records() {
            if !seen_ids.insert(rec.id.clone()) {
                continue;
            }
            let (agent, title) = parse_delegate_goal(&rec.goal);
            let turns = if rec.id.starts_with("sub_") {
                self.store
                    .replay_display(&rec.id, self.resume_max_messages, None)
                    .await
                    .map(|outcome| parse_turns_from_history(&outcome.history))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let model = resolve_subagent_model(
                self.store.as_ref(),
                &rec.id,
                self.session_id.as_str(),
                &self.default_provider,
                &self.default_model,
            )
            .await;
            entries.push(SubagentUiEntry {
                id: rec.id,
                agent,
                title,
                status: rec.status,
                activity: rec.activity,
                elapsed_secs: rec.elapsed_secs,
                model,
                turns,
                log_tail: rec.log_tail,
            });
        }

        (entries, sub_records)
    }

    async fn collect_jobs(&self) -> Vec<harness_core::tasks::JobSummary> {
        match &self.web_bridge {
            Some(bridge) => bridge
                .fetch_job_summaries(self.session_id.as_str())
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    async fn collect_snapshot(&self, with_progress: bool) -> SubagentRefreshSnapshot {
        let (mut items, sub_records) = self.collect().await;
        let jobs = self.collect_jobs().await;
        let now = chrono::Utc::now();
        for item in items.iter_mut() {
            let snapshot: Option<harness_core::tools::delegate::SubagentProgressSnapshot> =
                if with_progress
                    && self.web_bridge.is_some()
                    && (item.status == "running" || item.status == "paused")
                {
                    match &self.web_bridge {
                        Some(bridge) => bridge
                            .control_subagent(self.session_id.as_str(), &item.id, "progress", None)
                            .await
                            .ok()
                            .and_then(|v| {
                                serde_json::from_value(
                                    v.get("progress").cloned().unwrap_or_default(),
                                )
                                .ok()
                            }),
                        None => None,
                    }
                } else {
                    None
                };
            if let Some(rec) = sub_records.get(&item.id) {
                let (status_str, end_at) = match &rec.status {
                    harness_core::tools::delegate::SubagentStatus::Running => {
                        ("running".to_string(), now)
                    }
                    harness_core::tools::delegate::SubagentStatus::Paused { .. } => {
                        ("paused".to_string(), now)
                    }
                    harness_core::tools::delegate::SubagentStatus::Completed {
                        finished_at,
                        ..
                    } => ("completed".to_string(), *finished_at),
                    harness_core::tools::delegate::SubagentStatus::Failed {
                        error,
                        finished_at,
                    } => (format!("failed: {error}"), *finished_at),
                };
                item.status = status_str;
                item.elapsed_secs = (end_at - rec.started_at).num_seconds().max(0) as u64;
            } else {
                // No remote record: a locally-finished delegate leaves
                // `delegate_task_records()` terminal but still lands
                // here as `running` when it was collected while live.
                // `active_delegate_tasks()` is the live set (empty for
                // a finished id), so the helper can settle it.
                let is_live = self
                    .ui
                    .active_delegate_tasks()
                    .iter()
                    .any(|(id, _, _)| id == &item.id);
                // `delegate_task_records` already carries the terminal
                // status for a locally finished task; prefer it over
                // the generic completed fallback when present.
                if !is_live {
                    if let Some(rec) = self
                        .ui
                        .delegate_task_records()
                        .iter()
                        .find(|r| r.id == item.id && r.status != "running")
                    {
                        item.status = rec.status.clone();
                        item.activity = rec.activity.clone();
                        item.elapsed_secs = rec.elapsed_secs;
                    } else {
                        finish_stale_running(item, is_live);
                    }
                }
            }
            if let Some(snap) = snapshot {
                if item.status == "running" || item.status == "paused" {
                    let label = snap
                        .activity_label
                        .clone()
                        .unwrap_or_else(|| item.activity.clone());
                    let pending = if snap.pending_messages > 0 {
                        format!(" (+{} queued)", snap.pending_messages)
                    } else {
                        String::new()
                    };
                    item.activity = format!("{label}{pending}");
                }
            }
            if item.status != "running" && item.status != "paused" {
                item.activity = item.status.clone();
            }
        }
        SubagentRefreshSnapshot {
            session_id: self.session_id.clone(),
            items,
            jobs,
        }
    }
}

async fn resolve_subagent_model(
    store: &dyn harness_core::session::SessionStore,
    child_id: &str,
    parent_id: &str,
    default_provider: &str,
    default_model: &str,
) -> String {
    for sid in [child_id, parent_id] {
        if let Ok(rec) = store.get(sid).await {
            if let Some((prov, model)) = rec.model {
                if !model.is_empty() {
                    return if prov.is_empty() {
                        model
                    } else {
                        format!("{prov}/{model}")
                    };
                }
            }
        }
    }
    if default_model.is_empty() {
        String::new()
    } else if default_provider.is_empty() {
        default_model.to_string()
    } else {
        format!("{default_provider}/{default_model}")
    }
}

fn parse_delegate_goal(goal: &str) -> (String, String) {
    let trimmed = goal.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let agent = rest[..end].trim();
            let title = rest[end + 1..].trim();
            if !agent.is_empty() {
                return (
                    agent.to_string(),
                    if title.is_empty() {
                        "Subagent".to_string()
                    } else {
                        title.to_string()
                    },
                );
            }
        }
    }
    (
        "Subagent".to_string(),
        if trimmed.is_empty() {
            "Subagent".to_string()
        } else {
            trimmed.to_string()
        },
    )
}

fn is_job_active(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "running" | "pending" | "queued" | "in_progress"
    )
}

pub fn drawer_visible_sub_indices(items: &[SubagentUiEntry], active_only: bool) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter(|(_, i)| !active_only || i.status == "running")
        .map(|(idx, _)| idx)
        .collect()
}

fn drawer_job_visible_indices(
    jobs: &[harness_core::tasks::JobSummary],
    tab: DrawerTab,
    active_only: bool,
) -> Vec<usize> {
    jobs.iter()
        .enumerate()
        .filter(|(_, j)| {
            let in_tab = match tab {
                DrawerTab::Shell => !j.is_daemon,
                DrawerTab::Terminals => j.is_daemon,
                DrawerTab::Subagents => false,
            };
            in_tab && (!active_only || is_job_active(&j.status))
        })
        .map(|(idx, _)| idx)
        .collect()
}

fn preserve_selection(old_ids: &[String], old_selected: usize, new_ids: &[String]) -> usize {
    if new_ids.is_empty() {
        return 0;
    }
    if let Some(old_id) = old_ids.get(old_selected) {
        if let Some(pos) = new_ids.iter().position(|id| id == old_id) {
            return pos;
        }
    }
    old_selected.min(new_ids.len() - 1)
}

/// Whether the drawer filter should drop `active_only` once the entries carry
/// their authoritative statuses. Persistent agents stay talkable after they
/// finish, so if the last active row just finished while the filter was on,
/// keeping `active_only` would make the drawer read empty. The user can
/// re-enable the filter manually.
fn should_clear_active_only(
    active_only: bool,
    items: &[SubagentUiEntry],
    jobs: &[harness_core::tasks::JobSummary],
) -> bool {
    active_only
        && !items.iter().any(|i| i.status == "running")
        && !jobs.iter().any(|j| is_job_active(&j.status))
        && (!items.is_empty() || !jobs.is_empty())
}

/// A locally-reported entry can keep a stale `running` status after its
/// delegate finishes: `collect_subagent_entries` has no sub-record for it
/// and it is no longer in the live delegate set. Without this the drawer
/// snapshot keeps spinning and `active_only` never clears. Keep a terminal
/// activity word when present, otherwise read as completed.
fn finish_stale_running(item: &mut SubagentUiEntry, is_live: bool) {
    if item.status != "running" || is_live {
        return;
    }
    let activity = item.activity.trim().to_ascii_lowercase();
    item.status =
        if activity.starts_with("failed") || matches!(activity.as_str(), "cancelled" | "stopped") {
            item.activity.clone()
        } else {
            "completed".to_string()
        };
    item.activity = item.status.clone();
}

pub async fn open_subagent_message_input(env: &Env<'_>, st: &mut TuiState, id: String, mode: &str) {
    let (title, prompt) = match mode {
        "queue" => ("Queue to subagent", "Message for the next round, or wakes a finished agent (Enter to queue, Esc to cancel):"),
        "steer" => ("Steer subagent", "Guidance now, or wakes a finished agent (Enter to steer, Esc to cancel):"),
        _ => ("Interrupt subagent", "Message that stops the current call and continues the same turn (Enter to interrupt, Esc to cancel):"),
    };
    let _ = env;
    st.modal = ActiveModal::InputModal {
        title: title.to_string(),
        prompt: prompt.to_string(),
        value: String::new(),
        placeholder: Some("e.g. stop testing, report what you have".to_string()),
        secret: false,
        action: InputAction::DrawerSendSubagent {
            id,
            mode: mode.to_string(),
        },
    };
}

pub async fn open_job_send_input(env: &Env<'_>, st: &mut TuiState, id: String) {
    let _ = env;
    st.modal = ActiveModal::InputModal {
        title: "Send to job stdin".to_string(),
        prompt: "Text written to the job's stdin (Enter to send, Esc to cancel):".to_string(),
        value: String::new(),
        placeholder: Some("e.g. y".to_string()),
        secret: false,
        action: InputAction::DrawerSendJob { id },
    };
}

pub async fn interrupt_job(env: &Env<'_>, st: &mut TuiState, id: &str) {
    let result = match &env.web_bridge {
        Some(bridge) => bridge.kill_job(env.session_id.as_str(), id).await,
        None => Err("luna web daemon is not connected".to_string()),
    };
    match result {
        Ok(true) => env.ui.emit_above(&format!("Stopped job [{id}]")),
        Ok(false) => env
            .ui
            .set_transient_error(Some(format!("Job [{id}] is not running"))),
        Err(e) => env
            .ui
            .set_transient_error(Some(format!("Stop job failed: {e}"))),
    }
    refresh_subagents_if_open(env, st);
}

pub async fn pause_or_resume_subagent(env: &Env<'_>, st: &mut TuiState, id: &str) {
    let status = match &st.modal {
        ActiveModal::SubagentsModal { items, .. } => items
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.status.clone())
            .unwrap_or_default(),
        ActiveModal::SubagentInspector {
            items, current_idx, ..
        } => items
            .get(*current_idx)
            .map(|i| i.status.clone())
            .unwrap_or_default(),
        _ => String::new(),
    };
    let is_paused = status.starts_with("paused");
    let is_finished = status.starts_with("completed") || status.starts_with("failed");
    let action = if is_paused || is_finished {
        "resume_full"
    } else {
        "pause"
    };
    let outcome = match &env.web_bridge {
        Some(bridge) => bridge
            .control_subagent(env.session_id.as_str(), id, action, None)
            .await
            .ok()
            .and_then(|v| {
                v.get("outcome")
                    .and_then(|o| o.as_str())
                    .map(|s| s.to_string())
            }),
        None => None,
    };
    match outcome.as_deref() {
        Some("paused") => env.ui.emit_above(&format!("Paused subagent [{id}]")),
        Some("resumed") => env.ui.emit_above(&format!("Resumed subagent [{id}]")),
        Some("ResumedWithMessage") => env
            .ui
            .emit_above(&format!("Subagent [{id}]: woke and resumed")),
        Some(_) => env.ui.emit_above(&format!("Toggled subagent [{id}]")),
        None => env
            .ui
            .set_transient_error(Some(format!("Could not pause/resume subagent [{id}]"))),
    }
    refresh_subagents_if_open(env, st);
}

pub async fn open_subagents_list(env: &Env<'_>, st: &mut TuiState) {
    let collector = SubagentRefreshContext::from_env(env);
    let (items, _sub_records) = collector.collect().await;
    let jobs = collector.collect_jobs().await;
    if items.is_empty() && jobs.is_empty() {
        env.ui
            .emit_above("No background tasks or subagents active or recorded");
        return;
    }
    let has_running = items.iter().any(|i| i.status == "running")
        || jobs.iter().any(|j| is_job_active(&j.status));
    st.modal = ActiveModal::SubagentsModal {
        items,
        jobs,
        tab: DrawerTab::Subagents,
        selected: 0,
        selected_sub: 0,
        selected_job: 0,
        active_only: has_running,
    };
}

pub async fn open_subagent_inspector(env: &Env<'_>, st: &mut TuiState, target_id: &str) {
    let collector = SubagentRefreshContext::from_env(env);
    let (items, _sub_records) = collector.collect().await;
    if items.is_empty() {
        env.ui.emit_above("No subagents found");
        return;
    }
    let jobs = collector.collect_jobs().await;
    let current_idx = items.iter().position(|e| e.id == target_id).unwrap_or(0);
    st.subagent_inspector_revision = st.subagent_inspector_revision.wrapping_add(1);
    st.modal = ActiveModal::SubagentInspector {
        items,
        jobs,
        current_idx,
        scroll: usize::MAX,
    };
}

pub async fn interrupt_subagent(env: &Env<'_>, st: &mut TuiState, id: &str) {
    let killed = match &env.web_bridge {
        Some(bridge) => bridge
            .kill_subagent_or_job(env.session_id.as_str(), id, "subagent")
            .await
            .unwrap_or(false),
        None => false,
    };
    env.ui
        .finish_delegate_task_with_result(id, false, "cancelled by user");
    if killed {
        env.ui.emit_above(&format!("Stopped subagent [{id}]"));
    }
    match &mut st.modal {
        ActiveModal::SubagentsModal { items, .. } => {
            if let Some(item) = items.iter_mut().find(|i| i.id == id) {
                item.status = "cancelled".to_string();
                item.activity = "cancelled by user".to_string();
                st.subagent_inspector_revision = st.subagent_inspector_revision.wrapping_add(1);
            }
        }
        ActiveModal::SubagentInspector {
            items, current_idx, ..
        } => {
            if let Some(item) = items.get_mut(*current_idx) {
                if item.id == id {
                    item.status = "cancelled".to_string();
                    item.activity = "cancelled by user".to_string();
                    st.subagent_inspector_revision = st.subagent_inspector_revision.wrapping_add(1);
                }
            }
        }
        _ => {}
    }
}

fn job_summaries_equal(
    a: &[harness_core::tasks::JobSummary],
    b: &[harness_core::tasks::JobSummary],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id
                && x.command == y.command
                && x.workdir == y.workdir
                && x.status == y.status
                && x.elapsed_secs == y.elapsed_secs
                && x.log_path == y.log_path
                && x.is_daemon == y.is_daemon
        })
}

/// Fields that can change what the subagent inspector renders. `elapsed_secs`
/// and `activity` tick on every refresh and must not invalidate the rendered
/// transcript cache.
fn inspector_relevant_changed(old: &[SubagentUiEntry], new: &[SubagentUiEntry]) -> bool {
    old.len() != new.len()
        || old.iter().zip(new).any(|(a, b)| {
            a.id != b.id
                || a.title != b.title
                || a.model != b.model
                || a.status != b.status
                || a.log_tail != b.log_tail
                || a.turns != b.turns
        })
}

/// Kick off an off-loop refresh of the open subagent drawer/inspector.
/// Collection (daemon RPCs, transcript replay, model lookup, log-tail reads)
/// can take long enough to stall key input, so it runs on a spawned task and
/// the resulting snapshot is folded in by the event loop via
/// `apply_subagent_refresh`.
pub fn refresh_subagents_if_open(env: &Env<'_>, st: &mut TuiState) {
    if !matches!(
        st.modal,
        ActiveModal::SubagentInspector { .. } | ActiveModal::SubagentsModal { .. }
    ) {
        return;
    }
    if st.subagent_refresh_in_flight {
        st.subagent_refresh_queued = true;
        return;
    }
    st.subagent_refresh_in_flight = true;
    let collector = SubagentRefreshContext::from_env(env);
    let with_progress = matches!(st.modal, ActiveModal::SubagentsModal { .. });
    let tx = st.subagent_refresh_tx.clone();
    tokio::spawn(async move {
        let snapshot = collector.collect_snapshot(with_progress).await;
        let _ = tx.send(snapshot);
    });
}

/// Fold a completed background subagent snapshot into the open modal,
/// preserving cursor/filter state. Returns true when something visible changed.
pub fn apply_subagent_refresh(
    env: &Env<'_>,
    st: &mut TuiState,
    snapshot: SubagentRefreshSnapshot,
) -> bool {
    if snapshot.session_id != *env.session_id {
        return false;
    }
    let SubagentRefreshSnapshot {
        items: fresh_items,
        jobs: fresh_jobs,
        ..
    } = snapshot;
    let (changed, inspector_relevant) = match &mut st.modal {
        ActiveModal::SubagentsModal {
            items,
            jobs,
            tab,
            selected,
            selected_sub,
            selected_job,
            active_only,
        } => {
            let old_sub_ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
            let old_job_ids: Vec<String> = jobs.iter().map(|j| j.id.clone()).collect();
            let old_sel_sub = *selected_sub;
            let old_sel_job = *selected_job;
            let old_selected = *selected;
            let old_active_only = *active_only;
            let items_changed = *items != fresh_items;
            let jobs_changed = !job_summaries_equal(jobs, &fresh_jobs);
            let inspector_relevant = inspector_relevant_changed(items, &fresh_items);
            *items = fresh_items;
            *jobs = fresh_jobs;
            // Decide after the authoritative record rewrite in the snapshot:
            // a row collected as `running` may just have finished in
            // `sub_records`, and the filter must not hide that finished
            // persistent agent.
            if should_clear_active_only(*active_only, items, jobs) {
                *active_only = false;
            }
            let sub_visible = drawer_visible_sub_indices(items, *active_only);
            let sub_ids: Vec<String> = sub_visible.iter().map(|&i| items[i].id.clone()).collect();
            *selected_sub = preserve_selection(&old_sub_ids, old_sel_sub, &sub_ids);
            let job_visible = drawer_job_visible_indices(jobs, *tab, *active_only);
            let job_ids: Vec<String> = job_visible.iter().map(|&i| jobs[i].id.clone()).collect();
            *selected_job = preserve_selection(&old_job_ids, old_sel_job, &job_ids);
            *selected = match *tab {
                DrawerTab::Subagents => *selected_sub,
                _ => *selected_job,
            };
            (
                items_changed
                    || jobs_changed
                    || *selected_sub != old_sel_sub
                    || *selected_job != old_sel_job
                    || *selected != old_selected
                    || *active_only != old_active_only,
                inspector_relevant,
            )
        }
        ActiveModal::SubagentInspector {
            items,
            jobs,
            current_idx,
            ..
        } => {
            let old_id = items.get(*current_idx).map(|i| i.id.clone());
            let old_idx = *current_idx;
            let items_changed = *items != fresh_items;
            let inspector_relevant = inspector_relevant_changed(items, &fresh_items);
            *items = fresh_items;
            *jobs = fresh_jobs;
            if let Some(id) = old_id {
                if let Some(pos) = items.iter().position(|i| i.id == id) {
                    *current_idx = pos;
                }
            }
            if *current_idx >= items.len() {
                *current_idx = items.len().saturating_sub(1);
            }
            (items_changed || *current_idx != old_idx, inspector_relevant)
        }
        _ => return false,
    };
    if inspector_relevant {
        st.subagent_inspector_revision = st.subagent_inspector_revision.wrapping_add(1);
    }
    changed || inspector_relevant
}

pub(crate) async fn open_task_list(env: &Env<'_>, st: &mut TuiState) {
    open_subagents_list(env, st).await;
}

pub(crate) async fn open_auto_compact_threshold(env: &Env<'_>, st: &mut TuiState) {
    // Web-only: read live auto-compact settings from the daemon session state.
    let threshold = match &env.web_bridge {
        Some(bridge) => bridge
            .fetch_session_state(env.session_id.as_str())
            .await
            .ok()
            .and_then(|s| {
                s.get("auto_compact_threshold")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize)
            })
            .unwrap_or(env.config.agent.auto_compact_threshold),
        None => env.config.agent.auto_compact_threshold,
    };
    st.modal = ActiveModal::InputModal {
        title: "Auto-compact — Threshold".to_string(),
        prompt: "Token threshold, e.g. 200k. Blank keeps the default".to_string(),
        value: threshold.to_string(),
        placeholder: None,
        secret: false,
        action: InputAction::AutoCompactThreshold,
    };
}

pub(crate) fn open_auto_compact_percent(st: &mut TuiState, threshold: usize, current: usize) {
    st.modal = ActiveModal::InputModal {
        title: "Auto-compact — Percentage".to_string(),
        prompt: "Percent of context to compact, 1–100".to_string(),
        value: current.to_string(),
        placeholder: None,
        secret: false,
        action: InputAction::AutoCompactPercent { threshold },
    };
}

pub(crate) fn open_profile_create_name(st: &mut TuiState) {
    st.modal = ActiveModal::InputModal {
        title: "Create Profile — Name".to_string(),
        prompt: "Lowercase letters, digits and '-'".to_string(),
        value: String::new(),
        placeholder: None,
        secret: false,
        action: InputAction::ProfileCreateName,
    };
}

pub(crate) fn open_profile_create_summary(st: &mut TuiState, name: String) {
    st.modal = ActiveModal::InputModal {
        title: "Create Profile — Summary".to_string(),
        prompt: "One line describing what this profile is for".to_string(),
        value: "Custom profile".to_string(),
        placeholder: None,
        secret: false,
        action: InputAction::ProfileCreateSummary { name },
    };
}

pub(crate) fn open_profile_create_providers(st: &mut TuiState, name: String, summary: String) {
    st.modal = ActiveModal::SelectModal {
        title: "Create Profile — Providers".to_string(),
        items: vec![
            "Yes, copy the default profile's credentials".to_string(),
            "No, start with none".to_string(),
        ],
        selected: 0,
        action: SelectAction::ProfileCreateProviders { name, summary },
    };
}

/// Open the live-output inspector for one background job.
pub async fn open_job_inspector(env: &Env<'_>, st: &mut TuiState, job_id: String) {
    st.modal = ActiveModal::JobInspector {
        job_id,
        lines: Vec::new(),
        command: String::new(),
        status: String::new(),
        elapsed_secs: 0,
        scroll: 0,
        follow: true,
    };
    refresh_job_inspector(env, st).await;
}

/// Refresh the open job inspector's tail (peek: never claims delivery).
pub async fn refresh_job_inspector(env: &Env<'_>, st: &mut TuiState) {
    let job_id = match &st.modal {
        ActiveModal::JobInspector { job_id, .. } => job_id.clone(),
        _ => return,
    };
    let Some(bridge) = &env.web_bridge else {
        return;
    };
    let Ok(v) = bridge.poll_job(env.session_id.as_str(), &job_id, 200).await else {
        return;
    };
    let text = v.get("output_tail").and_then(|o| o.as_str()).unwrap_or("");
    let lines: Vec<String> = if text.is_empty() {
        Vec::new()
    } else {
        text.lines().map(|l| l.to_string()).collect()
    };
    let status = v
        .get("status")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let elapsed = v.get("elapsed_secs").and_then(|e| e.as_u64()).unwrap_or(0);
    let command = v
        .get("command")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    if let ActiveModal::JobInspector {
        lines: cur_lines,
        command: cur_cmd,
        status: cur_status,
        elapsed_secs: cur_elapsed,
        ..
    } = &mut st.modal
    {
        *cur_lines = lines;
        *cur_cmd = command;
        *cur_status = status;
        *cur_elapsed = elapsed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(status: &str) -> SubagentUiEntry {
        SubagentUiEntry {
            id: "sub_finished_1".to_string(),
            agent: "explore".to_string(),
            title: "Audit drawer".to_string(),
            status: status.to_string(),
            activity: status.to_string(),
            elapsed_secs: 3,
            model: String::new(),
            turns: Vec::new(),
            log_tail: Vec::new(),
        }
    }

    fn job(status: &str) -> harness_core::tasks::JobSummary {
        harness_core::tasks::JobSummary {
            id: "job_1".to_string(),
            command: "echo hi".to_string(),
            workdir: ".".to_string(),
            status: status.to_string(),
            elapsed_secs: 1,
            log_path: "job_1.log".to_string(),
            is_daemon: false,
        }
    }

    #[test]
    fn stale_running_collection_to_completed_record_clears_active_only() {
        // `collect_subagent_entries` can hand back a stale `running` status;
        // the authoritative record rewrite in `refresh_subagents_if_open`
        // then lands `completed`. Deciding the filter against the stale
        // snapshot keeps `active_only` set and hides the finished agent.
        let stale_running = vec![entry("running")];
        assert!(!should_clear_active_only(true, &stale_running, &[]));

        let mut finished = entry("completed");
        finished.activity = "completed".to_string();
        assert!(should_clear_active_only(true, &[finished.clone()], &[]));
        assert_eq!(
            drawer_visible_sub_indices(&[finished], false),
            vec![0],
            "finished persistent agent stays visible once the filter clears"
        );
    }

    #[test]
    fn stale_running_snapshot_finishes_to_completed_when_not_live() {
        // No sub-record and no live delegate left: the helper must pull the
        // row out of `running` so the drawer snapshot stops spinning and
        // `should_clear_active_only` can unfilter it. Live rows are untouched.
        let mut stale = entry("running");
        stale.activity = "running".to_string();
        finish_stale_running(&mut stale, false);
        assert_eq!(stale.status, "completed");
        assert_eq!(stale.activity, "completed");
        assert!(should_clear_active_only(true, &[stale.clone()], &[]));
        assert_eq!(drawer_visible_sub_indices(&[stale], false), vec![0]);

        let mut live = entry("running");
        finish_stale_running(&mut live, true);
        assert_eq!(live.status, "running");
        assert!(!should_clear_active_only(true, &[live], &[]));

        let mut failed = entry("running");
        failed.activity = "failed: boom".to_string();
        finish_stale_running(&mut failed, false);
        assert_eq!(failed.status, "failed: boom");
        assert_eq!(failed.activity, "failed: boom");
    }

    #[test]
    fn active_only_stays_set_while_any_row_is_still_active() {
        let running = vec![entry("running")];
        assert!(!should_clear_active_only(true, &running, &[]));

        let finished = vec![entry("completed")];
        let active_job = vec![job("running")];
        assert!(!should_clear_active_only(true, &finished, &active_job));
    }

    #[test]
    fn active_only_never_clears_without_rows_or_when_already_off() {
        assert!(!should_clear_active_only(true, &[], &[]));
        let finished = vec![entry("completed")];
        assert!(!should_clear_active_only(false, &finished, &[]));
    }
}

