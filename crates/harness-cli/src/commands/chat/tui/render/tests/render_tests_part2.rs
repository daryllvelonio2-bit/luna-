use super::render_tests::line_text;
use super::test_dummy_tui_state;

use super::*;
use std::collections::HashSet;
use std::time::Duration;

use crate::commands::chat::render::{TurnProcessItem, TurnRecord};

#[test]
fn test_subagent_inspector_lines_formatting() {
    let entry = SubagentUiEntry {
        id: "sub_12345".to_string(),
        agent: "Explore".to_string(),
        title: "Inspect repository architecture".to_string(),
        status: "completed".to_string(),
        activity: "done".to_string(),
        elapsed_secs: 14,
        model: String::new(),
        turns: vec![TurnRecord {
            user_query: "Map the system architecture".to_string(),
            reasoning: Some("Inspecting source tree and entrypoints".to_string()),
            tools: Vec::new(),
            tool_items: vec![TurnProcessItem {
                tool_name: "read_file".to_string(),
                call_formatted: "read_file(Cargo.toml)".to_string(),
                result_formatted: "done".to_string(),
                diff_lines: Vec::new(),
                output: "package details".to_string(),
                output_dropped: 0,
                arguments: None,
                duration_secs: Some(0.2),
                is_error: false,
                diff_counts: None,
            }],
            duration: std::time::Duration::from_secs(14),
            reply: "The repository contains a modular CLI harness.".to_string(),
            command_output: false,
            stats: None,
        }],
        log_tail: Vec::new(),
    };

    let lines = build_subagent_inspector_lines(&entry, 80);
    let text = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
    // Main settled-turn renderer: user card carries the query verbatim,
    // the Process/thinking/tool cards and the markdown reply follow.
    assert!(text.contains("Map the system architecture"), "{text}");
    assert!(text.contains("Process"), "{text}");
    // Collapsed thinking shows its summary row, not the reasoning body.
    assert!(text.contains("Thought"), "{text}");
    assert!(text.contains("read_file(Cargo.toml)"), "{text}");
    assert!(
        text.contains("The repository contains a modular CLI harness."),
        "{text}"
    );
    assert!(!text.contains("Subagent [Explore]"), "{text}");
    assert!(!text.contains("◈ Thinking"), "{text}");
    assert!(!text.contains("Task Goal:"), "{text}");
}

#[test]
fn test_subagent_inspector_renders_live_worker_log_tail_and_worker_header() {
    let entry = SubagentUiEntry {
        id: "se999".to_string(),
        agent: "worker:shiina".to_string(),
        title: "Fix the failing tests".to_string(),
        status: "running".to_string(),
        activity: "terminal running".to_string(),
        elapsed_secs: 3,
        model: String::new(),
        turns: Vec::new(),
        log_tail: vec![
            "▶ Tool Call: terminal {\"command\":\"cargo test\"}".to_string(),
            "✔ Tool Result [terminal] (SUCCESS):".to_string(),
        ],
    };
    let lines = build_subagent_inspector_lines(&entry, 80);
    let text = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
    // Empty-turns fallback: goal as a user card + plain log tail.
    assert!(text.contains("Fix the failing tests"), "{text}");
    assert!(text.contains("▶ Tool Call: terminal"), "{text}");
    assert!(!text.contains("Task Goal:"), "{text}");
    // No trailing live-activity footer: the activity above (log tail here, the
    // transcript turns when present) is the only copy shown.
    assert!(!text.contains("Subagent is running"), "{text}");
    assert!(!text.contains("Live Activity"), "{text}");

    let (_prefix, header) = format_opencode_tool_header(
        "delegate_task",
        Some(&serde_json::json!({
            "worker": "shiina",
            "task_id": "se999",
            "tasks": [{ "goal": "Fix the failing tests" }]
        })),
        None,
    );
    assert_eq!(header, "Shiina Subagent — Fix the failing tests");
}

#[test]
fn a_running_subagent_is_only_a_footer_badge() {
    let st = test_dummy_tui_state();
    let snap = TuiLiveSnapshot {
        delegate_count: 2,
        ..Default::default()
    };

    let chrome = build_chrome_lines(&st, &snap, &[], 80);
    let chrome_text = chrome.iter().map(line_text).collect::<Vec<_>>().join("\n");
    // No Subagent row, no Ctrl+B hint in chrome
    assert!(
        !chrome_text.contains("Subagent"),
        "chrome must not contain Subagent row: {chrome_text}"
    );
    assert!(
        !chrome_text.contains("Ctrl+B"),
        "chrome must not contain Ctrl+B hint: {chrome_text}"
    );

    // Footer badge is still rendered by the composer
    let mut right_spans = Vec::new();
    if snap.delegate_count > 0 {
        let label = format!("● {} subagents · ", snap.delegate_count);
        right_spans.push(Span::styled(label, Style::default().fg(cyan_link())));
    }
    let rendered_label: String = right_spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(rendered_label, "● 2 subagents · ");
}

#[test]
fn detached_background_jobs_show_shell_hint_without_a_turn() {
    // A detached shell job outlives the turn that spawned it: with no turn
    // active and no foreground activity, the footer must still show
    // `↓ N shell ·` from the snapshot's background count.
    let mut st = test_dummy_tui_state();
    let snap = TuiLiveSnapshot {
        background_job_count: 2,
        ..Default::default()
    };
    assert!(!st.is_turn_active());

    let backend = ratatui::backend::TestBackend::new(80, 1);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            render_composer_hint_row(
                f,
                ratatui::layout::Rect::new(0, 0, 80, 1),
                &mut st,
                Some(&snap),
                &[],
                None,
                false,
            );
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let frame_text: String = (0..80u16).map(|x| buf[(x, 0)].symbol()).collect();
    assert!(
        frame_text.contains("↓ 2 shell"),
        "detached jobs must show the shell hint while idle: {frame_text}"
    );

    // The arrow pulses with the spinner tick while jobs run: a few ticks
    // later the glyph has moved on from ↓.
    st.spinner_tick = 8;
    terminal
        .draw(|f| {
            render_composer_hint_row(
                f,
                ratatui::layout::Rect::new(0, 0, 80, 1),
                &mut st,
                Some(&snap),
                &[],
                None,
                false,
            );
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let frame_text: String = (0..80u16).map(|x| buf[(x, 0)].symbol()).collect();
    assert!(
        frame_text.contains("→ 2 shell"),
        "running jobs must pulse the arrow by tick: {frame_text}"
    );
}

#[test]
fn compaction_is_not_chrome_above_the_composer() {
    let st = test_dummy_tui_state();
    let snap = TuiLiveSnapshot {
        compacting: Some((true, 1.2)),
        ..Default::default()
    };

    let chrome = build_chrome_lines(&st, &snap, &[], 80);
    let chrome_text = chrome.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        !chrome_text.contains("Compacting"),
        "compaction must not be a chrome row above the composer: {chrome_text}"
    );
}

#[test]
fn idle_turn_status_is_the_last_chrome_row() {
    // The rotating "Luna: …" phrase is pinned in the fixed chrome strip above
    // the composer (last row, adjacent to it) so output appended in the
    // transcript above it can never push it down the screen.
    let mut st = test_dummy_tui_state();
    st.remote_turn_active = true;
    let snap = TuiLiveSnapshot::default();

    let chrome = build_chrome_lines(&st, &snap, &[], 80);
    let text: Vec<String> = chrome.iter().map(line_text).collect();
    assert!(
        text.last().is_some_and(|l| l.contains("overthinking this")),
        "idle status must be the last chrome row (tick 0, bucket 0): {text:?}"
    );

    // While content streams or a tool runs, those render in the transcript
    // instead and the idle phrase makes way.
    let streaming = TuiLiveSnapshot {
        content: "partial reply".to_string(),
        ..Default::default()
    };
    let chrome = build_chrome_lines(&st, &streaming, &[], 80);
    let joined = chrome.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        !joined.contains("overthinking this"),
        "no idle status while streaming: {joined}"
    );

    let running = TuiLiveSnapshot {
        activity_call: Some("terminal(ls)".to_string()),
        ..Default::default()
    };
    let chrome = build_chrome_lines(&st, &running, &[], 80);
    let joined = chrome.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        !joined.contains("overthinking this"),
        "no idle status while a tool runs: {joined}"
    );

    // And with no turn active there is nothing to be idle about.
    let idle = test_dummy_tui_state();
    let chrome = build_chrome_lines(&idle, &snap, &[], 80);
    let joined = chrome.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        !joined.contains("overthinking this"),
        "no idle status without an active turn: {joined}"
    );
}

#[test]
fn a_running_fold_is_a_divider_in_the_conversation() {
    let mut st = test_dummy_tui_state();
    let snap = TuiLiveSnapshot {
        compacting: Some((false, 2.5)),
        ..Default::default()
    };
    let in_flight = Vec::new();
    let info = FooterInfo {
        provider: "openai",
        model: "gpt-4o",
        reasoning_effort: None,
        approval_level: harness_core::ApprovalLevel::Ask,
        bypass_armed: None,
        session_id: "s1",
        in_flight_tools: &in_flight,
        features: Default::default(),
    };

    let (notice_lines, active_lines, _hits) =
        build_active_and_notice_lines(&mut st, &snap, &info, 80, 76, false);
    let text: Vec<String> = notice_lines.iter().map(line_text).collect();
    let all_text = text.join("\n");
    assert!(
        text.iter().any(|line| {
            let t = line.trim();
            t.starts_with('─') && t.contains("⋮· Compaction") && t.ends_with('─')
        }),
        "the running fold divider must be in the conversation: {all_text}"
    );
    assert!(!all_text.contains('│'), "no bordered box: {all_text}");
    assert!(!all_text.contains('█'), "no sweep bar: {all_text}");
    assert!(!all_text.contains('░'), "no sweep bar: {all_text}");
    assert!(
        all_text.contains("Compaction in progress"),
        "got: {all_text}"
    );
    assert!(all_text.contains("automatic"), "got: {all_text}");
    assert!(all_text.contains("2.5s"), "got: {all_text}");
    assert!(
        active_lines.is_empty(),
        "a fold between turns must not pose as an active turn"
    );
}

#[test]
fn a_childs_activity_never_reaches_the_transcript() {
    let snap = TuiLiveSnapshot {
        content: "the answer being read".to_string(),
        delegate_count: 1,
        ..Default::default()
    };
    let mut out = Vec::new();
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
        &HashSet::new(),
        &HashSet::new(),
        LiveThinkingView::Tail,
        0,
        1.0,
        84,
        80,
        false,
        false, // scrolled_up
    );

    let text: Vec<String> = out.iter().map(line_text).collect();
    // Answer is drawn
    assert!(
        text.iter()
            .any(|line| line.contains("the answer being read")),
        "answer must be drawn: {text:?}"
    );
    // No delegate inline blocks
    assert!(
        !text.iter().any(|line| line.contains("▶ ")),
        "no delegate block rows: {text:?}"
    );
    // No Subagent chrome row
    assert!(
        !text.iter().any(|line| line.contains("Subagent")),
        "no Subagent row: {text:?}"
    );
}

