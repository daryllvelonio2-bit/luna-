//! voice_actions

use super::*;

pub async fn handle_voice_slash_command(
    env: &mut Env<'_>,
    st: &mut TuiState,
    arg: Option<&str>,
) -> Result<(), HarnessError> {
    let sub = arg.map(str::trim).map(str::to_ascii_lowercase);
    match sub.as_deref() {
        Some("status") => {}
        Some("setup" | "config" | "settings") => {
            open_settings_menu(env, st, 12);
        }
        Some("off" | "stop" | "disable") => {
            if st.voice_active {
                deactivate_voice(env, st).await;
            }
        }
        Some("on" | "start" | "enable") => {
            if !st.voice_active {
                activate_voice(env, st).await;
            }
        }
        None => {
            if st.voice_active {
                deactivate_voice(env, st).await;
            } else {
                activate_voice(env, st).await;
            }
        }
        Some(_) => {}
    }
    Ok(())
}

pub async fn activate_voice(env: &Env<'_>, st: &mut TuiState) {
    st.voice_active = true;
    st.voice_speech_queue.warm_up(24_000);
    crate::commands::voice::live_tts::spawn_warm_up_live_tts(
        env.cred_manager.clone(),
        env.config.voice.voice_name.clone(),
    );
    if let Some(bridge) = &env.web_bridge {
        let _ = bridge
            .set_session_config(
                env.session_id.as_str(),
                serde_json::json!({ "voice_mode": true }),
            )
            .await;
    }

    if let Some(old) = st.voice_cancel.take() {
        old.cancel();
    }
    let cancel = CancellationToken::new();
    st.voice_cancel = Some(cancel.clone());

    let voice_tx = st.voice_tx.clone();
    let is_playing = st.voice_is_playing.clone();
    let config = env.config.clone();
    let cred_manager = env.cred_manager.clone();
    let discovery = env.discovery.clone();
    tokio::spawn(async move {
        crate::commands::voice::run_background_voice_listener(
            config,
            cred_manager,
            discovery,
            voice_tx,
            is_playing,
            cancel,
        )
        .await;
    });
}

pub async fn deactivate_voice(env: &Env<'_>, st: &mut TuiState) {
    st.voice_active = false;
    if let Some(bridge) = &env.web_bridge {
        let _ = bridge
            .set_session_config(
                env.session_id.as_str(),
                serde_json::json!({ "voice_mode": false }),
            )
            .await;
    }

    if let Some(cancel) = st.voice_cancel.take() {
        cancel.cancel();
    }
    crate::commands::voice::live_tts::drop_live_tts_session();
    st.voice_speech_queue.interrupt();
    st.voice_stream_offset = 0;
    st.voice_stream_in_code = false;
    st.voice_spoken_any = false;
    st.voice_ack_sent = false;
    if let Some(c) = st.voice_reply_cancel.take() {
        c.cancel();
    }
    st.voice_speaking_detected = false;
    st.voice_transcribing = false;
    st.voice_audio_level = 0.0;
    st.voice_pending_autosend_at = None;
}

/// Stream newly completed substantive sentences from the live assistant response into `VoiceSpeechQueue`
/// in real time while tokens are generating, suppressing trivial preamble chatter ("Alright, I'll...").
pub fn pump_voice_streaming_tts(env: &Env<'_>, st: &mut TuiState) {
    if !st.voice_active || st.active_turn.is_none() || st.voice_speech_queue.is_turn_muted() {
        return;
    }

    let live_text = env.ui.live_content_snapshot();
    if live_text.len() < st.voice_stream_offset
        || !live_text.is_char_boundary(st.voice_stream_offset)
    {
        st.voice_stream_offset = 0;
        st.voice_stream_in_code = false;
    }

    if live_text.len() > st.voice_stream_offset {
        let (chunks, consumed) = crate::commands::voice::extract_ready_speech_chunks(
            &live_text[st.voice_stream_offset..],
            &mut st.voice_stream_in_code,
            !st.voice_spoken_any,
        );
        st.voice_stream_offset += consumed;
        for chunk in chunks {
            if crate::commands::voice::is_filler_speech(&chunk) {
                continue;
            }
            st.voice_speech_queue.enqueue(
                &chunk,
                env.config,
                &env.cred_manager,
                Some(st.voice_tx.clone()),
            );
            st.voice_spoken_any = true;
        }
    }
}

