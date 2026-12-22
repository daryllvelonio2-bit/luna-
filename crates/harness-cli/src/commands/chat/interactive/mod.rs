//! The attended REPL: one event loop over keys, agent events and background channels.
//!
//! The loop is the only place that owns the terminal. Everything it does is a call into a
//! focused handler in a sibling module, each of which takes the shared [`Env`] and the loop's
//! [`ReplState`].

mod command;
mod gate;
pub(super) use gate::{prompt_gate, GateChoice};
mod enter;
mod keys;
mod startup;
pub(super) mod state;
mod tick;
mod turn_end;

use harness_core::{HarnessError, SessionStore};

use super::clear_on_exit;
use super::setup::ChatRuntime;
use super::status::QUOTA_REFRESH_INTERVAL;
use super::ui::{ANIMATION_INTERVAL, LANDING_FRAME_INTERVAL};
pub(in crate::commands::chat) use state::{Env, Flow};

/// Run the attended loop until the user leaves, the key channel closes, or a command asks to exit.
pub(super) async fn run(runtime: &mut ChatRuntime) -> Result<(), HarnessError> {
    let mut env = Env::new(runtime);
    let startup = startup::seed(&mut env).await?;
    let startup::Startup {
        st,
        key_rx,
        _raw_terminal,
        _kitty_guard,
    } = startup;
    let mut st = st;
    let mut key_rx = key_rx;

    #[cfg(unix)]
    let mut sigwinch =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change()).ok();

    // Drives the live region: streamed reasoning and the running-tool spinner advance on this
    // tick rather than on every delta, so a fast token stream cannot outrun the redraw.
    let mut animation = tokio::time::interval(ANIMATION_INTERVAL);
    animation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // The landing shower moves faster than the spinner, so it gets its own tick. It costs a
    // timer that does nothing once the mark has settled, and in exchange the first screen is
    // alive while the user is reading it instead of ending before the prompt appears.
    let mut landing_animation = tokio::time::interval(LANDING_FRAME_INTERVAL);
    landing_animation.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        // Only tick while something on screen is actually moving. At idle the
        // animation/landing intervals used to fire every 80/33 ms and repaint
        // an unchanged frame; the timer-driven leftovers (quota countdown,
        // idle memory pass) sleep straight until their deadline instead.
        let animating = st.active_turn
            || env.compacting.load(std::sync::atomic::Ordering::SeqCst)
            || !st.queue.is_empty()
            || st.pending_job_turn.is_some()
            || st.pending_delegate_turn.is_some()
            || env.ui.has_live_activity()
            || env.ui.is_compacting()
            || env.ui.is_memory_distilling();
        let idle_deadline = {
            let mut next: Option<std::time::Instant> = None;
            let mut consider = |at: std::time::Instant| {
                next = Some(match next {
                    Some(cur) => cur.min(at),
                    None => at,
                });
            };
            if env.ui.has_quota_countdown() {
                consider(tick::quota_clock_deadline(
                    st.quota_refreshed_at,
                    std::time::Instant::now(),
                ));
            }
            if !animating {
                if let Some(at) = st
                    .idle_pass
                    .next_deadline(st.turns.len(), env.config.memory.background_idle_secs)
                {
                    consider(at);
                }
            }
            next
        };

        tokio::select! {
            _ = async {
                #[cfg(unix)]
                {
                    match sigwinch.as_mut() {
                        Some(sig) => { sig.recv().await; }
                        None => std::future::pending().await,
                    }
                }
                #[cfg(not(unix))]
                {
                    std::future::pending::<()>().await
                }
            } => {
                // Trailing-edge debounce: a drag fires a burst of SIGWINCH; wait for
                // 120 ms of quiet, then reflow once at the final size.
                #[cfg(unix)]
                {
                    if let Some(sig) = sigwinch.as_mut() {
                        loop {
                            tokio::select! {
                                _ = tokio::time::sleep(std::time::Duration::from_millis(120)) => break,
                                _ = sig.recv() => {}
                            }
                        }
                    }
                }
                // A resize changes how every soft-wrapped line lays out. The live region and
                // input box are redrawn by handle_resize, but the transcript above them was
                // printed at the old width and stays frozen there. Clear and re-render the
                // whole screen so old messages reflow to the new width.
                tick::reflow(&env, &st);
            }

            _ = animation.tick(), if animating => {
                tick::animation(&mut env, &mut st);
            }

            _ = landing_animation.tick(), if env.ui.has_landing() && !env.ui.modal_active() => {
                env.ui.animate_landing();
            }

            _ = async {
                match idle_deadline {
                    Some(deadline) => {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline))
                            .await
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                // Deadline reached: handle only what is due. The quota clock
                // repaints itself when a minute passes; the idle pass notes
                // idleness for the daemon saver. No unconditional animation.
                env.ui.refresh_quota_clock();
                if st.quota_refreshed_at.elapsed() >= QUOTA_REFRESH_INTERVAL {
                    st.quota_refreshed_at = std::time::Instant::now();
                    tokio::spawn(super::status::refresh_antigravity_quota_owned(
                        env.ui.clone(),
                        env.current_provider.clone(),
                        env.current_model.clone(),
                        env.cred_manager.clone(),
                        Some(env.session_id.clone()),
                    ));
                }
                let busy = st.active_turn
                    || env.compacting.load(std::sync::atomic::Ordering::SeqCst)
                    || !st.queue.is_empty();
                let _ = st.idle_pass.tick(
                    st.turns.len(),
                    busy,
                    env.config.memory.background_idle_secs,
                    std::time::Instant::now(),
                );
            }

            maybe_approval = env.approval_rx.recv() => {
                tick::approval(&env, &mut key_rx, maybe_approval).await;
            }

            maybe_sudo = env.sudo_rx.recv() => {
                tick::sudo(&env, &mut key_rx, maybe_sudo).await;
            }

            maybe_clarify = env.clarify_rx.recv() => {
                tick::clarify(&env, &mut key_rx, maybe_clarify).await;
            }

            maybe_job = env.job_rx.recv() => {
                tick::job(&mut env, &mut st, maybe_job).await;
            }

            maybe_delegate = env.delegate_rx.recv() => {
                tick::subagent(&mut env, &mut st, maybe_delegate).await;
            }

            maybe_key = key_rx.recv() => {
                let key = match maybe_key {
                    Some(k) => k,
                    None => break,
                };
                if keys::handle(&mut env, &mut st, &mut key_rx, key).await? == Flow::Break {
                    break;
                }
            }

            maybe_remote = async {
                if let Some(ref mut rx) = env.remote_event_rx {
                    rx.recv().await
                } else {
                    std::future::pending().await
                }
            } => {
                if let Some(evt) = maybe_remote {
                    turn_end::remote_event(&mut env, &mut st, evt).await;
                }
            }
        }
    }

    // SessionEnd hooks run on the daemon agent (web-only); the local stub
    // agent has no hook registry to emit to.

    clear_on_exit();
    let session_record = env.store.get(env.session_id).await.ok();
    if let Some(record) = session_record {
        if record.message_count == 0 && st.turns.is_empty() {
            let _ = env.store.delete_session(env.session_id).await;
        } else if record.name.is_empty() {
            println!("Resume: luna --session {}", env.session_id);
        } else {
            println!(
                "Resume: luna --session {}    (name: {})",
                env.session_id, record.name
            );
        }
    }
    Ok(())
}