#[test]
fn test_background_memory_saver_chrome_and_notices() {
    let st = test_dummy_tui_state();
    let snap = TuiLiveSnapshot {
        memory_distilling: Some(("claude-3-5-sonnet".to_string(), 1.4)),
        memory_notices: vec![
            (
                "memory".to_string(),
                "user.preference.theme".to_string(),
                Some("dark mode enabled".to_string()),
                "saved".to_string(),
            ),
            (
                "note".to_string(),
                "Architecture Decision".to_string(),
                None,
                "updated".to_string(),
            ),
        ],
        ..Default::default()
    };

    let chrome = build_chrome_lines(&st, &snap, &[], 80);
    let chrome_text = chrome.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(!chrome_text.contains("Distilling memory"));
    assert!(chrome_text.contains("🧠 memory user.preference.theme saved: dark mode enabled"));
    assert!(chrome_text.contains("📝 note Architecture Decision updated"));
}

#[test]
fn landing_status_lines_show_features_and_saver_mode() {
    let features = LandingFeaturesStatus {
        mcp: FeatureLandingItem {
            enabled: true,
            disabled_days_left: None,
        },
        skills: FeatureLandingItem {
            enabled: false,
            disabled_days_left: Some(3),
        },
        memory: FeatureLandingItem {
            enabled: false,
            disabled_days_left: None,
        },
        notes: FeatureLandingItem {
            enabled: true,
            disabled_days_left: None,
        },
        memory_mode: harness_core::MemoryMode::Background,
        pinned_skills: Vec::new(),
    };

    let wide = build_landing_status_lines(&features, 100);
    let wide_text: Vec<String> = wide.iter().map(|(l, _)| line_text(l)).collect();
    assert_eq!(wide_text.len(), 2);
    assert_eq!(
        wide_text[0],
        "● mcp on · ○ skills off (3d) · ○ memory off · ● notes on"
    );
    assert_eq!(wide_text[1], "saver: background saver");

    let narrow = build_landing_status_lines(&features, 48);
    assert_eq!(narrow.len(), 3);
}

#[test]
fn antigravity_footer_renders_account_and_circular_quota_windows() {
    assert_eq!(quota_circle_glyph(1.0), "●");
    assert_eq!(quota_circle_glyph(0.75), "◕");
    assert_eq!(quota_circle_glyph(0.50), "◑");
    assert_eq!(quota_circle_glyph(0.25), "◔");
    assert_eq!(quota_circle_glyph(0.05), "○");

    assert_eq!(quota_circle_color(0.8), green_ok());
    assert_eq!(quota_circle_color(0.4), yellow_warn());
    assert_eq!(quota_circle_color(0.1), red_err());

    let now = chrono::Utc::now();
    let reset_5h = (now + chrono::Duration::seconds(4 * 3600 + 30 * 60 + 30))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let reset_weekly = (now + chrono::Duration::seconds(167 * 3600 + 30))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let ui = crate::commands::chat::ui::ChatUi::new(true);
    ui.set_status("claude-sonnet-4-6", 1000, 200_000);
    ui.set_account_name(Some("daryll@example.com".to_string()));
    ui.set_quota_lines(
        "claude-sonnet-4-6",
        vec![
            crate::commands::chat::status::QuotaLine {
                window: crate::commands::chat::status::QuotaWindow::FiveHour,
                remaining_fraction: 0.78,
                reset_time: Some(reset_5h),
            },
            crate::commands::chat::status::QuotaLine {
                window: crate::commands::chat::status::QuotaWindow::Weekly,
                remaining_fraction: 0.25,
                reset_time: Some(reset_weekly),
            },
        ],
    );

    let snap = ui.tui_snapshot(90);
    assert_eq!(snap.account_name.as_deref(), Some("daryll@example.com"));
    assert!(has_antigravity_footer(&snap));

    let line = build_antigravity_footer_line(&snap, accent_coral(), 80);
    let text = line_text(&line);
    assert!(text.contains("daryll@example.com"), "{text}");
    assert!(text.contains("◕ 5h 78% (4h 30m)"), "{text}");
    assert!(text.contains("◔ w 25% (6d 23h)"), "{text}");
}

#[test]
fn hint_row_replaces_ctrl_p_with_tokenharbor_ring_and_falls_back_without() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let usage = harness_providers::TokenHarborPoolUsage {
        provider: "tokenharbor".to_string(),
        accounts: vec![harness_providers::TokenHarborAllowance {
            credential_id: "c1".to_string(),
            label: "main".to_string(),
            used_pct: 83.0,
            exhausted: false,
            on_plan: false,
            plan_name: None,
            plan_used_pct: 0.0,
            plan_exhausted: false,
            activated: true,
            reset_at: None,
            models_enabled: true,
            models: vec![],
        }],
        distinct_keys: 7,
        exhausted_count: 4,
        available_count: 3,
        free_used_pct: 83.0,
        plan_used_pct: None,
        next_reset_at: None,
        incomplete: false,
        fetched_at: chrono::Utc::now().to_rfc3339(),
        error: None,
    };

    let render_row = |with_th: bool| -> String {
        let mut st = test_dummy_tui_state();
        let ui = crate::commands::chat::ui::ChatUi::new(true);
        ui.set_status("deepseek-v4-flash:free", 0, 128_000);
        if with_th {
            ui.set_tokenharbor_usage(Some(usage.clone()));
        }
        let snap = ui.tui_snapshot(120);
        let backend = TestBackend::new(120, 3);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                render_composer_hint_row(
                    f,
                    Rect::new(0, 0, 120, 1),
                    &mut st,
                    Some(&snap),
                    &[],
                    None,
                    false,
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..120).map(|x| buf[(x, 0)].symbol()).collect()
    };

    let with_text = render_row(true);
    assert!(with_text.contains("TH"), "{with_text}");
    assert!(with_text.contains('%'), "{with_text}");
    assert!(!with_text.contains("ctrl+p"), "{with_text}");

    let without_text = render_row(false);
    assert!(without_text.contains("ctrl+p"), "{without_text}");
}

#[test]
fn test_turn_footer_renders_additions_and_deletions() {
    let turn = TurnRecord {
        user_query: "apply patch".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![TurnProcessItem {
            tool_name: "patch".to_string(),
            call_formatted: "patch(path: \"src/main.rs\")".to_string(),
            result_formatted: "✔ applied".to_string(),
            diff_lines: vec![
                "\x1b[48;2;200;0;0m\x1b[38;2;255;255;255;1m  - old_code();\x1b[0m".to_string(),
                "\x1b[48;2;0;160;0m\x1b[38;2;255;255;255;1m  + new_code_1();\x1b[0m".to_string(),
                "\x1b[48;2;0;160;0m\x1b[38;2;255;255;255;1m  + new_code_2();\x1b[0m".to_string(),
            ],
            output: String::new(),
            output_dropped: 0,
            arguments: None,
            duration_secs: Some(1.2),
            is_error: false,
            diff_counts: None,
        }],
        duration: std::time::Duration::from_millis(2200),
        reply: "Patch applied successfully.".to_string(),
        command_output: false,
        stats: None,
    };
    let mut out = Vec::new();
    let mut hits = Vec::new();
    let empty_set: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    let empty_turns: std::collections::HashSet<usize> = std::collections::HashSet::new();
    render_single_settled_turn(
        &mut out,
        &mut hits,
        0,
        &turn,
        None,
        false,
        true,
        None,
        &empty_set,
        &empty_set,
        &empty_turns,
        &empty_turns,
        "Build",
        "gemini-3.8-flash",
        80,
        76,
    );
    let text: Vec<String> = out.iter().map(line_text).collect();
    let all_text = text.join("\n");
    assert!(all_text.contains("+2 -1"), "expected +2 -1 in {all_text}");

    // Turn with no diffs should NOT render +0 -0
    let no_diff_turn = TurnRecord {
        user_query: "hello".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: std::time::Duration::from_millis(1500),
        reply: "Hello.".to_string(),
        command_output: false,
        stats: None,
    };
    let mut out_empty = Vec::new();
    let mut hits_empty = Vec::new();
    render_single_settled_turn(
        &mut out_empty,
        &mut hits_empty,
        0,
        &no_diff_turn,
        None,
        false,
        true,
        None,
        &empty_set,
        &empty_set,
        &empty_turns,
        &empty_turns,
        "Build",
        "gemini-3.8-flash",
        80,
        76,
    );
    let empty_text = out_empty
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!empty_text.contains("+0"), "expected no +0 in {empty_text}");
    assert!(!empty_text.contains("-0"), "expected no -0 in {empty_text}");

    // Narrow-width regression: a full-stats turn at width 40 must fit, must
    // never show a lone `+a` without its `-d` (partial diff), and must never
    // end with an orphan ` · ` separator.
    let full_stats_turn = TurnRecord {
        user_query: "apply patch".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![TurnProcessItem {
            tool_name: "patch".to_string(),
            call_formatted: "patch(path: \"src/main.rs\")".to_string(),
            result_formatted: "✔ applied".to_string(),
            diff_lines: vec![
                "\x1b[48;2;200;0;0m\x1b[38;2;255;255;255;1m  - old_code();\x1b[0m".to_string(),
                "\x1b[48;2;0;160;0m\x1b[38;2;255;255;255;1m  + new_code_1();\x1b[0m".to_string(),
                "\x1b[48;2;0;160;0m\x1b[38;2;255;255;255;1m  + new_code_2();\x1b[0m".to_string(),
            ],
            output: String::new(),
            output_dropped: 0,
            arguments: None,
            duration_secs: Some(1.2),
            is_error: false,
            diff_counts: None,
        }],
        duration: std::time::Duration::from_millis(2200),
        reply: "Patch applied successfully.".to_string(),
        command_output: false,
        stats: Some(crate::commands::chat::render::TurnStats {
            started_at: None,
            finished_at: None,
            duration: std::time::Duration::from_millis(2200),
            prompt_tokens: Some(12_100),
            completion_tokens: Some(1_400),
            cached_tokens: None,
            rounds: Some(5),
            model_retries: 0,
            tool_count: 1,
            tool_time: std::time::Duration::from_millis(1200),
            cost_usd: None,
        }),
    };
    let mut out_narrow = Vec::new();
    let mut hits_narrow = Vec::new();
    render_single_settled_turn(
        &mut out_narrow,
        &mut hits_narrow,
        0,
        &full_stats_turn,
        None,
        false,
        true,
        None,
        &empty_set,
        &empty_set,
        &empty_turns,
        &empty_turns,
        "Build",
        "gemini-3.8-flash",
        40,
        36,
    );
    let narrow_lines: Vec<String> = out_narrow.iter().map(line_text).collect();
    for line in &narrow_lines {
        assert!(
            line.width() <= 40,
            "narrow footer line exceeds width 40 ({} cells): {line:?}",
            line.width()
        );
    }
    // The footer is the line carrying the mode/model prefix; find it rather
    // than assuming a fixed index in the rendered turn.
    let footer = narrow_lines
        .iter()
        .find(|line| line.trim_start().starts_with("Build"))
        .expect("narrow footer line");
    let has_add = footer.contains('+');
    let has_del = footer.contains('-');
    assert!(
        has_add == has_del,
        "partial diff in narrow footer (lone +a without -d or vice versa): {footer:?}"
    );
    let trimmed = footer.trim_end();
    assert!(
        !trimmed.ends_with('·'),
        "narrow footer ends with orphan separator: {footer:?}"
    );
}