pub async fn handle_voice_event(
    env: &Env<'_>,
    st: &mut TuiState,
    evt: crate::commands::voice::VoiceEvent,
) {
    match evt {
        crate::commands::voice::VoiceEvent::Transcript(query) => {
            st.voice_speaking_detected = false;
            st.voice_transcribing = false;
            st.voice_audio_level = 0.0;
            handle_incoming_voice_input(env, st, query).await;
        }
        crate::commands::voice::VoiceEvent::SpeechDetected(level) => {
            st.voice_speaking_detected = true;
            st.voice_transcribing = false;
            st.voice_audio_level = level;
        }
        crate::commands::voice::VoiceEvent::SpeechLevel(level) => {
            if st.voice_speaking_detected {
                st.voice_audio_level = level;
            }
        }
        crate::commands::voice::VoiceEvent::Transcribing => {
            st.voice_speaking_detected = false;
            st.voice_transcribing = true;
            st.voice_audio_level = 0.0;
        }
        crate::commands::voice::VoiceEvent::SpeechIdle => {
            st.voice_speaking_detected = false;
            st.voice_transcribing = false;
            st.voice_audio_level = 0.0;
        }
        crate::commands::voice::VoiceEvent::BargeIn => {
            // Immediate barge-in: stop active playback
            st.voice_speech_queue.interrupt();
            st.voice_stream_offset = 0;
            st.voice_stream_in_code = false;
            st.voice_spoken_any = false;
            st.voice_ack_sent = false;
            st.voice_speaking_detected = true;
            st.voice_transcribing = false;
            st.voice_audio_level = 0.6;
        }
        crate::commands::voice::VoiceEvent::Notice(_) => {}
        crate::commands::voice::VoiceEvent::Error(err) => {
            st.voice_speaking_detected = false;
            st.voice_transcribing = false;
            st.voice_audio_level = 0.0;
            env.ui.set_transient_error(Some(err.clone()));
        }
    }
}

pub async fn handle_incoming_voice_input(env: &Env<'_>, st: &mut TuiState, voice_query: String) {
    let trimmed = voice_query.trim();
    if trimmed.is_empty() {
        return;
    }
    // Barge-in: interrupt ongoing speech playback immediately and unmute for the new turn
    if let Some(c) = st.voice_reply_cancel.take() {
        c.cancel();
    }
    st.voice_reply_cancel = Some(CancellationToken::new());
    st.voice_speech_queue.interrupt();
    st.voice_speech_queue.set_turn_muted(false);
    st.voice_stream_offset = 0;
    st.voice_stream_in_code = false;
    st.voice_spoken_any = false;
    st.voice_ack_sent = false;

    if !env.config.voice.auto_send {
        // Verify before send: type detected transcript into the composer text box for review/editing.
        st.voice_pending_autosend_at = None;
        st.composer.move_end();
        if !st.composer.text.is_empty()
            && !st
                .composer
                .text
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace)
        {
            st.composer.insert_char(' ');
        }
        st.composer.insert_str(trimmed);
        sync_slash_popup(env, st);
        return;
    }

    // Auto-send (default): immediately submit the turn so voice answers without artificial delay.
    st.composer.clear();
    st.voice_pending_autosend_at = None;
    dispatch_voice_turn_direct(env, st, trimmed);
}

pub async fn flush_voice_pending_autosend(
    env: &mut Env<'_>,
    st: &mut TuiState,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
) -> Result<Flow, HarnessError> {
    st.voice_pending_autosend_at = None;
    if st.composer.text.trim().is_empty() {
        return Ok(Flow::Continue);
    }
    submit_composer(env, st, terminal).await
}

pub(crate) fn dispatch_voice_turn_direct(env: &Env<'_>, st: &mut TuiState, trimmed: &str) {
    if st.remote_turn_active && env.web_bridge.is_some() {
        let notice = "↳ Voice redirecting active turn".to_string();
        super::send_remote_mid_turn_message(
            trimmed.to_string(),
            Vec::new(),
            "redirect",
            notice,
            trimmed,
            env,
            st,
        );
    } else if st.active_turn.is_some() {
        match env.interrupt_handle.interrupt(trimmed) {
            harness_core::InterruptOutcome::Streaming => {}
            harness_core::InterruptOutcome::Queued => {}
            harness_core::InterruptOutcome::Idle => {
                st.queue.push_back(trimmed.to_string());
                env.ui.set_queue_depth(st.queue.len());
            }
        }
    } else if env.compacting.load(Ordering::SeqCst) {
        st.queue.push_back(trimmed.to_string());
        env.ui.set_queue_depth(st.queue.len());
    } else {
        st.jump_to_latest();
        let display = format!("🎤 {trimmed}");
        super::launch_remote_or_local_turn(trimmed, Some(&display), env, st);
        if st.voice_active && !st.voice_speech_queue.is_turn_muted() {
            let ack = crate::commands::voice::generate_instant_voice_ack(trimmed);
            env.in_flight_tools
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(crate::commands::chat::render::TurnProcessItem::assistant_text(&ack));
            st.voice_speech_queue.enqueue(
                &ack,
                env.config,
                &env.cred_manager,
                Some(st.voice_tx.clone()),
            );
            st.voice_spoken_any = true;
            st.voice_ack_sent = true;
        }
    }
}
