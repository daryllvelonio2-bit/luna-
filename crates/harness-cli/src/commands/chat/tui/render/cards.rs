//! cards — facade over the split card submodules.
//!
//! Bodies were moved verbatim from the former single `cards.rs`; this module
//! only declares the submodules and re-exports their items so existing
//! `render::*` paths are unchanged.

pub(crate) mod diff;
pub(crate) mod process;
pub(crate) mod shared;
pub(crate) mod status;
pub(crate) mod thinking;
pub(crate) mod todo;
pub(crate) mod tool;

#[allow(unused_imports)]
pub(crate) use shared::*;

#[allow(unused_imports)]
pub(crate) use status::*;

#[allow(unused_imports)]
pub(crate) use thinking::*;

#[allow(unused_imports)]
pub(crate) use tool::*;

#[allow(unused_imports)]
pub(crate) use diff::*;

#[allow(unused_imports)]
pub(crate) use todo::*;

#[allow(unused_imports)]
pub(crate) use process::*;

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;
    use crate::commands::chat::tui::state::{LiveThinkingView, TranscriptClickTarget};
    use unicode_width::UnicodeWidthStr;

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>()
    }

    fn idle_snap() -> TuiLiveSnapshot {
        TuiLiveSnapshot::default()
    }

    fn tool_item(tool_name: &str, running: bool) -> crate::commands::chat::render::TurnProcessItem {
        crate::commands::chat::render::TurnProcessItem {
            tool_name: tool_name.to_string(),
            call_formatted: format!("{tool_name}()"),
            result_formatted: if running {
                String::new()
            } else {
                "done".to_string()
            },
            diff_lines: Vec::new(),
            output: String::new(),
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }
    }

    #[test]
    fn idle_line_never_shows_a_timer_or_thinking_word() {
        let snap = idle_snap();
        for bucket in 0..LUNA_GENERIC_LINES.len() {
            let secs = bucket as f32 * LUNA_STATUS_BUCKET_SECS + 1.0;
            let line = luna_thinking_line(&snap, &[], 0, secs);
            assert!(!line.contains("Thinking"), "{line}");
            assert!(
                !line.chars().any(|c| c.is_ascii_digit()),
                "no timer digits in idle line: {line}"
            );
            assert!(
                line.chars().any(|c| (c as u32) >= 0x2000),
                "idle line carries an emoticon: {line}"
            );
        }
    }

    #[test]
    fn idle_branch_renders_the_helper_line_without_a_timer() {
        let snap = idle_snap();
        let mut out: Vec<Line<'static>> = Vec::new();
        let mut hits = Vec::new();
        let mut content_cache = crate::commands::chat::tui::state::LiveContentCache::default();
        let mut reasoning_cache = crate::commands::chat::tui::state::LiveReasoningCache::default();
        let mut active_cache = Vec::new();
        render_active_turn_process(
            &mut out,
            &mut hits,
            &mut content_cache,
            &mut reasoning_cache,
            &mut active_cache,
            &snap,
            &[],
            false,
            false,
            None,
            &std::collections::HashSet::new(),
            &std::collections::HashSet::new(),
            LiveThinkingView::Tail,
            0,
            12.3,
            84,
            80,
            false,
            false,
        );
        let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(
            out.is_empty(),
            "idle branch renders nothing into the transcript (status phrase \
             lives in the chrome strip; see \
             idle_turn_status_is_the_last_chrome_row): {joined}"
        );
        assert!(
            !joined.contains("Luna is"),
            "status phrase moved to the chrome strip: {joined}"
        );
        assert!(!joined.contains("Thinking…"), "no timer word: {joined}");
        assert!(!joined.contains("12.3s"), "no turn timer: {joined}");
        assert!(
            !joined.contains("Thought:"),
            "other branches untouched: {joined}"
        );
    }

    #[test]
    fn successive_slow_buckets_never_repeat_back_to_back() {
        let snap = idle_snap();
        let mut prev: Option<&'static str> = None;
        // Sweep three full pool cycles: the stride bag must visit every
        // line before any repeats, and never repeat back-to-back, including
        // across the cycle boundary.
        let mut seen: std::collections::HashSet<&'static str> = std::collections::HashSet::new();
        for bucket in 0..(LUNA_GENERIC_LINES.len() * 3) {
            let secs = bucket as f32 * LUNA_STATUS_BUCKET_SECS + 1.0;
            let line = luna_thinking_line(&snap, &[], 0, secs);
            assert_ne!(
                Some(line),
                prev,
                "immediate repeat at bucket {bucket}: {line}"
            );
            if bucket < LUNA_GENERIC_LINES.len() {
                assert!(seen.insert(line), "first cycle repeats {line} at {bucket}");
            }
            prev = Some(line);
        }
        assert_eq!(
            seen.len(),
            LUNA_GENERIC_LINES.len(),
            "first cycle visits every generic line exactly once"
        );
        // Same bucket, later fast ticks: line must stay put (no flicker).
        // With no turn clock the tick fallback (63 ticks ≈ 5s) drives the
        // bucket, so ticks 0..63 must all agree.
        let first = luna_thinking_line(&snap, &[], 0, 0.0);
        for tick in 1..63 {
            assert_eq!(
                luna_thinking_line(&snap, &[], tick, 0.0),
                first,
                "tick {tick}"
            );
        }
    }

    #[test]
    fn later_turns_start_on_a_different_line_than_the_first() {
        // The global spinner tick folds into a per-turn offset, so a turn
        // begun after the tick has advanced does not open on the pool's
        // first phrase like the very first turn did.
        let snap = idle_snap();
        let first_turn_start = luna_thinking_line(&snap, &[], 0, 1.0);
        // tick 63*7 is still bucket 0 of the fallback clock in a real turn,
        // but the offset (spinner_tick / 63) must have moved the pick.
        let later_turn_start = luna_thinking_line(&snap, &[], 63 * 7, 1.0);
        assert_ne!(
            first_turn_start, later_turn_start,
            "offset failed to shift the starting line"
        );
    }

    #[test]
    fn delegate_context_yields_a_hiring_line() {
        let mut snap = idle_snap();
        snap.delegate_count = 1;
        let line = luna_thinking_line(&snap, &[], 0, 1.0);
        assert!(LUNA_DELEGATE_LINES.contains(&line), "{line}");
        assert!(
            line.chars().any(|c| (c as u32) >= 0x2000),
            "delegate line carries an emoticon: {line}"
        );

        let mut snap2 = idle_snap();
        snap2.activity_tool_name = Some("delegate_task".to_string());
        assert!(LUNA_DELEGATE_LINES.contains(&luna_thinking_line(&snap2, &[], 0, 1.0)));

        let running = vec![tool_item("delegate_task", true)];
        assert!(LUNA_DELEGATE_LINES.contains(&luna_thinking_line(&idle_snap(), &running, 0, 1.0)));
    }

    #[test]
    fn named_tool_context_yields_the_mapped_task_line() {
        let read_pool = luna_tool_lines("read_file").expect("mapped");
        let mut snap = idle_snap();
        snap.activity_tool_name = Some("read_file".to_string());
        assert!(
            read_pool.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "read context must yield a read_file pool line"
        );

        let terminal_pool = luna_tool_lines("terminal").expect("mapped");
        let mut snap = idle_snap();
        snap.activity_tool_name = Some("terminal".to_string());
        let line = luna_thinking_line(&snap, &[], 0, 1.0);
        assert!(terminal_pool.contains(&line), "{line}");

        let patch_pool = luna_tool_lines("patch").expect("mapped");
        let running = vec![tool_item("patch", true)];
        assert!(patch_pool.contains(&luna_thinking_line(&idle_snap(), &running, 0, 1.0)));
    }

    #[test]
    fn status_pool_follows_what_the_call_is_doing() {
        // adb commands read as device work, whatever the tool name is.
        let mut snap = idle_snap();
        snap.activity_tool_name = Some("terminal".to_string());
        snap.activity_args = Some(serde_json::json!({"command": "adb shell screencap -p"}));
        assert!(
            LUNA_DEVICE_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "adb must yield device lines"
        );

        // git commands read as git work.
        snap.activity_args = Some(serde_json::json!({"command": "git -C shiina diff --stat"}));
        assert!(
            LUNA_GIT_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "git must yield git lines"
        );

        // Wrappers and env prefixes do not hide the real program.
        snap.activity_args = Some(serde_json::json!({"command": "sudo adb reboot"}));
        assert!(
            LUNA_DEVICE_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "sudo adb must yield device lines"
        );

        // Compound commands lead with the first program.
        snap.activity_args = Some(serde_json::json!({"command": "cargo test; echo done"}));
        assert!(
            LUNA_BUILD_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            "cargo must yield build lines"
        );

        // Path context: Kotlin files and screenshots name themselves.
        let mut snap = idle_snap();
        snap.activity_tool_name = Some("read_file".to_string());
        snap.activity_args = Some(serde_json::json!({"path": "shiina/src/MainActivity.kt"}));
        assert!(
            LUNA_ANDROID_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            ".kt must yield Android lines"
        );
        snap.activity_tool_name = Some("view_image".to_string());
        snap.activity_args = Some(serde_json::json!({"path": "shots/home.png"}));
        assert!(
            LUNA_IMAGE_LINES.contains(&luna_thinking_line(&snap, &[], 0, 1.0)),
            ".png must yield image lines"
        );

        // In-flight items classify by their own arguments too.
        let mut item = tool_item("terminal", true);
        item.arguments = Some(serde_json::json!({"command": "docker logs app"}));
        assert!(
            LUNA_OPS_LINES.contains(&luna_thinking_line(&idle_snap(), &[item], 0, 1.0)),
            "in-flight docker must yield ops lines"
        );

        // Foreground tool beats an in-flight delegate for the status flavour.
        let mut snap = idle_snap();
        snap.delegate_count = 1;
        snap.activity_tool_name = Some("terminal".to_string());
        snap.activity_args = Some(serde_json::json!({"command": "adb devices"}));
        let line = luna_thinking_line(&snap, &[], 0, 1.0);
        assert!(
            LUNA_DEVICE_LINES.contains(&line),
            "foreground adb must win over delegate: {line}"
        );
    }

    #[test]
    fn every_pool_line_is_short_and_carries_an_emoticon() {
        const MAX_W: usize = 44;
        let mut all: Vec<&'static str> = LUNA_GENERIC_LINES
            .iter()
            .chain(LUNA_DELEGATE_LINES.iter())
            .copied()
            .collect();
        for tool in [
            "terminal",
            "read_file",
            "patch",
            "search_files",
            "list_files",
            "write_file",
            "web_search",
            "web_fetch",
            "memory_search",
        ] {
            let pool = luna_tool_lines(tool).expect("mapped");
            all.extend(pool.iter().copied());
        }
        // Context pools (command/path classified) obey the same ceiling.
        for (tool, args) in [
            (
                "terminal",
                serde_json::json!({"command": "adb shell input tap 100 200"}),
            ),
            (
                "terminal",
                serde_json::json!({"command": "git diff --stat"}),
            ),
            (
                "terminal",
                serde_json::json!({"command": "cargo test --workspace"}),
            ),
            ("terminal", serde_json::json!({"command": "docker ps"})),
            (
                "terminal",
                serde_json::json!({"command": "ssh host uptime"}),
            ),
            (
                "terminal",
                serde_json::json!({"command": "curl -s https://x"}),
            ),
            (
                "read_file",
                serde_json::json!({"path": "src/MainActivity.kt"}),
            ),
            ("read_file", serde_json::json!({"path": "src/lib.rs"})),
            (
                "view_image",
                serde_json::json!({"path": "shots/screen.png"}),
            ),
            ("read_file", serde_json::json!({"path": "README.md"})),
        ] {
            let pool = luna_context_pool(tool, Some(&args), None).expect("context mapped");
            all.extend(pool.iter().copied());
        }
        for line in &all {
            assert!(!line.trim().is_empty(), "pool line not blank");
            assert!(line.width() <= MAX_W, "{line} is {} wide", line.width());
            assert!(
                line.chars().any(|c| (c as u32) >= 0x2000),
                "line carries an emoticon: {line}"
            );
        }
        // Openings deliberately vary, so no single prefix carries the pool:
        // the generic pool must contain at least one line of each shape.
        let has = |prefix: &str| LUNA_GENERIC_LINES.iter().any(|l| l.starts_with(prefix));
        assert!(has("Luna is "), "generic pool keeps some 'Luna is' lines");
        assert!(has("Luna's "), "generic pool keeps some \"Luna's\" lines");
        assert!(has("Luna: "), "generic pool keeps some 'Luna:' lines");
        assert!(
            LUNA_GENERIC_LINES
                .iter()
                .any(|l| l.chars().next().is_some_and(|c| (c as u32) >= 0x2000)),
            "generic pool keeps some emoji-first lines"
        );
        assert!(
            LUNA_GENERIC_LINES
                .iter()
                .any(|l| l.chars().next().is_some_and(|c| c.is_ascii_uppercase())),
            "generic pool keeps some bare-fragment lines"
        );
        assert!(LUNA_GENERIC_LINES.len() >= 16, "generic pool is varied");
        assert!(LUNA_DELEGATE_LINES.len() >= 6, "delegate pool is varied");
    }

    #[test]
    fn ping_pong_and_unfold_curve_are_smooth_and_bounded() {
        let wave: Vec<usize> = (0..10).map(|s| ping_pong(s, 3)).collect();
        assert_eq!(wave, vec![0, 1, 2, 3, 2, 1, 0, 1, 2, 3]);
        assert_eq!(ping_pong(5, 0), 0);

        let curve: Vec<usize> = (0..6).map(|age| unfold_visible_body(age, 12)).collect();
        assert_eq!(curve, vec![0, 2, 4, 7, 11, 12]);
        assert_eq!(unfold_visible_body(0, 0), 0);
    }

    #[test]
    fn running_patch_card_uses_full_box_wave_without_indeterminate_track() {
        let mut out = Vec::new();
        let mut hits = Vec::new();
        let args = serde_json::json!({ "path": "src/render/cards.rs" });
        push_running_tool_card(
            &mut out,
            &mut hits,
            Some(TranscriptClickTarget::ToggleLiveToolStep(0)),
            false,
            None,
            "patch",
            Some(&args),
            None,
            None,
            0.4,
            0,
            &[],
            16,
            80,
            76,
        );
        let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(
            joined.contains("Patch in progress - src/render/cards.rs (0.4s)"),
            "expected patch-in-progress header with filename, got:\n{joined}"
        );
        assert!(
            !joined.contains("preparing diff…"),
            "old indeterminate text track must be replaced by full-box wave:\n{joined}"
        );
        // Boxed card invariant: top & bottom padding rows start with `│`.
        assert!(is_card_blank_row(&out[0]), "top padding row must be boxed");
        assert!(
            is_card_blank_row(&out[out.len() - 2]),
            "bottom padding row must stay boxed"
        );
        // When animating on a color terminal, wave blends multiple RGB spans across the box.
        if !crate::commands::chat::tui::theme::mono_requested()
            && !crate::commands::chat::tui::reduced_motion()
        {
            assert!(
                out[0].spans.len() > 2,
                "expected smooth multi-span RGB wave on running card padding row, got {:?}",
                out[0].spans
            );
        }
        assert!(
            hits.iter()
                .any(|(_, t)| *t == TranscriptClickTarget::ToggleLiveToolStep(0)),
            "running patch card must remain clickable"
        );
    }

    #[test]
    fn completed_diff_card_unfolds_smoothly_preserving_frame_and_hits() {
        let diff_item = crate::commands::chat::render::TurnProcessItem {
            tool_name: "patch".to_string(),
            call_formatted: "patch(src/app.rs)".to_string(),
            result_formatted: "✔ applied".to_string(),
            diff_lines: vec![
                "@@ -1,4 +1,5 @@".to_string(),
                " fn main() {".to_string(),
                "-    old_line();".to_string(),
                "+    new_line_1();".to_string(),
                "+    new_line_2();".to_string(),
                " }".to_string(),
            ],
            output: String::new(),
            output_dropped: 0,
            arguments: Some(serde_json::json!({ "path": "src/app.rs" })),
            duration_secs: Some(0.3),
            is_error: false,
            diff_counts: None,
        };
        let in_flight = vec![diff_item];
        let snap = idle_snap();
        let mut content_cache = crate::commands::chat::tui::state::LiveContentCache::default();
        let mut reasoning_cache = crate::commands::chat::tui::state::LiveReasoningCache::default();
        let mut active_cache = Vec::new();
        let empty = std::collections::HashSet::new();

        let mut render_at = |tick: usize| {
            let mut out = Vec::new();
            let mut hits = Vec::new();
            render_active_turn_process(
                &mut out,
                &mut hits,
                &mut content_cache,
                &mut reasoning_cache,
                &mut active_cache,
                &snap,
                &in_flight,
                false,
                false,
                None,
                &empty,
                &empty,
                LiveThinkingView::Tail,
                tick,
                1.0,
                80,
                76,
                false,
                false,
            );
            (out, hits)
        };

        // Frame 0 (arrival at tick 10): header + badge + closed bottom frame + green rail glow.
        let (f0, h0) = render_at(10);
        let text0 = f0.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(text0.contains("Edit src/app.rs (0.3s)"), "{text0}");
        assert!(text0.contains("+2 -1"), "header diff badge: {text0}");
        assert!(is_card_blank_row(&f0[0]), "frame 0 top padding intact");
        assert!(
            is_card_blank_row(&f0[f0.len() - 2]),
            "frame 0 bottom padding intact"
        );
        assert_eq!(
            f0[1].spans[0].style.fg,
            Some(green_ok()),
            "arrival frame lights left rail green"
        );
        assert!(
            h0.iter().all(|(row, _)| *row < f0.len()),
            "all hit targets stay in bounds during unfold"
        );

        // Mid-unfold (tick 11, age 1): strictly taller than frame 0, still bounded, frame closed.
        let (f1, h1) = render_at(11);
        assert!(f1.len() > f0.len(), "card unfolds monotonically");
        assert!(
            is_card_blank_row(&f1[f1.len() - 2]),
            "mid-unfold bottom padding stays intact"
        );
        assert!(h1.iter().all(|(row, _)| *row < f1.len()));

        // Settled (tick 16, age 6): full diff visible with tinted add/del strips and subtle rail.
        let (f_settled, h_settled) = render_at(16);
        assert!(f_settled.len() >= f1.len());
        let text_settled = f_settled
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text_settled.contains("+    new_line_2();"),
            "{text_settled}"
        );
        assert!(text_settled.contains("-    old_line();"), "{text_settled}");
        let add_row = f_settled
            .iter()
            .find(|l| line_text(l).contains("+    new_line_1();"))
            .expect("add diff row");
        assert!(
            add_row
                .spans
                .iter()
                .any(|s| s.style.bg == Some(diff_add_bg())),
            "addition row uses diff_add_bg tint"
        );
        let del_row = f_settled
            .iter()
            .find(|l| line_text(l).contains("-    old_line();"))
            .expect("del diff row");
        assert!(
            del_row
                .spans
                .iter()
                .any(|s| s.style.bg == Some(diff_del_bg())),
            "deletion row uses diff_del_bg tint"
        );
        assert_eq!(
            f_settled[1].spans[0].style.fg,
            Some(border_subtle()),
            "settled card rail returns to border_subtle"
        );
        assert!(h_settled.iter().all(|(row, _)| *row < f_settled.len()));
    }
}