#[test]
fn command_output_turn_bypasses_stats_footer() {
    let turn = TurnRecord {
        user_query: "/help".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: std::time::Duration::from_secs(2),
        reply: "help output".to_string(),
        command_output: true,
        stats: Some(crate::commands::chat::render::TurnStats {
            started_at: None,
            finished_at: None,
            duration: std::time::Duration::from_secs(2),
            prompt_tokens: Some(123),
            completion_tokens: Some(45),
            cached_tokens: None,
            rounds: Some(9),
            model_retries: 0,
            tool_count: 7,
            tool_time: std::time::Duration::from_secs(1),
            cost_usd: Some(1.25),
        }),
    };
    let empty_set = std::collections::HashSet::new();
    let empty_turns = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut hits = Vec::new();
    render_single_settled_turn(
        &mut out,
        &mut hits,
        0,
        &turn,
        None,
        false,
        true,
        None,
        &empty_set,
        &empty_set,
        &empty_turns,
        &empty_turns,
        "Build",
        "model",
        80,
        76,
    );
    let text = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(text.contains("help output"), "command output: {text}");
    assert!(
        !text.contains("123"),
        "slash output must hide prompt tokens: {text}"
    );
    assert!(
        !text.contains("$1.2500"),
        "slash output must hide cost: {text}"
    );
    assert!(
        !text.contains("9 rounds"),
        "slash output must hide rounds: {text}"
    );
}

#[test]
fn unreported_remote_tokens_read_as_interrupted_not_zero_tok() {
    // The remote settle wraps the wire `u32`s in `Some(..)` unconditionally,
    // where `0` is the unreported default. The TUI must treat `Some(0)` like
    // `None` — mark the turn interrupted and show no fake `0 tok`/`↑0`/`↓0` —
    // matching the classic footer's suppression.
    let turn = TurnRecord {
        user_query: "remote ask".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: std::time::Duration::from_secs(2),
        reply: "remote answer".to_string(),
        command_output: false,
        stats: Some(crate::commands::chat::render::TurnStats {
            started_at: None,
            finished_at: None,
            duration: std::time::Duration::from_secs(2),
            prompt_tokens: Some(0),
            completion_tokens: Some(0),
            cached_tokens: None,
            rounds: None,
            model_retries: 0,
            tool_count: 0,
            tool_time: std::time::Duration::ZERO,
            cost_usd: None,
        }),
    };
    let empty_set = std::collections::HashSet::new();
    let empty_turns = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut hits = Vec::new();
    render_single_settled_turn(
        &mut out,
        &mut hits,
        0,
        &turn,
        None,
        false,
        true,
        None,
        &empty_set,
        &empty_set,
        &empty_turns,
        &empty_turns,
        "Build",
        "model",
        80,
        76,
    );
    let text = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        text.contains("· interrupted"),
        "unreported tokens mark interrupted: {text}"
    );
    assert!(!text.contains("0 tok"), "no fake zero-token total: {text}");
    assert!(
        !text.contains('↑') && !text.contains('↓'),
        "no fake zero-token splits: {text}"
    );
}

#[test]
fn resumed_meta_footer_shows_no_fake_stats() {
    // Resume/switch loads build `TurnMeta { output_tokens: None, stats: None }`
    // per replayed turn (sessions.rs, mod.rs init). The settled footer keeps
    // only the `Mode · Model` provenance line plus any real diff counts —
    // no duration, tok/s, or interrupted marker is invented for history.
    let turn = TurnRecord {
        user_query: "resumed ask".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: std::time::Duration::ZERO,
        reply: "resumed answer".to_string(),
        command_output: false,
        stats: None,
    };
    let meta = TurnMeta {
        mode: "Build".to_string(),
        model: "model".to_string(),
        output_tokens: None,
        stats: None,
    };
    let empty_set = std::collections::HashSet::new();
    let empty_turns = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut hits = Vec::new();
    render_single_settled_turn(
        &mut out,
        &mut hits,
        0,
        &turn,
        Some(&meta),
        false,
        true,
        None,
        &empty_set,
        &empty_set,
        &empty_turns,
        &empty_turns,
        "Build",
        "model",
        80,
        76,
    );
    let text = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(text.contains("resumed answer"), "reply renders: {text}");
    for fake in ["0.0s", " tok", "tok/s", "interrupted", "+0", "-0"] {
        assert!(
            !text.contains(fake),
            "no invented footer fragment {fake:?}: {text}"
        );
    }
}

#[test]
fn test_total_code_changes_across_sessions() {
    let mut st = test_dummy_tui_state();
    st.turns.push(TurnRecord {
        user_query: "turn 1".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![TurnProcessItem {
            tool_name: "patch".to_string(),
            call_formatted: "patch()".to_string(),
            result_formatted: "".to_string(),
            diff_lines: vec![
                "  + line a".to_string(),
                "  + line b".to_string(),
                "  - line c".to_string(),
            ],
            output: String::new(),
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }],
        duration: std::time::Duration::ZERO,
        reply: "".to_string(),
        command_output: false,
        stats: None,
    });

    let in_flight = vec![TurnProcessItem {
        tool_name: "write_file".to_string(),
        call_formatted: "write_file()".to_string(),
        result_formatted: "".to_string(),
        diff_lines: vec!["  + line d".to_string()],
        output: String::new(),
        output_dropped: 0,
        arguments: None,
        duration_secs: None,
        is_error: false,
        diff_counts: None,
    }];

    let (added, deleted) = st.total_code_changes(Some(&in_flight));
    assert_eq!(added, 3);
    assert_eq!(deleted, 1);

    // Test animation lifecycle
    st.update_diff_counter(Some(&in_flight));
    assert!(st.is_diff_animating());
    assert_eq!(st.diff_anim_target_added, 3);
    assert_eq!(st.diff_anim_target_deleted, 1);

    let (disp_a, disp_d, anim) = st.current_animated_diff();
    assert!(anim);
    assert!(disp_a <= 3);
    assert!(disp_d <= 1);

    // The roll starts on the previous count and climbs to the new one.
    let (added_label, deleted_label) = st.animated_diff_labels();
    assert_eq!(added_label.as_deref(), Some("0"));
    assert_eq!(deleted_label.as_deref(), Some("0"));

    // Once the roll window has passed the labels settle on the real totals.
    st.diff_anim_start = Some(std::time::Instant::now() - std::time::Duration::from_millis(800));
    assert!(!st.is_diff_animating());
    let (added_label, deleted_label) = st.animated_diff_labels();
    assert_eq!(added_label.as_deref(), Some("3"));
    assert_eq!(deleted_label.as_deref(), Some("1"));
}

#[test]
fn read_only_turns_never_animate_the_diff_counter() {
    let mut st = test_dummy_tui_state();
    st.turns.push(TurnRecord {
        user_query: "read a file".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![TurnProcessItem {
            tool_name: "read_file".to_string(),
            call_formatted: "read_file(path: \"src/lib.rs\")".to_string(),
            result_formatted: "✔ read".to_string(),
            diff_lines: Vec::new(),
            output: "+ not a diff\n- still not a diff".to_string(),
            output_dropped: 0,
            arguments: Some(serde_json::json!({ "path": "src/lib.rs" })),
            duration_secs: Some(0.3),
            is_error: false,
            diff_counts: None,
        }],
        duration: std::time::Duration::ZERO,
        reply: String::new(),
        command_output: false,
        stats: None,
    });

    st.update_diff_counter(None);
    assert!(!st.is_diff_animating(), "a read-only turn must not roll");
    assert_eq!(st.animated_diff_labels(), (None, None));
}

#[test]
fn a_removed_counter_side_stays_hidden() {
    let mut st = test_dummy_tui_state();
    st.diff_anim_target_added = 5;
    st.diff_anim_target_deleted = 0;
    st.diff_anim_from_added = 5;
    st.diff_anim_from_deleted = 0;

    let (added, deleted) = st.animated_diff_labels();
    assert_eq!(added.as_deref(), Some("5"));
    assert_eq!(deleted, None, "zero deletions must not render -0");
}

#[test]
fn diff_counter_never_resets_down_to_low_value() {
    let mut st = test_dummy_tui_state();
    let in_flight = vec![TurnProcessItem {
        tool_name: "patch".to_string(),
        call_formatted: "patch(...)".to_string(),
        result_formatted: "✔".to_string(),
        diff_lines: vec![
            "  + line a".to_string(),
            "  + line b".to_string(),
            "  - line c".to_string(),
        ],
        output: String::new(),
        output_dropped: 0,
        arguments: None,
        duration_secs: None,
        is_error: false,
        diff_counts: None,
    }];

    st.update_diff_counter(Some(&in_flight));
    assert_eq!(st.diff_anim_target_added, 2);
    assert_eq!(st.diff_anim_target_deleted, 1);

    // Simulate in-flight tool being taken (empty in-flight during await before turns.extend)
    st.update_diff_counter(None);
    assert_eq!(
        st.diff_anim_target_added, 2,
        "counter must not reset to 0 during transition"
    );
    assert_eq!(
        st.diff_anim_target_deleted, 1,
        "counter must not reset to 0 during transition"
    );

    // Simulate turn appended
    st.turns.push(TurnRecord {
        user_query: "query".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: in_flight,
        duration: std::time::Duration::ZERO,
        reply: "done".to_string(),
        command_output: false,
        stats: None,
    });
    st.update_diff_counter(None);
    assert_eq!(st.diff_anim_target_added, 2);
    assert_eq!(st.diff_anim_target_deleted, 1);

    // Simulate compaction where turns are cleared but preserved in compacted counters
    st.turns.clear();
    st.compacted_added = 2;
    st.compacted_deleted = 1;
    st.update_diff_counter(None);
    assert_eq!(
        st.diff_anim_target_added, 2,
        "compacted counters preserve diff"
    );
    assert_eq!(
        st.diff_anim_target_deleted, 1,
        "compacted counters preserve diff"
    );
}

#[test]
fn diff_counter_is_session_only_and_ignores_context_signs() {
    use crate::commands::chat::render::count_diff_lines;

    // Context lines indented 4 spaces whose code starts with + or - must not be counted.
    let lines = vec![
        "    - unchanged markdown bullet".to_string(),
        "    + unchanged expression".to_string(),
        "  + real addition".to_string(),
        "  - real deletion".to_string(),
    ];
    assert_eq!(count_diff_lines(&lines), (1, 1));

    let mut st = test_dummy_tui_state();
    st.turns.push(TurnRecord {
        user_query: "active".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![TurnProcessItem {
            tool_name: "patch".to_string(),
            call_formatted: "patch(...)".to_string(),
            result_formatted: "✔".to_string(),
            diff_lines: vec!["  + active add".to_string()],
            output: String::new(),
            output_dropped: 0,
            arguments: None,
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }],
        duration: Duration::ZERO,
        reply: String::new(),
        command_output: false,
        stats: None,
    });
    st.update_diff_counter(None);
    assert_eq!(st.diff_anim_target_added, 1);

    // Switching/clearing to an empty session resets the high-watermark diff counter cleanly.
    st.turns.clear();
    st.reset_diff_counter();
    assert_eq!(st.total_code_changes(None), (0, 0));
    assert_eq!(st.diff_anim_target_added, 0);
    assert_eq!(st.diff_anim_target_deleted, 0);
}

#[test]
fn settled_turn_registers_copy_hit_target_on_code_block_header() {
    let turn = TurnRecord {
        user_query: "show me rust".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: Duration::from_millis(500),
        reply: "Here is a snippet:\n\n```rust\nlet x = 42;\nprintln!(\"{x}\");\n```\n".to_string(),
        command_output: false,
        stats: None,
    };
    let mut out = Vec::new();
    let mut hits = Vec::new();
    let empty_set: HashSet<(usize, usize)> = HashSet::new();
    let empty_turns: HashSet<usize> = HashSet::new();
    render_single_settled_turn(
        &mut out,
        &mut hits,
        0,
        &turn,
        None,
        false,
        true,
        None,
        &empty_set,
        &empty_set,
        &empty_turns,
        &empty_turns,
        "Build",
        "gpt-4o",
        80,
        76,
    );

    let copy_hit = hits.iter().find_map(|(row, target)| match target {
        TranscriptClickTarget::CopyCodeBlock(code) => Some((*row, code.as_str())),
        _ => None,
    });
    let (row, code) = copy_hit.expect("expected CopyCodeBlock hit target");
    assert_eq!(code, "let x = 42;\nprintln!(\"{x}\");\n");
    let header_row = line_text(&out[row]);
    assert!(
        header_row.contains("rust") && header_row.contains("copy"),
        "hit target row should be the code block header: {header_row:?}"
    );
}

fn make_bg_slot(
    _st: &TuiState,
    session_id: &str,
    pending_modals: std::collections::VecDeque<crate::commands::chat::tui::state::PendingModal>,
    has_unread_done: bool,
) -> crate::commands::chat::tui::state::BackgroundSession {
    use std::collections::{HashSet, VecDeque};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    crate::commands::chat::tui::state::BackgroundSession {
        session_id: session_id.to_string(),
        ui: Arc::new(crate::commands::chat::ui::ChatUi::new(false)),
        in_flight_tools: Arc::new(Mutex::new(Vec::new())),
        compacting: Arc::new(AtomicBool::new(false)),
        provider: "openai".to_string(),
        model: "gpt-4o".to_string(),
        reasoning_effort: None,
        mode: Default::default(),
        approval_level: harness_core::ApprovalLevel::Ask,
        turns: Vec::new(),
        turn_meta: Vec::new(),
        settled_cache: Default::default(),
        expanded_thinking: HashSet::new(),
        expanded_tools: HashSet::new(),
        expanded_turns: HashSet::new(),
        collapsed_turns: HashSet::new(),
        expanded_live_thinking: HashSet::new(),
        expanded_live_tools: HashSet::new(),
        live_thinking_view: Default::default(),
        scroll_from_bottom: 0,
        scroll_anchor_top: None,
        queue: VecDeque::new(),
        deferred_commands: VecDeque::new(),
        decision_gate: None,
        remote_turn_active: false,
        settle_replay: None,
        active_goal: None,
        active_work: None,
        work_wake_at: None,
        current_query: String::new(),
        turn_start: std::time::Instant::now(),
        idle_pass: crate::commands::chat::helpers::IdleMemoryPass::new(0),
        pending_images: Arc::new(Mutex::new(Vec::new())),
        pending_job_turn: None,
        pending_delegate_turn: None,
        last_watchdog_sweep: None,
        watchdog_known_jobs: std::collections::HashSet::new(),
        watchdog_known_subs: std::collections::HashSet::new(),
        memory_project_filter: None,
        feature_toggles: (true, true, true, true),
        compacted_added: 0,
        compacted_deleted: 0,
        session_max_added: 0,
        session_max_deleted: 0,
        pending_modals,
        has_unread_done,
        active_orchestrator: None,
        phase: crate::commands::chat::tui::actions::orchestrator::Phase::Planner,
        handoff_streak: 0,
        session_lock: None,
    }
}

#[test]
fn tab_bar_colors_background_pending_popup_yellow_done_green_and_inactive_plain() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::collections::VecDeque;

    let mut st = test_dummy_tui_state();
    st.tabs = vec![
        crate::commands::chat::tui::state::SessionTab {
            id: "s_active".to_string(),
            title: "active".to_string(),
        },
        crate::commands::chat::tui::state::SessionTab {
            id: "s_ask".to_string(),
            title: "needs-ok".to_string(),
        },
        crate::commands::chat::tui::state::SessionTab {
            id: "s_done".to_string(),
            title: "finished".to_string(),
        },
        crate::commands::chat::tui::state::SessionTab {
            id: "s_idle".to_string(),
            title: "idle".to_string(),
        },
    ];

    let (tx, _rx) = tokio::sync::oneshot::channel();
    let mut ask_queue = VecDeque::new();
    ask_queue.push_back(crate::commands::chat::tui::state::PendingModal::Approval {
        request_id: "test-req".to_string(),
        req: harness_core::ApprovalRequest::default(),
        resp_tx: tx,
    });
    st.background_sessions.insert(
        "s_ask".to_string(),
        make_bg_slot(&st, "s_ask", ask_queue, false),
    );
    st.background_sessions.insert(
        "s_done".to_string(),
        make_bg_slot(&st, "s_done", VecDeque::new(), true),
    );
    st.background_sessions.insert(
        "s_idle".to_string(),
        make_bg_slot(&st, "s_idle", VecDeque::new(), false),
    );

    let backend = TestBackend::new(100, 3);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            let area = Rect::new(0, 0, 100, 1);
            render_tab_bar(f, area, &mut st, "s_active");
        })
        .unwrap();

    let buf = terminal.backend().buffer();
    let row_str: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
    assert!(row_str.contains("needs-ok"), "tab bar: {row_str}");
    assert!(row_str.contains("finished"), "tab bar: {row_str}");
    assert!(row_str.contains("idle"), "tab bar: {row_str}");

    let find_col = |needle: &str| -> u16 {
        let byte_idx = row_str.find(needle).expect("tab present");
        row_str[..byte_idx].chars().count() as u16
    };
    let ask_x = find_col("needs-ok");
    let done_x = find_col("finished");
    let idle_x = find_col("idle");

    // Yellow indicator dot + yellow label for `needs-ok`.
    assert_eq!(buf[(ask_x - 2, 0)].symbol(), "●");
    assert_eq!(buf[(ask_x - 2, 0)].fg, yellow_warn());
    assert_eq!(buf[(ask_x, 0)].fg, yellow_warn());

    // Green dot for `finished`.
    assert_eq!(buf[(done_x - 2, 0)].symbol(), "●");
    assert_eq!(buf[(done_x - 2, 0)].fg, green_ok());

    // Inactive `idle` has no dot or spinner before its label.
    assert_eq!(buf[(idle_x - 1, 0)].symbol(), " ");
    assert_ne!(buf[(idle_x - 2, 0)].symbol(), "●");
}

#[test]
fn promote_pending_modal_skips_closed_and_waits_while_modal_open() {
    let mut st = test_dummy_tui_state();
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
    drop(closed_rx);
    let (open_tx, _open_rx) = tokio::sync::oneshot::channel();

    st.pending_modals
        .push_back(crate::commands::chat::tui::state::PendingModal::Sudo {
            request_id: "test-req".to_string(),
            prompt: "ls".to_string(),
            resp_tx: closed_tx,
        });
    st.pending_modals
        .push_back(crate::commands::chat::tui::state::PendingModal::Approval {
            request_id: "test-req".to_string(),
            req: harness_core::ApprovalRequest::default(),
            resp_tx: open_tx,
        });

    assert!(st.promote_pending_modal());
    assert!(matches!(st.modal, ActiveModal::Approval { .. }));
    assert!(st.pending_modals.is_empty());
}

#[test]
fn orchestrator_editor_renders_main_subagents_and_effort_slider() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut st = test_dummy_tui_state();
    st.modal = ActiveModal::OrchestratorEditor {
        name: "coder".to_string(),
        draft: harness_core::OrchestratorConfig {
            orchestrator: harness_core::OrchestratorModelSpec {
                provider: "openai".to_string(),
                model: "gpt-4o".to_string(),
                thinking: Some(harness_core::ReasoningEffort::Medium),
            },
            subagents: vec![harness_core::OrchestratorModelSpec {
                provider: "anthropic".to_string(),
                model: "claude-sonnet-4".to_string(),
                thinking: Some(harness_core::ReasoningEffort::Low),
            }],
        },
        selected: 0,
        return_to_list: false,
    };

    let backend = TestBackend::new(90, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    let in_flight = Vec::new();
    let info = FooterInfo {
        provider: "openai",
        model: "gpt-4o",
        reasoning_effort: None,

        approval_level: harness_core::ApprovalLevel::Ask,
        bypass_armed: None,
        session_id: "s1",
        in_flight_tools: &in_flight,
        features: Default::default(),
    };
    let snap = TuiLiveSnapshot::default();
    terminal
        .draw(|f| {
            draw(f, &mut st, &snap, &info);
        })
        .unwrap();

    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..28 {
        for x in 0..90 {
            text.push_str(buf[(x, y)].symbol());
        }
        text.push('\n');
    }
    assert!(text.contains("Orchestrator · coder"), "header: {text}");
    assert!(text.contains("Main: "), "main row: {text}");
    assert!(text.contains("Subagent #1"), "subagent row: {text}");
    assert!(text.contains("+ Add subagent"), "add row: {text}");
    assert!(
        text.contains("off") && text.contains("medium") && text.contains("xhigh"),
        "effort slider: {text}"
    );
    assert!(text.contains("[ Save Orchestrator ]"), "save row: {text}");
}

#[test]
fn orchestrator_editor_shows_how_often_each_row_has_run() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut st = test_dummy_tui_state();
    st.modal = ActiveModal::OrchestratorEditor {
        name: "coder".to_string(),
        draft: harness_core::OrchestratorConfig {
            orchestrator: harness_core::OrchestratorModelSpec {
                provider: "openai".to_string(),
                model: "gpt-4o".to_string(),
                thinking: Some(harness_core::ReasoningEffort::Xhigh),
            },
            subagents: vec![harness_core::OrchestratorModelSpec {
                provider: "anthropic".to_string(),
                model: "claude-sonnet-4".to_string(),
                thinking: Some(harness_core::ReasoningEffort::High),
            }],
        },
        selected: 0,
        return_to_list: false,
    };
    st.model_runs
        .chat
        .insert(("openai".to_string(), "gpt-4o".to_string()), 240);
    st.model_runs
        .delegate
        .insert(("anthropic".to_string(), "claude-sonnet-4".to_string()), 3);

    let backend = TestBackend::new(90, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    let in_flight = Vec::new();
    let info = FooterInfo {
        provider: "openai",
        model: "gpt-4o",
        reasoning_effort: None,

        approval_level: harness_core::ApprovalLevel::Ask,
        bypass_armed: None,
        session_id: "s1",
        in_flight_tools: &in_flight,
        features: Default::default(),
    };
    let snap = TuiLiveSnapshot::default();
    terminal
        .draw(|f| {
            draw(f, &mut st, &snap, &info);
        })
        .unwrap();

    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..28 {
        for x in 0..90 {
            text.push_str(buf[(x, y)].symbol());
        }
        text.push('\n');
    }
    assert!(text.contains("240 turns"), "main row count: {text}");
    assert!(text.contains("3 runs"), "subagent row count: {text}");
}

#[tokio::test]
async fn build_provider_items_filters_unconfigured_catalog_overrides_and_sorts_by_usage() {
    use harness_core::config::ProviderOverride;
    use harness_core::usage::{PriceTable, UsageLedger, UsageRecord};
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let cred_path = tmp.path().join("creds.json");
    let creds = harness_providers::CredentialManager::new(Some(cred_path)).unwrap();
    creds
        .add_credential("openai", "k1", "sk-1", false)
        .await
        .unwrap();
    creds
        .add_credential("anthropic", "k2", "sk-2", false)
        .await
        .unwrap();

    // Simulate config.yaml containing unconfigured catalog entries (like `gemini` with empty
    // override) plus a genuine custom provider with a base_url.
    let mut cfg_providers = BTreeMap::new();
    cfg_providers.insert("gemini".to_string(), ProviderOverride::default());
    cfg_providers.insert(
        "my-local".to_string(),
        ProviderOverride {
            base_url: Some("http://localhost:1234/v1".to_string()),
            ..Default::default()
        },
    );

    let usage_db = tmp.path().join("usage.db");
    let ledger = UsageLedger::open(Some(usage_db.clone())).unwrap();
    let prices = PriceTable::default();
    let tok = harness_core::TokenUsage::default();
    for _ in 0..3 {
        ledger
            .record(&UsageRecord::for_turn(
                "anthropic",
                "claude-sonnet-4",
                &tok,
                100,
                &prices,
            ))
            .await
            .unwrap();
    }
    ledger
        .record(&UsageRecord::for_turn(
            "openai", "gpt-4o", &tok, 100, &prices,
        ))
        .await
        .unwrap();

    let items = crate::commands::chat::tui::actions::pickers::build_provider_items_with_usage(
        creds,
        Some(&cfg_providers),
        "openai",
        Some(&usage_db),
    )
    .await;

    let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    assert!(
        !ids.contains(&"gemini"),
        "unconfigured catalog override must not appear: {ids:?}"
    );
    assert!(
        ids.contains(&"my-local"),
        "custom provider with base_url must appear: {ids:?}"
    );
    let anth_pos = ids.iter().position(|&id| id == "anthropic").unwrap();
    let openai_pos = ids.iter().position(|&id| id == "openai").unwrap();
    assert!(
        anth_pos < openai_pos,
        "most-used provider (anthropic=3) must sort above openai=1: {ids:?}"
    );
}

#[test]
fn slash_popup_follows_composer_width_and_aligns_descriptions() {
    use crate::commands::chat::commands::CommandEntry;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut st = test_dummy_tui_state();
    st.slash_popup.matches = vec![
        CommandEntry {
            name: "/model".into(),
            details: "Switch provider and model".into(),
        },
        CommandEntry {
            name: "/default_model".into(),
            details: "Choose the default provider".into(),
        },
    ];
    let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
    let screen = Rect {
        x: 0,
        y: 0,
        width: 120,
        height: 20,
    };
    let composer_rect = Rect {
        x: 0,
        y: 17,
        width: 120,
        height: 3,
    };

    terminal
        .draw(|frame| render_slash_popup(frame, screen, composer_rect, &st))
        .unwrap();

    let buffer = terminal.backend().buffer();
    let row = |y: u16| -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    };

    // Two entries plus borders, drawn directly above the composer.
    let top = 13;
    assert_eq!(row(top).chars().next(), Some('┌'));
    assert_eq!(row(top).chars().last(), Some('┐'));

    // The description column is shared, so both lines start at the same cell.
    let first = row(top + 1);
    let second = row(top + 2);
    let first_desc = first.find("Switch provider").expect("first description");
    let second_desc = second
        .find("Choose the default")
        .expect("second description");
    assert_eq!(
        first_desc, second_desc,
        "descriptions must align:\n{first}\n{second}"
    );
}

#[test]
fn composer_card_footer_renders_orchestrator_badge_when_active() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut st = test_dummy_tui_state();
    st.active_orchestrator = Some("try".to_string());

    let backend = TestBackend::new(100, 6);
    let mut terminal = Terminal::new(backend).unwrap();
    let area = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 6,
    };

    let in_flight = Vec::new();
    let info = FooterInfo {
        session_id: "s123",
        provider: "nvidia",
        model: "nemotron-3-ultra-550b-a55b",
        reasoning_effort: Some(harness_core::ReasoningEffort::Xhigh),

        approval_level: harness_core::ApprovalLevel::Ask,
        bypass_armed: None,
        in_flight_tools: &in_flight,
        features: Default::default(),
    };
    let snap = TuiLiveSnapshot::default();
    let input = crate::commands::chat::tui::render::composer::wrap_composer_lines("", 0, 90);

    terminal
        .draw(|frame| {
            crate::commands::chat::tui::render::composer::render_composer_card(
                frame, area, &mut st, &info, &snap, &input, false,
            );
        })
        .unwrap();

    let buffer = terminal.backend().buffer();
    let footer: String = (0..buffer.area.width)
        .map(|x| buffer[(x, area.height - 1)].symbol())
        .collect();

    assert!(
        footer.contains("Orchestrator: try"),
        "footer should show active orchestrator name, got:\n{footer}"
    );
    assert!(
        !footer.contains("Nvidia"),
        "footer should not show bare provider when orchestrator is active, got:\n{footer}"
    );
}

#[test]
fn composer_card_footer_renders_the_approval_level_token() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    for level in [
        harness_core::ApprovalLevel::Ask,
        harness_core::ApprovalLevel::Auto,
        harness_core::ApprovalLevel::Yolo,
    ] {
        let mut st = test_dummy_tui_state();
        let backend = TestBackend::new(100, 6);
        let mut terminal = Terminal::new(backend).unwrap();
        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 6,
        };
        let in_flight = Vec::new();
        let info = FooterInfo {
            session_id: "s123",
            provider: "openai",
            model: "gpt-4o",
            reasoning_effort: Some(harness_core::ReasoningEffort::High),
            approval_level: level,
            bypass_armed: None,
            in_flight_tools: &in_flight,
            features: Default::default(),
        };
        let snap = TuiLiveSnapshot::default();
        let input = crate::commands::chat::tui::render::composer::wrap_composer_lines("", 0, 90);
        terminal
            .draw(|frame| {
                crate::commands::chat::tui::render::composer::render_composer_card(
                    frame, area, &mut st, &info, &snap, &input, false,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let footer: String = (0..buffer.area.width)
            .map(|x| buffer[(x, area.height - 1)].symbol())
            .collect();
        assert!(
            footer.contains(&format!("· {}", level.label())),
            "footer should show approval level {level}, got:\n{footer}"
        );
    }
}

#[test]
fn composer_card_footer_shows_bypass_badge_only_for_opencode_free_state() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    for (bypass_armed, expected) in [
        (
            Some(BypassIndicator {
                armed: true,
                resets: 3,
                stage: 2,
            }),
            Some("bypass ON · 3 resets"),
        ),
        (
            Some(BypassIndicator {
                armed: false,
                resets: 1,
                stage: 0,
            }),
            Some("bypass OFF · 1 reset"),
        ),
        (None, None),
    ] {
        let mut st = test_dummy_tui_state();
        let backend = TestBackend::new(100, 6);
        let mut terminal = Terminal::new(backend).unwrap();
        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 6,
        };
        let in_flight = Vec::new();
        let info = FooterInfo {
            session_id: "s123",
            provider: "opencode-free",
            model: "big-pickle",
            reasoning_effort: None,
            approval_level: harness_core::ApprovalLevel::Ask,
            bypass_armed,
            in_flight_tools: &in_flight,
            features: Default::default(),
        };
        let snap = TuiLiveSnapshot::default();
        let input = crate::commands::chat::tui::render::composer::wrap_composer_lines("", 0, 90);
        terminal
            .draw(|frame| {
                crate::commands::chat::tui::render::composer::render_composer_card(
                    frame, area, &mut st, &info, &snap, &input, false,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let footer: String = (0..buffer.area.width)
            .map(|x| buffer[(x, area.height - 1)].symbol())
            .collect();
        match expected {
            Some(label) => assert!(
                footer.contains(&format!("· {label}")),
                "footer should show {label}, got:\n{footer}"
            ),
            None => assert!(
                !footer.contains("bypass"),
                "footer must hide bypass badge when state is None, got:\n{footer}"
            ),
        }
    }
}

#[test]
fn orchestrator_active_strips_active_tag_from_underlying_providers() {
    let mut items = vec![
        crate::commands::chat::tui::state::ProviderPickerItem {
            id: "nvidia".to_string(),
            display_name: "NVIDIA NIM".to_string(),
            tag: "nvidia · active · configured".to_string(),
            is_current: true,
        },
        crate::commands::chat::tui::state::ProviderPickerItem {
            id: "opencode".to_string(),
            display_name: "OpenCode".to_string(),
            tag: "configured".to_string(),
            is_current: false,
        },
    ];

    let orch_active = true;
    if orch_active {
        for item in &mut items {
            item.is_current = false;
            let tags: Vec<&str> = item.tag.split(" · ").filter(|t| *t != "active").collect();
            item.tag = tags.join(" · ");
        }
    }

    assert!(!items[0].is_current);
    assert_eq!(items[0].tag, "nvidia · configured");
    assert!(!items[1].is_current);
    assert_eq!(items[1].tag, "configured");
}

#[test]
fn multiline_cd_command_shows_subsequent_lines_without_hiding() {
    let item = TurnProcessItem {
        tool_name: "terminal".to_string(),
        call_formatted: "cd /home/janelle/Documents/GitHub/rust-agent-harness".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: String::new(),
        output_dropped: 0,
        arguments: Some(serde_json::json!({
            "command": "cd /home/janelle/Documents/GitHub/rust-agent-harness\ncargo test -p harness-cli"
        })),
        duration_secs: Some(0.4),
        is_error: false,
        diff_counts: None,
    };

    let mut out = Vec::new();
    let mut hits = Vec::new();
    push_completed_tool_card(
        &mut out,
        &mut hits,
        &item,
        false,
        TranscriptClickTarget::ToggleTurnTools(0, 0),
        None,
        80,
        76,
        None,
    );
    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("$ cd Documents/GitHub/rust-agent-harness"),
        "expected shortened cd line, got:\n{joined}"
    );
    assert!(
        joined.contains("cargo test -p harness-cli"),
        "expected second command line to remain visible, got:\n{joined}"
    );
    assert!(
        !joined.contains("more line"),
        "2-line command should not be truncated, got:\n{joined}"
    );
}

#[test]
fn command_header_truncates_after_three_blocks_and_expands_on_click() {
    let item = TurnProcessItem {
        tool_name: "terminal".to_string(),
        call_formatted: "cd /home/janelle/Documents/GitHub/rust-agent-harness".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: String::new(),
        output_dropped: 0,
        arguments: Some(serde_json::json!({
            "command": "cd /home/janelle/Documents/GitHub/rust-agent-harness\ncargo fmt --check\ncargo clippy --all-targets\ncargo test -p harness-cli\ngit status"
        })),
        duration_secs: Some(1.2),
        is_error: false,
        diff_counts: None,
    };

    // Collapsed: first 3 command lines + clickable truncation indicator.
    let mut out_closed = Vec::new();
    let mut hits_closed = Vec::new();
    push_completed_tool_card(
        &mut out_closed,
        &mut hits_closed,
        &item,
        false,
        TranscriptClickTarget::ToggleTurnTools(0, 0),
        None,
        80,
        76,
        None,
    );
    let joined_closed = out_closed
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined_closed.contains("$ cd Documents/GitHub/rust-agent-harness"));
    assert!(joined_closed.contains("cargo fmt --check"));
    assert!(joined_closed.contains("cargo clippy --all-targets"));
    assert!(
        !joined_closed.contains("cargo test -p harness-cli"),
        "4th command line should be hidden when collapsed, got:\n{joined_closed}"
    );
    assert!(
        joined_closed.contains("… (2 more lines)"),
        "expected truncation indicator, got:\n{joined_closed}"
    );
    let indicator_row = out_closed
        .iter()
        .position(|l| line_text(l).contains("… (2 more lines)"))
        .expect("truncation indicator row");
    assert!(
        hits_closed.iter().any(|(row, t)| {
            *row == indicator_row && matches!(t, TranscriptClickTarget::ToggleTurnTools(0, 0))
        }),
        "truncation indicator row should be clickable to expand"
    );

    // Expanded: all 5 command lines visible, no truncation indicator.
    let mut out_open = Vec::new();
    let mut hits_open = Vec::new();
    push_completed_tool_card(
        &mut out_open,
        &mut hits_open,
        &item,
        true,
        TranscriptClickTarget::ToggleTurnTools(0, 0),
        None,
        80,
        76,
        None,
    );
    let joined_open = out_open
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined_open.contains("cargo test -p harness-cli"));
    assert!(joined_open.contains("git status"));
    assert!(!joined_open.contains("more lines"));
}

#[test]
fn running_command_header_truncates_and_expands_on_click() {
    // The still-running card truncates its `$` header exactly like a completed one,
    // but clicking it must expand: the indicator row (and the header rows) carry a
    // ToggleLiveToolStep target for the running step. Regression: the running card
    // registered no hit targets at all, so clicks on it did nothing.
    let command = "cd /tmp/work\ncargo fmt --check\ncargo clippy --all-targets\ncargo test -p harness-cli\ngit status";
    let in_flight = vec![
        TurnProcessItem::thinking_with_duration("plan the checks", Some(0.5)),
        TurnProcessItem {
            tool_name: "terminal".to_string(),
            call_formatted: "$ cd /tmp/work".to_string(),
            result_formatted: String::new(),
            diff_lines: Vec::new(),
            output: String::new(),
            output_dropped: 0,
            arguments: Some(serde_json::json!({ "command": command })),
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        },
    ];
    let make_snap = |tool_output_expanded: bool| TuiLiveSnapshot {
        activity_call: Some("$ cd /tmp/work".to_string()),
        activity_tool_name: Some("terminal".to_string()),
        activity_args: Some(serde_json::json!({ "command": command })),
        activity_elapsed_secs: Some(1.2),
        tool_output_expanded,
        ..Default::default()
    };
    let render = |snap: &TuiLiveSnapshot, expanded_live_tools: &HashSet<usize>| {
        let mut out = Vec::new();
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
            snap,
            &in_flight,
            false,
            false,
            None,
            &HashSet::new(),
            expanded_live_tools,
            LiveThinkingView::Tail,
            0,
            2.0,
            80,
            76,
            false,
            false, // scrolled_up
        );
        (out, hits)
    };

    // Collapsed: first 3 command lines + clickable truncation indicator.
    let (out_closed, hits_closed) = render(&make_snap(false), &HashSet::new());
    let joined_closed = out_closed
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined_closed.contains("$ cd /tmp/work"), "{joined_closed}");
    assert!(
        joined_closed.contains("cargo clippy --all-targets"),
        "{joined_closed}"
    );
    assert!(
        !joined_closed.contains("cargo test -p harness-cli"),
        "4th command line should be hidden while running, got:\n{joined_closed}"
    );
    assert!(
        joined_closed.contains("… (2 more lines) (1.2s)"),
        "expected running-card truncation indicator, got:\n{joined_closed}"
    );
    let indicator_row = out_closed
        .iter()
        .position(|l| line_text(l).contains("… (2 more lines)"))
        .expect("truncation indicator row");
    assert!(
        hits_closed.iter().any(|(row, t)| {
            *row == indicator_row && matches!(t, TranscriptClickTarget::ToggleLiveToolStep(1))
        }),
        "running indicator row should be clickable to expand"
    );
    let header_row = out_closed
        .iter()
        .position(|l| line_text(l).contains("$ cd /tmp/work"))
        .expect("running header row");
    assert!(
        hits_closed.iter().any(|(row, t)| {
            *row == header_row && matches!(t, TranscriptClickTarget::ToggleLiveToolStep(1))
        }),
        "running header row should be clickable to expand"
    );

    // Expanded (by click state or by Ctrl+O's live-tail flag): every command line
    // visible, no truncation indicator.
    for (expanded, snap_expanded) in [(HashSet::from([1]), false), (HashSet::new(), true)] {
        let (out_open, _) = render(&make_snap(snap_expanded), &expanded);
        let joined_open = out_open
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined_open.contains("cargo test -p harness-cli"),
            "expanded running header should show every line, got:\n{joined_open}"
        );
        assert!(joined_open.contains("git status"), "{joined_open}");
        assert!(
            !joined_open.contains("more lines"),
            "no truncation indicator when expanded, got:\n{joined_open}"
        );
    }
}

#[test]
fn esc_dismisses_trailing_command_output_and_leaves_model_turns() {
    use crate::commands::chat::tui::input::keys::dismiss_command_output;

    let mut st = test_dummy_tui_state();
    st.turns.push(TurnRecord {
        user_query: "hello".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: Duration::from_secs(1),
        reply: "Hi there.".to_string(),
        command_output: false,
        stats: None,
    });
    st.turn_meta.push(TurnMeta {
        mode: "Build".to_string(),
        model: "gpt-4o".to_string(),
        output_tokens: None,
        stats: None,
    });
    st.turns.push(TurnRecord {
        user_query: "/usage".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: Duration::ZERO,
        reply: "Context Usage".to_string(),
        command_output: true,
        stats: None,
    });
    st.turn_meta.push(TurnMeta {
        mode: "Build".to_string(),
        model: "gpt-4o".to_string(),
        output_tokens: None,
        stats: None,
    });

    assert!(dismiss_command_output(&mut st));
    assert_eq!(st.turns.len(), 1);
    assert_eq!(st.turn_meta.len(), 1);
    assert_eq!(st.turns[0].user_query, "hello");

    // Pressing Esc again does not remove a model turn.
    assert!(!dismiss_command_output(&mut st));
    assert_eq!(st.turns.len(), 1);
}

#[test]
fn remote_active_turn_renders_user_message_before_completion() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut st = test_dummy_tui_state();
    st.remote_turn_active = true;
    st.current_query = "hello from remote turn".to_string();

    let backend = TestBackend::new(90, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let in_flight = Vec::new();
    let info = FooterInfo {
        provider: "openai",
        model: "gpt-4o",
        reasoning_effort: None,
        approval_level: harness_core::ApprovalLevel::Ask,
        bypass_armed: None,
        session_id: "s1",
        in_flight_tools: &in_flight,
        features: Default::default(),
    };
    let snap = TuiLiveSnapshot::default();

    terminal
        .draw(|f| {
            draw(f, &mut st, &snap, &info);
        })
        .unwrap();

    let buf = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..24 {
        for x in 0..90 {
            text.push_str(buf[(x, y)].symbol());
        }
        text.push('\n');
    }
    assert!(
        text.contains("hello from remote turn"),
        "expected user message while remote turn is active, got:\n{text}"
    );
    assert!(
        text.contains("esc interrupt"),
        "expected active turn footer while remote turn is active, got:\n{text}"
    );
}

#[test]
fn opencode_subagent_tool_card_hides_prompt_and_routes_click_to_inspector() {
    let item = TurnProcessItem {
        tool_name: "subagent".to_string(),
        call_formatted: "🔧 subagent agent=\"general\" description=\"MCP servers\" prompt=\"SECRET PROMPT\"".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: "The subagent is working in the background (sessionID: ses_abc123). You will receive a <background-result kind=\"subagent\"> message when it goes idle.".to_string(),
        output_dropped: 0,
        arguments: Some(serde_json::json!({
            "agent": "general",
            "description": "MCP servers",
            "prompt": "SECRET PROMPT"
        })),
        duration_secs: Some(0.2),
        is_error: false,
        diff_counts: None,
        };

    let mut out = Vec::new();
    let mut hits = Vec::new();
    let click_target =
        subagent_click_target(&item.tool_name, item.arguments.as_ref(), &item.output)
            .expect("subagent click target");
    assert_eq!(
        click_target,
        TranscriptClickTarget::OpenSubagent("ses_abc123".to_string())
    );
    push_completed_tool_card(
        &mut out,
        &mut hits,
        &item,
        false,
        click_target,
        None,
        80,
        76,
        None,
    );

    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("General Subagent — MCP servers"),
        "expected clean subagent header, got:\n{joined}"
    );
    assert!(
        joined.contains("Spawned in background (ses_abc123) · click to view progress"),
        "expected clean background status line, got:\n{joined}"
    );
    assert!(
        !joined.contains("SECRET PROMPT") && !joined.contains("background-result"),
        "prompt and raw instructions must be hidden, got:\n{joined}"
    );
    assert!(
        hits.iter()
            .any(|(_, target)| *target
                == TranscriptClickTarget::OpenSubagent("ses_abc123".to_string())),
        "expected click target to open ses_abc123 inspector, got: {hits:?}"
    );
}

#[test]
fn chat_ui_delegate_history_persists_live_and_finished_subagents() {
    let ui = crate::commands::chat::ui::ChatUi::new(false);
    ui.start_delegate_task("ses_live1", "[general] Scan repo");
    ui.update_delegate_task("ses_live1", "bash running");
    let running = ui.delegate_task_records();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].id, "ses_live1");
    assert_eq!(running[0].status, "running");
    assert_eq!(running[0].activity, "bash running");
    assert_eq!(running[0].log_tail, vec!["bash running".to_string()]);

    ui.finish_delegate_task_with_result("ses_live1", true, "All done");
    let after = ui.delegate_task_records();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].status, "completed");
    assert!(after[0].log_tail.contains(&"All done".to_string()));
}

#[test]
fn delegate_task_single_background_spawn_matches_opencode_card_design() {
    let long_goal = "Translate chunk1 knowledge docs across the whole directory.\nRead agents.md first and never run gradle or adb or tests. Report per item in English only.";
    let item = TurnProcessItem {
        tool_name: "delegate_task".to_string(),
        call_formatted: "🤖 delegate \"Translate chunk1\"".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: format!(
            "### Subagent Task(s) Dispatched in Background (1 tasks)\n\n- **[sub_20261216_123456_99_1]** Goal: {long_goal}\n  Status: running\n\nSubagents are running concurrently in the background. Luna can now reply to the user or proceed with other tasks without waiting.\nWhen subagents complete, their results will be notified automatically into the conversation, or you can query them at any time with `delegate_task(action: \"list\")` or `delegate_task(action: \"poll\", task_id: \"...\")`."
        ),
        output_dropped: 0,
        arguments: Some(serde_json::json!({
            "tasks": [{
                "goal": long_goal,
                "context": "SECRET DETAILED CONTEXT"
            }]
        })),
        duration_secs: Some(0.1),
        is_error: false,
        diff_counts: None,
        };

    let mut out = Vec::new();
    let mut hits = Vec::new();
    let click_target =
        subagent_click_target(&item.tool_name, item.arguments.as_ref(), &item.output)
            .expect("delegate_task click target");
    assert_eq!(
        click_target,
        TranscriptClickTarget::OpenSubagent("sub_20261216_123456_99_1".to_string())
    );
    push_completed_tool_card(
        &mut out,
        &mut hits,
        &item,
        false,
        click_target,
        None,
        90,
        86,
        None,
    );

    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("General Subagent — Translate chunk1 knowledge docs"),
        "expected OpenCode-style Subagent [general] header, got:\n{joined}"
    );
    assert!(
        joined
            .contains("Spawned in background (sub_20261216_123456_99_1) · click to view progress"),
        "expected clean background status line, got:\n{joined}"
    );
    assert!(
        !joined.contains("SECRET DETAILED CONTEXT")
            && !joined.contains("Dispatched in Background")
            && !joined.contains("Subagents are running concurrently")
            && !joined.contains("never run gradle"),
        "prompt, second line of goal, and delegate boilerplate must be hidden, got:\n{joined}"
    );
    assert!(
        hits.iter().any(|(_, target)| *target
            == TranscriptClickTarget::OpenSubagent("sub_20261216_123456_99_1".to_string())),
        "expected click target to open sub_20261216_123456_99_1 inspector, got: {hits:?}"
    );
}

#[test]
fn delegate_task_batch_cap_warning_and_list_action_render_cleanly() {
    let batch_item = TurnProcessItem {
        tool_name: "delegate_task".to_string(),
        call_formatted: "🤖 delegate".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: "### Subagent Task(s) Dispatched in Background (2 tasks)\n\n- **[sub_batch_1]** Goal: Very long first prompt\n  Status: running\n- **[sub_batch_2]** Goal: Very long second prompt\n  Status: running\n\nSubagents are running concurrently in the background.\n**Warning:** 1 task(s) were not started. At most 4 subagents run at once; re-issue these as a second call.".to_string(),
        output_dropped: 0,
        arguments: Some(serde_json::json!({
            "tasks": [
                { "agent": "explore", "title": "Scan routes", "goal": "Very long first prompt" },
                { "agent": "explore", "title": "Audit tests", "goal": "Very long second prompt" },
                { "agent": "explore", "title": "Skipped task", "goal": "Third prompt" }
            ]
        })),
        duration_secs: Some(0.1),
        is_error: false,
        diff_counts: None,
        };

    let click_batch = subagent_click_target(
        &batch_item.tool_name,
        batch_item.arguments.as_ref(),
        &batch_item.output,
    )
    .expect("batch click target");
    assert_eq!(click_batch, TranscriptClickTarget::OpenSubagents);

    let mut out = Vec::new();
    let mut hits = Vec::new();
    push_completed_tool_card(
        &mut out,
        &mut hits,
        &batch_item,
        false,
        click_batch,
        None,
        90,
        86,
        None,
    );
    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("Explore Subagent — Scan routes (+2 more)"),
        "{joined}"
    );
    assert!(
        joined.contains("Spawned 2 in background · click to view progress"),
        "{joined}"
    );
    assert!(joined.contains("sub_batch_1 · Scan routes"), "{joined}");
    assert!(joined.contains("sub_batch_2 · Audit tests"), "{joined}");
    assert!(
        joined.contains("1 task(s) not started (max concurrent limit)"),
        "{joined}"
    );
    assert!(
        !joined.contains("Subagents are running concurrently"),
        "{joined}"
    );

    let zero_started = TurnProcessItem {
        tool_name: "delegate_task".to_string(),
        call_formatted: "🤖 delegate".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: "### Subagent Task(s) Dispatched in Background (0 tasks)\n\nSubagents are running concurrently in the background.\n**Warning:** 1 task(s) were not started. At most 4 subagents run at once; re-issue these as a second call.".to_string(),
        output_dropped: 0,
        arguments: Some(serde_json::json!({
            "tasks": [{ "title": "Wave 11E", "goal": "Full prompt here" }]
        })),
        duration_secs: Some(0.1),
        is_error: false,
        diff_counts: None,
        };
    let mut z_out = Vec::new();
    let mut z_hits = Vec::new();
    push_completed_tool_card(
        &mut z_out,
        &mut z_hits,
        &zero_started,
        false,
        TranscriptClickTarget::OpenSubagents,
        None,
        90,
        86,
        None,
    );
    let z_joined = z_out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        z_joined.contains("General Subagent — Wave 11E"),
        "{z_joined}"
    );
    assert!(
        z_joined.contains("Not started (concurrency limit reached)"),
        "{z_joined}"
    );
    assert!(!z_joined.contains("Spawned in background"), "{z_joined}");

    let list_item = TurnProcessItem {
        tool_name: "delegate_task".to_string(),
        call_formatted: "🤖 delegate (list)".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: "No delegated subagent tasks in this session.".to_string(),
        output_dropped: 0,
        arguments: Some(serde_json::json!({ "action": "list" })),
        duration_secs: Some(0.05),
        is_error: false,
        diff_counts: None,
    };
    let mut l_out = Vec::new();
    let mut l_hits = Vec::new();
    push_completed_tool_card(
        &mut l_out,
        &mut l_hits,
        &list_item,
        false,
        TranscriptClickTarget::OpenSubagents,
        None,
        90,
        86,
        None,
    );
    let l_joined = l_out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        l_joined.contains("No delegated subagent tasks in this session."),
        "{l_joined}"
    );
    assert!(!l_joined.contains("Spawned in background"), "{l_joined}");
}

#[test]
fn running_download_tool_card_renders_determinate_progress_bar_and_byte_fallback() {
    let args = serde_json::json!({
        "command": "gh release download v0.1.308 -R owner/repo --dir /tmp/opencode"
    });

    // 1. Determinate percentage + bytes + speed + eta
    let tail_pct =
        vec!["shiina.apk  62%[=========>      ]  14.2 MB / 22.8 MB  3.1 MB/s  eta 3s".to_string()];
    let mut out = Vec::new();
    let mut hits = Vec::new();
    push_running_tool_card(
        &mut out,
        &mut hits,
        None,
        false,
        None,
        "terminal",
        Some(&args),
        None,
        None,
        4.2,
        0,
        &tail_pct,
        3,
        90,
        86,
    );
    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("62%")
            && joined.contains("14.2 MB / 22.8 MB")
            && joined.contains("3.1 MB/s"),
        "expected determinate download progress row, got:\n{joined}"
    );
    assert!(
        joined.contains('━') && joined.contains('─'),
        "expected filled and unfilled progress bar track, got:\n{joined}"
    );

    // 2. Byte-only fallback from silent/piped download watcher
    let tail_bytes = vec!["[download] shiina-v0.1.308.apk · 14.2 MB · 2.1 MB/s".to_string()];
    let mut out_bytes = Vec::new();
    let mut hits_bytes = Vec::new();
    push_running_tool_card(
        &mut out_bytes,
        &mut hits_bytes,
        None,
        false,
        None,
        "terminal",
        Some(&args),
        None,
        None,
        5.0,
        0,
        &tail_bytes,
        3,
        90,
        86,
    );
    let joined_bytes = out_bytes
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined_bytes.contains("downloading")
            && joined_bytes.contains("14.2 MB")
            && joined_bytes.contains("2.1 MB/s"),
        "expected byte-only download progress row, got:\n{joined_bytes}"
    );
}

#[test]
fn backgrounded_shell_card_renders_live_working_design_while_job_is_active() {
    let turn = crate::commands::chat::render::TurnRecord {
        user_query: "install apk".to_string(),
        reasoning: None,
        tools: Vec::new(),
        reply: "That install command was backgrounded.".to_string(),
        tool_items: vec![TurnProcessItem {
            tool_name: "terminal".to_string(),
            call_formatted: "$ gh release download v0.1.308".to_string(),
            result_formatted: "✔ ok".to_string(),
            diff_lines: Vec::new(),
            output: serde_json::json!({
                "backgrounded": true,
                "job_id": "job_bg_1",
                "command": "gh release download v0.1.308",
                "status": "running",
            })
            .to_string(),
            output_dropped: 0,
            arguments: Some(serde_json::json!({
                "command": "gh release download v0.1.308"
            })),
            duration_secs: Some(15.0),
            is_error: false,
            diff_counts: None,
        }],
        duration: std::time::Duration::from_millis(0),
        command_output: false,
        stats: None,
    };
    let active_jobs = vec![crate::commands::chat::ui::ActiveBackgroundJob {
        id: "job_bg_1".to_string(),
        elapsed_secs: 42,
        tail_lines: vec!["[download] shiina.apk · 14.2 MB · 2.1 MB/s".to_string()],
    }];

    let mut out = Vec::new();
    let mut hits = Vec::new();
    render_single_settled_turn_with_jobs(
        &mut out,
        &mut hits,
        0,
        &turn,
        None,
        false,
        false,
        None,
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        "Work",
        "test",
        90,
        86,
        &active_jobs,
        Some(3),
    );
    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("background (42.0s)")
            && joined.contains("downloading")
            && joined.contains("14.2 MB"),
        "expected live running/background card instead of static JSON, got:\n{joined}"
    );
    assert!(
        !joined.contains("\"backgrounded\": true"),
        "must not render static backgrounded JSON while active:\n{joined}"
    );
}

#[test]
fn background_job_finished_resume_turn_renders_arrow_down_notice_not_user_box() {
    let turn = crate::commands::chat::render::TurnRecord {
        user_query: "[background job finished]\nBackground shell job(s) finished: job_00000a.\nTheir status and log paths are in the completion notice above; read a log only if you need its output.".to_string(),
        reasoning: None,
        tools: Vec::new(),
        reply: "Background install finished.".to_string(),
        tool_items: Vec::new(),
        duration: std::time::Duration::from_millis(0),
        command_output: false,
        stats: None,
    };
    let mut out = Vec::new();
    let mut hits = Vec::new();
    render_single_settled_turn(
        &mut out,
        &mut hits,
        0,
        &turn,
        None,
        false,
        false,
        None,
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        "Work",
        "test",
        90,
        86,
    );
    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("↳ Background job finished")
            && joined.contains("Background shell job(s) finished: job_00000a."),
        "expected arrow-down background job finished notice, got:\n{joined}"
    );
    assert!(
        !joined.contains("[background job finished]")
            && !joined.contains("Their status and log paths"),
        "raw sentinel and model boilerplate must be hidden, got:\n{joined}"
    );
}

fn make_todo_snapshot(
    items: &[(u64, &str, harness_core::tools::todo::TodoStatus)],
) -> harness_core::tools::todo::TodoSnapshot {
    harness_core::tools::todo::TodoSnapshot {
        items: items
            .iter()
            .map(|(id, text, status)| harness_core::tools::todo::TodoItem {
                id: *id,
                text: (*text).to_string(),
                status: *status,
            })
            .collect(),
    }
}

#[test]
fn todo_diff_detects_added_and_updated_items() {
    use harness_core::tools::todo::TodoStatus;
    let mut diff = TodoDiffState::default();

    // Initial hydration for a session must not flash existing items as changed.
    let initial = make_todo_snapshot(&[
        (0, "parse args", TodoStatus::Pending),
        (1, "run tests", TodoStatus::Pending),
    ]);
    diff.update("s1", Some(&initial));
    assert!(diff.changed_ids.is_empty());

    // Unchanged redraw keeps state untouched.
    diff.update("s1", Some(&initial));
    assert!(diff.changed_ids.is_empty());

    // Updating status flags only the touched id and records prior status.
    let updated = make_todo_snapshot(&[
        (0, "parse args", TodoStatus::Pending),
        (1, "run tests", TodoStatus::InProgress),
    ]);
    diff.update("s1", Some(&updated));
    assert_eq!(diff.changed_ids, [1].into_iter().collect());
    assert_eq!(diff.previous_statuses.get(&1), Some(&TodoStatus::Pending));

    // Unchanged redraw preserves the highlight until the next real change.
    diff.update("s1", Some(&updated));
    assert_eq!(diff.changed_ids, [1].into_iter().collect());

    // Text update and addition highlight both ids.
    let edited_and_added = make_todo_snapshot(&[
        (0, "parse CLI args", TodoStatus::Pending),
        (1, "run tests", TodoStatus::InProgress),
        (2, "ship build", TodoStatus::Pending),
    ]);
    diff.update("s1", Some(&edited_and_added));
    assert_eq!(diff.changed_ids, [0, 2].into_iter().collect());
    assert!(diff.previous_statuses.is_empty());

    // Pure removal clears stale highlights.
    let removed = make_todo_snapshot(&[
        (0, "parse CLI args", TodoStatus::Pending),
        (1, "run tests", TodoStatus::InProgress),
    ]);
    diff.update("s1", Some(&removed));
    assert!(diff.changed_ids.is_empty());
}

#[test]
fn todo_diff_resets_cleanly_on_session_switch_and_none() {
    use harness_core::tools::todo::TodoStatus;
    let mut diff = TodoDiffState::default();
    let s1_a = make_todo_snapshot(&[(0, "a", TodoStatus::Pending)]);
    let s1_b = make_todo_snapshot(&[(0, "a", TodoStatus::InProgress)]);
    diff.update("s1", Some(&s1_a));
    diff.update("s1", Some(&s1_b));
    assert_eq!(diff.changed_ids, [0].into_iter().collect());

    // Switching sessions must not highlight the new session's existing items.
    let s2 = make_todo_snapshot(&[(0, "other", TodoStatus::Pending)]);
    diff.update("s2", Some(&s2));
    assert!(diff.changed_ids.is_empty());
    assert!(diff.previous_statuses.is_empty());

    // Retiring the list clears snapshot and highlights, keeping session id so
    // the very next task added in this same session highlights cleanly.
    diff.update("s2", None);
    assert!(diff.last_snapshot.is_none());
    assert!(diff.changed_ids.is_empty());
    let s2_new = make_todo_snapshot(&[(0, "fresh task", TodoStatus::Pending)]);
    diff.update("s2", Some(&s2_new));
    assert_eq!(diff.changed_ids, [0].into_iter().collect());
}

#[test]
fn todo_panel_renders_list_without_checklist_boxes() {
    use harness_core::tools::todo::TodoStatus;
    let snap = make_todo_snapshot(&[
        (0, "write parser", TodoStatus::Done),
        (1, "add tests", TodoStatus::InProgress),
        (2, "update docs", TodoStatus::Pending),
    ]);
    let mut diff = TodoDiffState::default();
    diff.update("s1", Some(&snap));

    let lines = build_todo_panel_lines(&snap, &diff, false, 80);
    let joined = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("Todos"), "{joined}");
    assert!(joined.contains("1/3"), "{joined}");
    assert!(joined.contains("1 active"), "{joined}");
    assert!(joined.contains("write parser"), "{joined}");
    assert!(joined.contains("add tests"), "{joined}");
    assert!(joined.contains("update docs"), "{joined}");
    assert!(!joined.contains("[ ]"), "{joined}");
    assert!(!joined.contains("[✓]"), "{joined}");
    assert!(!joined.contains("To-Do Tasks"), "{joined}");
}

#[test]
fn todo_panel_colors_changed_items_and_uses_status_colors() {
    use harness_core::tools::todo::TodoStatus;
    let before = make_todo_snapshot(&[
        (0, "stay pending", TodoStatus::Pending),
        (1, "start working", TodoStatus::Pending),
        (2, "finish step", TodoStatus::InProgress),
    ]);
    let after = make_todo_snapshot(&[
        (0, "stay pending", TodoStatus::Pending),
        (1, "start working", TodoStatus::InProgress),
        (2, "finish step", TodoStatus::Done),
    ]);
    let mut diff = TodoDiffState::default();
    diff.update("s1", Some(&before));
    diff.update("s1", Some(&after));

    let lines = build_todo_panel_lines(&after, &diff, false, 80);
    let row_for = |needle: &str| {
        lines
            .iter()
            .find(|l| line_text(l).contains(needle))
            .unwrap()
    };

    let unchanged = row_for("stay pending");
    let unchanged_text = unchanged
        .spans
        .iter()
        .find(|s| s.content.contains("stay pending"))
        .unwrap();
    assert_eq!(unchanged_text.style.bg, Some(bg_surface()));
    assert!(!unchanged_text.style.add_modifier.contains(Modifier::BOLD));

    let active = row_for("start working");
    let active_text = active
        .spans
        .iter()
        .find(|s| s.content.contains("start working"))
        .unwrap();
    assert_eq!(active_text.style.bg, Some(bg_selection()));
    assert_eq!(active_text.style.fg, Some(todo_active()));
    assert!(active_text.style.add_modifier.contains(Modifier::BOLD));

    let done = row_for("finish step");
    let done_text = done
        .spans
        .iter()
        .find(|s| s.content.contains("finish step"))
        .unwrap();
    assert_eq!(done_text.style.bg, Some(bg_selection()));
    assert_eq!(done_text.style.fg, Some(todo_done()));
    assert!(done_text.style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn todo_panel_windows_long_lists_around_changed_item() {
    use harness_core::tools::todo::TodoStatus;
    let items_before: Vec<(u64, String, TodoStatus)> = (0..20)
        .map(|i| (i, format!("task {i}"), TodoStatus::Pending))
        .collect();
    let mut items_after = items_before.clone();
    items_after[17].2 = TodoStatus::InProgress;
    let to_snap = |v: &[(u64, String, TodoStatus)]| harness_core::tools::todo::TodoSnapshot {
        items: v
            .iter()
            .map(|(id, text, status)| harness_core::tools::todo::TodoItem {
                id: *id,
                text: text.clone(),
                status: *status,
            })
            .collect(),
    };
    let before = to_snap(&items_before);
    let after = to_snap(&items_after);
    let mut diff = TodoDiffState::default();
    diff.update("s1", Some(&before));
    diff.update("s1", Some(&after));

    let lines = build_todo_panel_lines(&after, &diff, false, 80);
    // Header + MAX_TODO_PANEL_ROWS + footer ("… N more")
    assert_eq!(lines.len(), MAX_TODO_PANEL_ROWS + 2);
    let joined = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("task 17"), "{joined}");
    assert!(joined.contains("more"), "{joined}");
}

#[test]
fn todo_panel_collapses_to_single_line() {
    use harness_core::tools::todo::TodoStatus;
    let snap = make_todo_snapshot(&[
        (0, "done task", TodoStatus::Done),
        (1, "active task", TodoStatus::InProgress),
    ]);
    let mut diff = TodoDiffState::default();
    diff.update("s1", Some(&snap));

    let lines = build_todo_panel_lines(&snap, &diff, true, 80);
    assert_eq!(lines.len(), 1);
    let text = line_text(&lines[0]);
    assert!(text.contains("Todos"), "{text}");
    assert!(text.contains("1/2"), "{text}");
}

#[test]
fn todo_panel_truncates_wide_unicode_to_terminal_width() {
    use harness_core::tools::todo::TodoStatus;
    let snap = make_todo_snapshot(&[(
        0,
        "🚀 日本語のとても長いタスク説明文をここでテストします 🎉✨",
        TodoStatus::InProgress,
    )]);
    let mut diff = TodoDiffState::default();
    diff.update("s1", Some(&snap));

    for width in [12usize, 24, 40] {
        for line in build_todo_panel_lines(&snap, &diff, false, width) {
            let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
            assert!(w <= width, "row width {w} exceeded {width}: {line:?}");
        }
        for line in build_todo_panel_lines(&snap, &diff, true, width) {
            let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
            assert!(w <= width, "collapsed width {w} exceeded {width}: {line:?}");
        }
    }
}

#[test]
fn parse_backgrounded_job_id_handles_background_true_and_skips_daemons() {
    let make = |out: &str| TurnProcessItem {
        tool_name: "terminal".to_string(),
        call_formatted: "terminal".to_string(),
        result_formatted: String::new(),
        diff_lines: Vec::new(),
        output: out.to_string(),
        output_dropped: 0,
        arguments: None,
        duration_secs: None,
        is_error: false,
        diff_counts: None,
    };

    assert_eq!(
        parse_backgrounded_job_id(&make(r#"{"job_id":"job_a","backgrounded":true}"#)),
        Some("job_a".to_string())
    );
    assert_eq!(
        parse_backgrounded_job_id(&make(
            r#"{"job_id":"job_b","status":"running","is_daemon":false}"#
        )),
        Some("job_b".to_string())
    );
    assert_eq!(
        parse_backgrounded_job_id(&make(
            r#"{"job_id":"job_d","status":"running","is_daemon":true}"#
        )),
        None
    );
    assert_eq!(
        parse_backgrounded_job_id(&make(r#"{"job_id":"job_c","status":"completed"}"#)),
        None
    );
}

#[test]
fn stopping_turn_shows_stopping_in_chrome_and_suppresses_fallback_spinner() {
    let mut st = test_dummy_tui_state();
    st.remote_turn_active = true;
    let snap = TuiLiveSnapshot {
        turn_stopping: true,
        content: "partial output".to_string(),
        ..Default::default()
    };

    let chrome = build_chrome_lines(&st, &snap, &[], 80);
    let joined = chrome.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("Stopping…"),
        "cancel must render Stopping… immediately even with partial output: {joined}"
    );
    assert!(
        !joined.contains("overthinking this"),
        "cancel must not flip back to idle thinking phrase: {joined}"
    );

    // Unfinished fallback tool rows must not spin while stopping.
    let pending_tool = crate::commands::chat::render::TurnProcessItem {
        tool_name: "terminal".to_string(),
        call_formatted: "terminal(sleep 10)".to_string(),
        result_formatted: String::new(),
        diff_lines: Vec::new(),
        output: String::new(),
        output_dropped: 0,
        arguments: None,
        duration_secs: None,
        is_error: false,
        diff_counts: None,
    };
    let mut lines = Vec::new();
    let mut hits = Vec::new();
    render_active_turn_process(
        &mut lines,
        &mut hits,
        &mut st.live_content_cache,
        &mut st.live_reasoning_cache,
        &mut st.active_item_cache,
        &snap,
        &[pending_tool],
        false,
        false,
        None,
        &st.expanded_live_thinking,
        &st.expanded_live_tools,
        st.live_thinking_view,
        0,
        1.0,
        80,
        76,
        false,
        false,
    );
    let rendered = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        !rendered.contains("terminal(sleep 10)"),
        "fallback running card must stop spinning while stopping: {rendered}"
    );
}
