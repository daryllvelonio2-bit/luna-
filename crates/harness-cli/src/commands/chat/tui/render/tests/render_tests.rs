use ratatui::style::Color;

use super::*;
use std::collections::HashSet;
use std::time::Duration;

use crate::commands::chat::render::{TurnProcessItem, TurnRecord};

pub(super) fn line_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect::<String>()
}

#[test]
fn highlight_line_selection_keeps_text_and_splits_spans() {
    let line = Line::from(vec![
        Span::styled("hello ", Style::default().fg(text_primary())),
        Span::styled("world", Style::default().fg(accent_coral())),
    ]);
    let highlighted = highlight_line_selection(line, 4, 8);
    assert_eq!(line_text(&highlighted), "hello world");

    // Columns 4..8 (`o wo`) are selected; neighbouring cells keep their own styling.
    let selected: String = highlighted
        .spans
        .iter()
        .filter(|s| s.style.bg == Some(bg_selection()))
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(selected, "o wo");
    assert!(highlighted
        .spans
        .iter()
        .any(|s| s.style.fg == Some(accent_coral()) && s.style.bg.is_none()));
}

#[test]
fn highlight_line_selection_includes_wide_glyphs_whole() {
    let line = Line::from("a中b");
    let highlighted = highlight_line_selection(line, 1, 2);
    let selected: String = highlighted
        .spans
        .iter()
        .filter(|s| s.style.bg == Some(bg_selection()))
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(selected, "中");
}

#[test]
fn active_turn_renders_new_thinking_after_completed_tools() {
    let in_flight = vec![
        TurnProcessItem::thinking_with_duration("round 1 reasoning", Some(1.4)),
        TurnProcessItem {
            tool_name: "list_files".to_string(),
            call_formatted: "list_files(path: \"\")".to_string(),
            result_formatted: "✔ listed 5 entries".to_string(),
            diff_lines: Vec::new(),
            output: String::new(),
            output_dropped: 0,
            arguments: Some(serde_json::json!({ "path": "." })),
            duration_secs: Some(0.2),
            is_error: false,
            diff_counts: None,
        },
        TurnProcessItem::thinking_with_duration("round 2 reasoning", Some(2.0)),
        TurnProcessItem {
            tool_name: "terminal".to_string(),
            call_formatted: "run ls -la".to_string(),
            result_formatted: "✔ exit 0".to_string(),
            diff_lines: Vec::new(),
            output: "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8".to_string(),
            output_dropped: 185,
            arguments: Some(serde_json::json!({ "command": "ls -la /home/janelle" })),
            duration_secs: Some(0.4),
            is_error: false,
            diff_counts: None,
        },
    ];
    let snap = TuiLiveSnapshot {
        reasoning: "round 3 active reasoning".to_string(),
        reasoning_secs: Some(0.8),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut hits = Vec::new();
    // No live thought is explicitly expanded, and auto-hide is off below, so
    // every settled thought renders open (header + body). There is no longer
    // a per-step "collapsed" set: membership means expanded (the production
    // polarity corrected in `explicitly_expanded_live_thinking_*`).
    let expanded_steps = HashSet::new();
    let mut expanded_tools = HashSet::new();
    expanded_tools.insert(3);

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
        &in_flight,
        false,
        false,
        None,
        &expanded_steps,
        &expanded_tools,
        LiveThinkingView::Tail,
        0,
        4.2,
        84,
        80,
        false,
        false, // scrolled_up
    );

    let rendered: Vec<String> = out.iter().map(line_text).collect();
    let joined = rendered.join("\n");

    let pos_t1 = joined.find("Thought: 1.4s").unwrap();
    let pos_t1_body = joined.find("round 1 reasoning").unwrap();
    let pos_tool1 = joined.find("→ List .").unwrap();
    let pos_t2 = joined.find("Thought: 2.0s").unwrap();
    let pos_t2_body = joined.find("round 2 reasoning").unwrap();
    let pos_tool2_cmd = joined.find("$ ls -la /home/janelle").unwrap();
    let pos_tool2_hidden = joined.find("(185 more lines)").unwrap();
    let pos_t3_hdr = joined.find("Thought: 0.8s").unwrap();
    let pos_t3_body = joined.find("round 3 active reasoning").unwrap();

    assert!(
        pos_t1 < pos_t1_body
            && pos_t1_body < pos_tool1
            && pos_tool1 < pos_t2
            && pos_t2 < pos_t2_body
            && pos_t2_body < pos_tool2_cmd
            && pos_tool2_cmd < pos_tool2_hidden
            && pos_tool2_hidden < pos_t3_hdr
            && pos_t3_hdr < pos_t3_body,
        "chronological order violated:\n{joined}"
    );
    // Verify shell card uses bg_surface()
    let card_line = out
        .iter()
        .find(|l| line_text(l).contains("$ ls -la /home/janelle"))
        .unwrap();
    assert!(card_line
        .spans
        .iter()
        .all(|s| s.style.bg == Some(bg_surface())));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleLiveThinkingStep(0))));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleLiveToolStep(1))));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleLiveThinkingStep(2))));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleLiveToolStep(3))));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleLiveThinking)));

    // A second frame over the same completed steps replays the per-item cache and must
    // produce byte-identical lines and hit targets.
    assert!(!active_cache.is_empty(), "completed steps should be cached");
    let mut out2 = Vec::new();
    let mut hits2 = Vec::new();
    render_active_turn_process(
        &mut out2,
        &mut hits2,
        &mut content_cache,
        &mut reasoning_cache,
        &mut active_cache,
        &snap,
        &in_flight,
        false,
        false,
        None,
        &expanded_steps,
        &expanded_tools,
        LiveThinkingView::Tail,
        0,
        4.2,
        84,
        80,
        false,
        false, // scrolled_up
    );
    let rendered2: Vec<String> = out2.iter().map(line_text).collect();
    assert_eq!(rendered2.join("\n"), joined);
    assert_eq!(hits2.len(), hits.len());
}

#[test]
fn active_tool_collapses_previous_thinking_only_when_auto_hide_is_on() {
    let in_flight = vec![
        TurnProcessItem::thinking_with_duration("plan the work", Some(1.2)),
        TurnProcessItem {
            tool_name: "grep".to_string(),
            call_formatted: "grep(pattern: \"todo\")".to_string(),
            result_formatted: String::new(),
            diff_lines: Vec::new(),
            output: String::new(),
            output_dropped: 0,
            arguments: Some(serde_json::json!({ "pattern": "todo" })),
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        },
    ];
    let snap = TuiLiveSnapshot::default();

    let render = |auto_hide: bool| {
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
            &in_flight,
            false,
            auto_hide,
            None,
            &HashSet::new(),
            &HashSet::new(),
            LiveThinkingView::Tail,
            0,
            3.0,
            84,
            80,
            false,
            false, // scrolled_up
        );
        out.iter().map(line_text).collect::<Vec<_>>().join("\n")
    };

    let hidden = render(true);
    assert!(hidden.contains("▸ Thought: 1.2s (1 line)"), "{hidden}");
    assert!(!hidden.contains("plan the work"), "{hidden}");

    let visible = render(false);
    assert!(visible.contains("plan the work"), "{visible}");
}

/// The live step the user explicitly expanded (`expanded_live_thinking`)
/// must stay open while its tool runs even with auto-hide on — the settled
/// path already treats `expanded_thinking` as an override, and the live
/// path passed the same set as "collapsed" with inverted polarity, so a
/// click could never reopen a thought during an active tool.
#[test]
fn explicitly_expanded_live_thinking_stays_open_under_auto_hide_and_active_tool() {
    let in_flight = vec![
        TurnProcessItem::thinking_with_duration("keep me open", Some(0.7)),
        TurnProcessItem {
            tool_name: "terminal".to_string(),
            call_formatted: "sleep 5".to_string(),
            result_formatted: String::new(),
            diff_lines: Vec::new(),
            output: String::new(),
            output_dropped: 0,
            arguments: Some(serde_json::json!({ "command": "sleep 5" })),
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        },
    ];
    let snap = TuiLiveSnapshot::default();

    let render = |expanded_live_thinking: &HashSet<usize>| {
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
            &in_flight,
            false,
            true,
            None,
            expanded_live_thinking,
            &HashSet::new(),
            LiveThinkingView::Tail,
            0,
            3.0,
            84,
            80,
            false,
            false, // scrolled_up
        );
        out.iter().map(line_text).collect::<Vec<_>>().join("\n")
    };

    let collapsed = render(&HashSet::new());
    assert!(
        collapsed.contains("▸ Thought: 0.7s (1 line)"),
        "{collapsed}"
    );
    assert!(!collapsed.contains("keep me open"), "{collapsed}");

    let expanded = HashSet::from([0usize]);
    let opened = render(&expanded);
    assert!(opened.contains("Thought: 0.7s"), "{opened}");
    assert!(opened.contains("keep me open"), "{opened}");
    assert!(
        !opened.contains("▸ Thought"),
        "expanded thought must not fold: {opened}"
    );
}

#[test]
fn a_preview_is_scaled_down_to_the_card_instead_of_clipped() {
    let preview = ImagePreview {
        width: 72,
        height: 20,
        cells: vec![(bg_surface(), bg_surface()); 72 * 20],
    };

    let (width, height) = preview_display_size(&preview, 72);
    assert_eq!((width, height), (72, 20));

    let (width, height) = preview_display_size(&preview, 36);
    assert_eq!(width, 36);
    assert_eq!(height, 10, "aspect ratio kept when the card is narrow");
}

#[test]
fn the_preview_close_button_only_arms_while_hovered() {
    assert!(!pointer_inside(None, 10, 5, 20, 6));

    // Inside the thumbnail.
    assert!(pointer_inside(Some((10, 5)), 10, 5, 20, 6));
    assert!(pointer_inside(Some((29, 10)), 10, 5, 20, 6));

    // Just outside: left, right, above, below.
    assert!(!pointer_inside(Some((9, 5)), 10, 5, 20, 6));
    assert!(!pointer_inside(Some((30, 5)), 10, 5, 20, 6));
    assert!(!pointer_inside(Some((10, 4)), 10, 5, 20, 6));
    assert!(!pointer_inside(Some((10, 11)), 10, 5, 20, 6));
}

#[test]
fn the_close_button_is_drawn_muted_and_only_on_hover() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let preview = ImagePreview {
        width: 8,
        height: 4,
        cells: vec![(bg_surface(), bg_surface()); 8 * 4],
    };
    let placement = PreviewPlacement {
        index: 0,
        x: 0,
        y: 0,
        width: 8,
        height: 4,
    };
    let rect = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 10,
    };
    let draw = |pointer| {
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        let mut hits = Vec::new();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_preview_cell(
                    frame,
                    rect,
                    &placement,
                    "[Image 1]",
                    &preview,
                    pointer,
                    &mut hits,
                );
                assert!(area.width > 0);
            })
            .unwrap();
        (terminal.backend().buffer().clone(), hits)
    };

    let (resting, hits) = draw(None);
    assert!(hits.is_empty(), "no close button while the pointer is away");
    let resting_text: String = (0..resting.area.height)
        .map(|y| {
            (0..resting.area.width)
                .map(|x| resting[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    assert!(!resting_text.contains('✕'), "{resting_text}");

    let (hovered, hits) = draw(Some((4, 1)));
    assert_eq!(hits.len(), 1, "hovering arms exactly one close button");
    let close_x = 3 + placement.width - 1;
    let cell = &hovered[(close_x, 1)];
    assert_eq!(cell.symbol(), "✕");
    assert_eq!(
        cell.fg,
        text_muted(),
        "the glyph is muted, not a red warning"
    );
    assert_eq!(cell.bg, bg_surface(), "the glyph sits on the card surface");
    assert_eq!(hits[0].x_start, close_x);
    assert_eq!(hits[0].y, 1);
}

#[test]
fn collapsed_thinking_header_keeps_the_coral_accent() {
    let mut out = Vec::new();
    let mut hits = Vec::new();
    push_settled_thinking_block(
        &mut out,
        &mut hits,
        "one line of reasoning",
        Some(1.2),
        false,
        None,
        TranscriptClickTarget::JumpToLatest,
        80,
    );

    let header = out
        .iter()
        .find(|line| line_text(line).contains("▸ Thought: 1.2s"))
        .expect("collapsed thinking header");
    let label = header
        .spans
        .iter()
        .find(|span| span.content.contains("Thought"))
        .expect("label span");
    assert_eq!(label.style.fg, Some(accent_coral()));
}

#[test]
fn compaction_turn_renders_divider_and_compacted_footer() {
    let turn = TurnRecord {
        user_query: "Compaction".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: std::time::Duration::from_millis(1500),
        reply: "## Objective\nSummarized context.".to_string(),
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
        "gpt-4o",
        80,
        76,
    );
    let text: Vec<String> = out.iter().map(line_text).collect();
    let all_text = text.join("\n");
    assert!(
        text.iter().any(|line| {
            let t = line.trim();
            t.starts_with('─') && t.contains("⋮· Compaction") && t.ends_with('─')
        }),
        "expected a centered Compaction divider, got: {all_text}"
    );
    assert!(
        !all_text.contains('│'),
        "the summary must not sit inside a bordered box: {all_text}"
    );
    for line in &out {
        for span in &line.spans {
            assert_ne!(
                span.style.fg,
                Some(yellow_warn()),
                "no span may carry the warning yellow: {all_text}"
            );
            assert_ne!(
                span.style.bg,
                Some(bg_surface()),
                "the divider and summary stay on the canvas, not a raised surface: {all_text}"
            );
        }
    }
    assert!(
        all_text.contains("Compacted ·"),
        "expected footer in {all_text}"
    );
    assert!(
        all_text.contains("Summarized context"),
        "expected markdown summary in {all_text}"
    );
}

#[test]
fn auto_compaction_checkpoint_renders_inside_process_block() {
    // A replayed auto-compaction checkpoint: lone marker turn, empty query
    // and reply. It must render inside the turn's Process collapse (visible
    // when expanded), with only the marker line — never the summary body.
    let turn = TurnRecord {
        user_query: String::new(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![TurnProcessItem::compaction("the earlier turns, folded")],
        duration: std::time::Duration::ZERO,
        reply: String::new(),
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
        "gpt-4o",
        80,
        76,
    );
    let all_text = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        all_text.contains("Process"),
        "checkpoint turn keeps a Process header: {all_text}"
    );
    assert!(
        all_text.contains("Context compacted ·"),
        "footer names the checkpoint: {all_text}"
    );
    assert!(
        !all_text.contains("the earlier turns, folded"),
        "the folded summary body never renders: {all_text}"
    );
    assert!(
        !all_text.contains("⊘"),
        "no standalone marker outside the Process block: {all_text}"
    );
    // Expanded (Ctrl+O): the marker line joins the Process block's rows.
    let expanded_turns: std::collections::HashSet<usize> = [0].into_iter().collect();
    let mut expanded_out = Vec::new();
    render_single_settled_turn(
        &mut expanded_out,
        &mut hits,
        0,
        &turn,
        None,
        false,
        true,
        None,
        &empty_set,
        &empty_set,
        &expanded_turns,
        &empty_turns,
        "Build",
        "gpt-4o",
        80,
        76,
    );
    let expanded_text = expanded_out
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        expanded_text.contains("⊘ Context compacted"),
        "expanded Process shows the marker line: {expanded_text}"
    );
    assert!(
        !expanded_text.contains("the earlier turns, folded"),
        "expanded Process still hides the folded summary: {expanded_text}"
    );
}

#[test]
fn completed_turn_renders_interleaved_thinking_prose_and_tool_cards() {
    let turn = TurnRecord {
        user_query: "what is this repo about".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![
            TurnProcessItem::thinking_with_duration("first thought", Some(1.1)),
            TurnProcessItem {
                tool_name: "list_files".to_string(),
                call_formatted: "list_files(path: \"\")".to_string(),
                result_formatted: "✔ ok".to_string(),
                diff_lines: Vec::new(),
                output: String::new(),
                output_dropped: 0,
                arguments: Some(serde_json::json!({ "path": "." })),
                duration_secs: None,
                is_error: false,
                diff_counts: None,
            },
            TurnProcessItem::thinking_with_duration("second thought", Some(2.0)),
            TurnProcessItem::assistant_text("Found it. Let me inspect."),
            TurnProcessItem {
                tool_name: "read_file".to_string(),
                call_formatted: "read_file(path: \"README.md\")".to_string(),
                result_formatted: "✔ ok".to_string(),
                diff_lines: Vec::new(),
                output: String::new(),
                output_dropped: 0,
                arguments: Some(serde_json::json!({ "path": "README.md" })),
                duration_secs: None,
                is_error: false,
                diff_counts: None,
            },
            TurnProcessItem::thinking_with_duration("final thought", Some(0.5)),
        ],
        duration: Duration::from_secs(3),
        reply: "Done".to_string(),
        command_output: false,
        stats: None,
    };

    let mut out = Vec::new();
    let mut hits = Vec::new();
    let mut expanded_thinking = HashSet::new();
    expanded_thinking.insert((0, 1));
    expanded_thinking.insert((0, 2));
    let expanded_tools = HashSet::new();
    let empty_set = HashSet::new();

    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        true,
        true,
        None,
        &expanded_thinking,
        &expanded_tools,
        &empty_set,
        &empty_set,
        84,
        80,
    );

    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    let p_think0 = joined.find("▸ Thought: 1.1s (1 line)").unwrap();
    let p_tools0 = joined.find("→ List .").unwrap();
    let p_think1 = joined.find("second thought").unwrap();
    let p_prose = joined.find("Found it. Let me inspect.").unwrap();
    let p_tools1 = joined.find("→ Read README.md").unwrap();
    let p_think2 = joined[p_tools1..]
        .find("final thought")
        .map(|rel| p_tools1 + rel)
        .unwrap();

    assert!(
        p_think0 < p_tools0
            && p_tools0 < p_think1
            && p_think1 < p_prose
            && p_prose < p_tools1
            && p_tools1 < p_think2,
        "completed turn chronological order violated:\n{joined}"
    );
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleTurnThinking(0, 0))));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleTurnTools(0, 0))));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleTurnThinking(0, 1))));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleTurnTools(0, 1))));
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleTurnThinking(0, 2))));
}

#[test]
fn completed_turn_thinking_collapses_when_process_collapsed() {
    let turn = TurnRecord {
        user_query: "hi luna".to_string(),
        reasoning: Some("hidden thought body".to_string()),
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: Duration::from_secs(2),
        reply: "Hello.".to_string(),
        command_output: false,
        stats: None,
    };
    let mut out = Vec::new();
    let mut hits = Vec::new();
    let empty: HashSet<(usize, usize)> = HashSet::new();
    let empty_turns: HashSet<usize> = HashSet::new();

    // When process_expanded = false (auto-collapse on), the whole process collapses to 1 line
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        false,
        true,
        None,
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let collapsed = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(collapsed.contains("▶ Process"), "{collapsed}");
    assert!(collapsed.contains("thought for 2.0s"), "{collapsed}");
    assert!(!collapsed.contains("hidden thought body"), "{collapsed}");

    // When process_expanded = true and auto_hide_thinking = true, thinking block is collapsed to ▸ Thought
    out.clear();
    hits.clear();
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        true,
        true,
        None,
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let expanded = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(expanded.contains("▼ Process"), "{expanded}");
    assert!(expanded.contains("▸ Thought (1 line)"), "{expanded}");
    assert!(!expanded.contains("hidden thought body"), "{expanded}");

    // When process_expanded = true and auto_hide_thinking = false, thinking body is visible
    out.clear();
    hits.clear();
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        true,
        false,
        None,
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let fully_open = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(fully_open.contains("hidden thought body"), "{fully_open}");
}

#[test]
fn block_limit_caps_thinking_and_tool_cards_at_the_setting() {
    let long_thought = (1..=15)
        .map(|i| format!("thought line {i}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let long_read = (1..=20)
        .map(|i| format!("file line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let turn = TurnRecord {
        user_query: "inspect".to_string(),
        reasoning: Some(long_thought.clone()),
        tools: Vec::new(),
        tool_items: vec![TurnProcessItem {
            tool_name: "read_file".to_string(),
            call_formatted: "read_file(path: \"src/lib.rs\")".to_string(),
            result_formatted: "✔ ok".to_string(),
            diff_lines: Vec::new(),
            output: long_read,
            output_dropped: 0,
            arguments: Some(serde_json::json!({ "path": "src/lib.rs" })),
            duration_secs: None,
            is_error: false,
            diff_counts: None,
        }],
        duration: Duration::from_secs(2),
        reply: "Done.".to_string(),
        command_output: false,
        stats: None,
    };

    let empty: HashSet<(usize, usize)> = HashSet::new();
    let empty_turns: HashSet<usize> = HashSet::new();
    let mut out = Vec::new();
    let mut hits = Vec::new();
    // With block_limit = Some(3), process_expanded = true (auto-collapse off), auto_hide_thinking = false:
    // thinking AND the collapsed tool card are both capped at 3 lines.
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        true,
        false,
        Some(3),
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let capped = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(capped.contains("thought line 1"), "{capped}");
    assert!(!capped.contains("thought line 15"), "{capped}");
    assert!(capped.contains("more lines)"), "{capped}");
    // The collapsed tool card honors the same limit: only 3 output lines show.
    assert!(capped.contains("file line 3"), "{capped}");
    assert!(!capped.contains("file line 4"), "{capped}");
    assert!(capped.contains("(17 more lines)"), "{capped}");

    // When process_expanded = false (auto-collapse on), the whole process collapses to 1 line!
    out.clear();
    hits.clear();
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        false,
        true,
        None,
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let tool_collapsed = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(tool_collapsed.contains("▶ Process"));
    assert!(tool_collapsed.contains("1 tool: read_file"));
    assert!(tool_collapsed.contains("thought for 2.0s"));
    assert!(!tool_collapsed.contains("file line 1"));
    assert!(!tool_collapsed.contains("file line 10"));

    // When process_expanded = true with no limit set, tool output keeps the
    // historical 10-line collapsed cap.
    out.clear();
    hits.clear();
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        true,
        true,
        None,
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let tool_capped = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(tool_capped.contains("▼ Process"));
    assert!(tool_capped.contains("file line 10"), "{tool_capped}");
    assert!(!tool_capped.contains("file line 11"), "{tool_capped}");
    assert!(tool_capped.contains("(10 more lines)"), "{tool_capped}");

    // Live streaming thinking: uncapped (`None`) shows all 15 lines, `Some(4)` shows newest 4.
    let snap = TuiLiveSnapshot {
        reasoning: long_thought,
        reasoning_secs: Some(1.5),
        ..Default::default()
    };
    let mut c_cache = crate::commands::chat::tui::state::LiveContentCache::default();
    let mut r_cache = crate::commands::chat::tui::state::LiveReasoningCache::default();
    let mut active_cache = Vec::new();
    let empty_live: HashSet<usize> = HashSet::new();
    out.clear();
    render_active_turn_process(
        &mut out,
        &mut hits,
        &mut c_cache,
        &mut r_cache,
        &mut active_cache,
        &snap,
        &[],
        false,
        false,
        None,
        &empty_live,
        &empty_live,
        LiveThinkingView::Tail,
        0,
        1.5,
        84,
        80,
        false,
        false, // scrolled_up
    );
    let live_uncapped = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(live_uncapped.contains("thought line 1"), "{live_uncapped}");
    assert!(live_uncapped.contains("thought line 15"), "{live_uncapped}");

    out.clear();
    render_active_turn_process(
        &mut out,
        &mut hits,
        &mut c_cache,
        &mut r_cache,
        &mut active_cache,
        &snap,
        &[],
        false,
        false,
        Some(4),
        &empty_live,
        &empty_live,
        LiveThinkingView::Tail,
        0,
        1.5,
        84,
        80,
        false,
        false, // scrolled_up
    );
    let live_capped = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(!live_capped.contains("thought line 1\n"), "{live_capped}");
    assert!(live_capped.contains("thought line 15"), "{live_capped}");

    // Steer blocks follow the same setting: a long delivered steer shows
    // only `block_limit` lines collapsed, with a more-lines footer, and
    // the full text when explicitly expanded (thinking toggle set).
    let steer_text = (1..=12)
        .map(|i| format!("steer line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let steer_turn = TurnRecord {
        user_query: "inspect".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![
            TurnProcessItem::user_message(format!("Steer: {steer_text}")),
            TurnProcessItem {
                tool_name: "read_file".to_string(),
                call_formatted: "read_file(path: \"src/lib.rs\")".to_string(),
                result_formatted: "✔ ok".to_string(),
                diff_lines: Vec::new(),
                output: "ok".to_string(),
                output_dropped: 0,
                arguments: Some(serde_json::json!({ "path": "src/lib.rs" })),
                duration_secs: None,
                is_error: false,
                diff_counts: None,
            },
        ],
        duration: Duration::from_secs(2),
        reply: "Done.".to_string(),
        command_output: false,
        stats: None,
    };
    out.clear();
    hits.clear();
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &steer_turn,
        true,
        false,
        Some(4),
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let steer_capped = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(steer_capped.contains("steer line 4"), "{steer_capped}");
    assert!(!steer_capped.contains("steer line 5"), "{steer_capped}");
    assert!(steer_capped.contains("more lines)"), "{steer_capped}");
    assert!(hits
        .iter()
        .any(|(_, t)| matches!(t, TranscriptClickTarget::ToggleTurnThinking(0, 0))));

    // Expanded via the thinking toggle: the full steer shows.
    let mut expanded_steer = HashSet::new();
    expanded_steer.insert((0, 0));
    out.clear();
    hits.clear();
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &steer_turn,
        true,
        false,
        Some(4),
        &expanded_steer,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let steer_open = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(steer_open.contains("steer line 12"), "{steer_open}");
    assert!(!steer_open.contains("steer line 5\n") || steer_open.contains("steer line 12"));
}

#[test]
fn collapsed_process_hides_mid_turn_assistant_text() {
    let turn = TurnRecord {
        user_query: "check key".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![
            TurnProcessItem::assistant_text("Searching config for key."),
            TurnProcessItem {
                tool_name: "terminal".to_string(),
                call_formatted: "$ curl example.com".to_string(),
                result_formatted: "✔ ok".to_string(),
                diff_lines: Vec::new(),
                output: "HTTP 400".to_string(),
                output_dropped: 0,
                arguments: Some(serde_json::json!({ "command": "curl example.com" })),
                duration_secs: Some(1.0),
                is_error: false,
                diff_counts: None,
            },
            TurnProcessItem::assistant_text("Checking a bogus key to compare."),
        ],
        duration: Duration::from_secs(2),
        reply: "Final answer.".to_string(),
        command_output: false,
        stats: None,
    };

    let empty: HashSet<(usize, usize)> = HashSet::new();
    let empty_turns: HashSet<usize> = HashSet::new();
    let mut out = Vec::new();
    let mut hits = Vec::new();

    // Collapsed: only the Process header renders; mid-turn narration stays folded inside it.
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        false,
        true,
        None,
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let collapsed = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(collapsed.contains("▶ Process"), "{collapsed}");
    assert!(
        !collapsed.contains("Searching config for key."),
        "{collapsed}"
    );
    assert!(
        !collapsed.contains("Checking a bogus key to compare."),
        "{collapsed}"
    );

    // Expanded: mid-turn narration renders interleaved with tool cards inside Process.
    out.clear();
    hits.clear();
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        true,
        true,
        None,
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let expanded = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(expanded.contains("▼ Process"), "{expanded}");
    assert!(expanded.contains("Searching config for key."), "{expanded}");
    assert!(
        expanded.contains("Checking a bogus key to compare."),
        "{expanded}"
    );
}

#[test]
fn subagent_finished_card_shows_arrow_title_and_four_line_preview() {
    let body = (1..=12)
        .map(|i| format!("output line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let turn = TurnRecord {
        user_query: "run subagent".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: vec![
            TurnProcessItem::subagent_finished(true, body),
            TurnProcessItem::subagent_finished(false, "boom\nsecond"),
        ],
        duration: Duration::from_secs(2),
        reply: "Done.".to_string(),
        command_output: false,
        stats: None,
    };
    let empty: HashSet<(usize, usize)> = HashSet::new();
    let empty_turns: HashSet<usize> = HashSet::new();
    let mut out = Vec::new();
    let mut hits = Vec::new();
    render_completed_turn_process(
        &mut out,
        &mut hits,
        0,
        &turn,
        true,
        false,
        Some(4),
        &empty,
        &empty,
        &empty_turns,
        &empty_turns,
        84,
        80,
    );
    let joined = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("↳ General finished"), "{joined}");
    assert!(joined.contains("output line 4"), "{joined}");
    assert!(!joined.contains("output line 5"), "{joined}");
    assert!(joined.contains("(8 more lines)"), "{joined}");
    assert!(joined.contains("↳ General failed"), "{joined}");
    assert!(joined.contains("boom"), "{joined}");
}

#[test]
fn todo_theme_accessors_resolve_from_active_palette() {
    let p = crate::commands::chat::tui::theme::palette();
    assert_eq!(todo_done(), p.todo_done);
    assert_eq!(todo_active(), p.todo_active);
    assert_eq!(todo_pending(), p.todo_pending);
    assert_eq!(
        todo_status_color(harness_core::tools::todo::TodoStatus::Done),
        todo_done()
    );
    assert_eq!(
        todo_status_color(harness_core::tools::todo::TodoStatus::InProgress),
        todo_active()
    );
    assert_eq!(
        todo_status_color(harness_core::tools::todo::TodoStatus::Pending),
        todo_pending()
    );
    assert_ne!(
        crate::commands::chat::tui::theme::DARK_PALETTE.todo_done,
        crate::commands::chat::tui::theme::DARK_PALETTE.todo_active
    );
    assert_ne!(
        crate::commands::chat::tui::theme::DARK_PALETTE.todo_active,
        crate::commands::chat::tui::theme::DARK_PALETTE.todo_pending
    );
    assert_ne!(
        crate::commands::chat::tui::theme::LIGHT_PALETTE.todo_done,
        crate::commands::chat::tui::theme::LIGHT_PALETTE.todo_active
    );
}

#[test]
fn inline_todo_cards_replay_state_hide_action_add_and_color_changes() {
    let make_item = |out: &str, args: serde_json::Value| TurnProcessItem {
        tool_name: "todo_list".to_string(),
        call_formatted: "○ write the parser (+1 more)".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: out.to_string(),
        output_dropped: 0,
        arguments: Some(args),
        duration_secs: Some(0.1),
        is_error: false,
        diff_counts: None,
    };

    let mut state = harness_core::tools::todo::TodoSnapshot::default();
    let render_card = |state: &mut harness_core::tools::todo::TodoSnapshot,
                       item: &TurnProcessItem,
                       open: bool| {
        let changed = apply_todo_call_output(state, item);
        let note = todo_action_note(item);
        let mut out = Vec::new();
        let mut hits = Vec::new();
        push_inline_todo_card(
            &mut out,
            &mut hits,
            &TranscriptClickTarget::ToggleTurnTools(0, 0),
            state,
            &changed,
            note.as_ref().map(|(s, c)| (s.as_str(), *c)),
            false,
            open,
            80,
        );
        out
    };

    // 1. `add` spawns the clean card directly — no "added N tasks:" or "action" line.
    let add_item = make_item(
        "added 3 tasks:\n[0] (pending): write the parser\n[1] (pending): test it\n[2] (pending): ship it",
        serde_json::json!({"action": "add", "tasks": ["write the parser", "test it", "ship it"]}),
    );
    let add_lines = render_card(&mut state, &add_item, false);
    let add_text = add_lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(add_text.contains("Todos"), "{add_text}");
    assert!(add_text.contains("0/3"), "{add_text}");
    assert!(add_text.contains("write the parser"), "{add_text}");
    assert!(add_text.contains("test it"), "{add_text}");
    assert!(add_text.contains("ship it"), "{add_text}");
    assert!(!add_text.contains("added 3 tasks"), "{add_text}");
    assert!(!add_text.contains("[ ]"), "{add_text}");

    // 2. `update` keeps the full list and highlights only the changed item in its status color.
    let active_item = make_item(
        "[1] in_progress test it (0/3 tasks completed)",
        serde_json::json!({"action": "update", "id": 1, "status": "in_progress"}),
    );
    let active_lines = render_card(&mut state, &active_item, false);
    let active_row = active_lines
        .iter()
        .find(|l| line_text(l).contains("test it"))
        .unwrap();
    let active_span = active_row
        .spans
        .iter()
        .find(|s| s.content.contains("test it"))
        .unwrap();
    assert_eq!(active_span.style.fg, Some(todo_active()));
    assert_eq!(active_span.style.bg, Some(bg_selection()));
    assert!(active_span.style.add_modifier.contains(Modifier::BOLD));

    let unchanged_row = active_lines
        .iter()
        .find(|l| line_text(l).contains("write the parser"))
        .unwrap();
    let unchanged_span = unchanged_row
        .spans
        .iter()
        .find(|s| s.content.contains("write the parser"))
        .unwrap();
    assert_eq!(unchanged_span.style.bg, Some(bg_surface()));
    assert!(!unchanged_span.style.add_modifier.contains(Modifier::BOLD));

    // 3. Completing the final tasks still renders the completed card inline (never vanishes).
    let _ = render_card(
        &mut state,
        &make_item(
            "[0] done write the parser (1/3 tasks completed)",
            serde_json::json!({"action": "update", "id": 0, "status": "done"}),
        ),
        false,
    );
    let _ = render_card(
        &mut state,
        &make_item(
            "[1] done test it (2/3 tasks completed)",
            serde_json::json!({"action": "update", "id": 1, "status": "done"}),
        ),
        false,
    );
    let done_lines = render_card(
        &mut state,
        &make_item(
            "[2] done ship it (3/3 tasks completed)",
            serde_json::json!({"action": "update", "id": 2, "status": "done"}),
        ),
        false,
    );
    let done_text = done_lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(done_text.contains("3/3"), "{done_text}");
    let done_row = done_lines
        .iter()
        .find(|l| line_text(l).contains("ship it"))
        .unwrap();
    let done_span = done_row
        .spans
        .iter()
        .find(|s| s.content.contains("ship it"))
        .unwrap();
    assert_eq!(done_span.style.fg, Some(todo_done()));
    assert_eq!(done_span.style.bg, Some(bg_selection()));

    // 4. `remove` drops the task and annotates the header in `red_err()`.
    let rm_lines = render_card(
        &mut state,
        &make_item(
            "removed [1] (2 tasks remaining)",
            serde_json::json!({"action": "remove", "id": 1}),
        ),
        false,
    );
    let rm_text = rm_lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rm_text.contains("removed [1]"), "{rm_text}");
    assert!(!rm_text.contains("test it"), "{rm_text}");
    let rm_tag = rm_lines[0]
        .spans
        .iter()
        .find(|s| s.content.contains("removed [1]"))
        .unwrap();
    assert_eq!(rm_tag.style.fg, Some(red_err()));

    // 5. Legacy full-list output replays cleanly and highlights only changed rows.
    let mut legacy_state = harness_core::tools::todo::TodoSnapshot::default();
    let legacy_lines = render_card(
        &mut legacy_state,
        &make_item(
            "[1] done test it (1/3 tasks completed)\n\n\
             [0] pending write the parser\n[1] done test it\n[2] pending ship it",
            serde_json::json!({"action": "update", "id": 1, "status": "done"}),
        ),
        false,
    );
    let legacy_text = legacy_lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(legacy_text.contains("1/3"), "{legacy_text}");
    assert!(legacy_text.contains("write the parser"), "{legacy_text}");
    assert!(legacy_text.contains("ship it"), "{legacy_text}");
    assert!(!legacy_text.contains("To-Do Tasks"), "{legacy_text}");

    // 6. Batch `updated N tasks:` replies fold as a delta: the untouched row
    // survives (the reply is not a full-list replacement) and every touched
    // row is highlighted checked. Fresh state: step 4 already removed #1 from
    // `state`, so this needs its own 3-item snapshot.
    let mut batch_state = harness_core::tools::todo::TodoSnapshot::default();
    let _ = render_card(
        &mut batch_state,
        &make_item(
            "added 3 tasks:\n[0] (pending): write the parser\n[1] (pending): test it\n[2] (pending): ship it",
            serde_json::json!({"action": "add", "tasks": ["write the parser", "test it", "ship it"]}),
        ),
        false,
    );
    let batch_item = make_item(
        "updated 2 tasks:\n[0] done write the parser\n[2] done ship it (2/3 tasks completed)",
        serde_json::json!({"action": "update", "updates": [
            {"id": 0, "status": "done"}, {"id": 2, "status": "done"}
        ]}),
    );
    let batch_lines = render_card(&mut batch_state, &batch_item, false);
    let batch_text = batch_lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(batch_text.contains("write the parser"), "{batch_text}");
    assert!(batch_text.contains("test it"), "{batch_text}");
    assert!(batch_text.contains("ship it"), "{batch_text}");
    assert!(!batch_text.contains("updated 2 tasks"), "{batch_text}");
    for touched in ["write the parser", "ship it"] {
        let row = batch_lines
            .iter()
            .find(|l| line_text(l).contains(touched))
            .unwrap();
        let span = row
            .spans
            .iter()
            .find(|s| s.content.contains(touched))
            .unwrap();
        assert_eq!(span.style.bg, Some(bg_selection()), "{batch_text}");
        assert_eq!(span.style.fg, Some(todo_done()), "{batch_text}");
    }
    let untouched = batch_lines
        .iter()
        .find(|l| line_text(l).contains("test it"))
        .unwrap();
    let untouched_span = untouched
        .spans
        .iter()
        .find(|s| s.content.contains("test it"))
        .unwrap();
    assert_eq!(untouched_span.style.bg, Some(bg_surface()), "{batch_text}");

    // Header icon helper still avoids double-prefixing "✓ " for error/running headers.
    let (glyphed_prefix, glyphed_body) = format_opencode_tool_header(
        "todo_list",
        Some(&serde_json::json!({"action": "update", "id": 1, "status": "done"})),
        Some("✔ #1 test it"),
    );
    assert_eq!(glyphed_prefix, "");
    assert_eq!(glyphed_body, "✔ #1 test it");
    let (add_prefix, _) = format_opencode_tool_header(
        "todo_list",
        Some(&serde_json::json!({"action": "add", "text": "x"})),
        Some("add x"),
    );
    assert_eq!(add_prefix, "○ ");
    let (rm_prefix, _) = format_opencode_tool_header(
        "todo_list",
        Some(&serde_json::json!({"action": "remove", "id": 1})),
        Some("remove #1"),
    );
    assert_eq!(rm_prefix, "✖ ");
}

#[test]
fn composer_line_highlights_image_and_pasted_tokens() {
    let spans = styled_composer_line_spans("fix [Image 1] and [Pasted ~12 lines] now");
    assert_eq!(spans.len(), 5);
    assert_eq!(spans[0].content, "fix ");
    assert_eq!(spans[1].content, "[Image 1]");
    assert_eq!(spans[1].style.fg, Some(accent_coral()));
    assert_eq!(spans[2].content, " and ");
    assert_eq!(spans[3].content, "[Pasted ~12 lines]");
    assert_eq!(spans[3].style.fg, Some(yellow_warn()));
    assert_eq!(spans[4].content, " now");
}

#[test]
fn ensure_settled_transcript_caches_and_appends_incrementally() {
    let (picker_tx, picker_rx) = tokio::sync::mpsc::unbounded_channel();
    let (session_load_tx, session_load_rx) = tokio::sync::mpsc::unbounded_channel();
    let (approval_reply_tx, approval_reply_rx) = tokio::sync::mpsc::unbounded_channel();
    let (voice_tx, voice_rx) = tokio::sync::mpsc::unbounded_channel();
    let (tabs_refresh_tx, tabs_refresh_rx) = tokio::sync::mpsc::unbounded_channel();
    let (subagent_refresh_tx, subagent_refresh_rx) = tokio::sync::mpsc::unbounded_channel();
    let (history_load_tx, history_load_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut st = TuiState {
        deferred_commands: std::collections::VecDeque::new(),
        settle_replay: None,
        turns: vec![TurnRecord {
            user_query: "turn one".to_string(),
            reasoning: None,
            tools: Vec::new(),
            tool_items: Vec::new(),
            duration: Duration::from_secs(1),
            reply: "reply one".to_string(),
            command_output: false,
            stats: None,
        }],
        turn_meta: vec![TurnMeta {
            mode: "Build".to_string(),
            model: "gpt-4".to_string(),
            output_tokens: Some(10),
            stats: None,
        }],
        process_expanded: false,
        auto_hide_thinking: true,
        block_limit: None,
        expanded_thinking: HashSet::new(),
        expanded_tools: HashSet::new(),
        expanded_turns: HashSet::new(),
        collapsed_turns: HashSet::new(),
        expanded_live_thinking: HashSet::new(),
        expanded_live_tools: HashSet::new(),
        live_thinking_view: LiveThinkingView::Tail,
        reasoning_effort: None,
        pending_model_choice: None,
        pending_subagent_choice: None,
        mode: crate::commands::chat::tui::state::AgentMode::Default,
        composer: crate::commands::chat::tui::state::ComposerState::default(),
        tabs: Vec::new(),
        total_sessions_count: 1,
        hit_boxes: Vec::new(),
        transcript_hit_boxes: Vec::new(),
        composer_hit_boxes: Vec::new(),
        hint_hit_boxes: Vec::new(),
        hover_hit_boxes: Vec::new(),
        pointer: None,
        last_click: None,
        click_count: 0,
        modal_rect: None,
        composer_area: (0, 0, 0, 0),
        composer_input_area: (0, 0, 0, 0),
        composer_scroll_off: 0,
        composer_selection: None,
        transcript_area: (0, 0, 0, 0),
        transcript_start: 0,
        transcript_visible_text: Vec::new(),
        selection: None,
        pending_transcript_click: None,
        selection_notice: None,
        scroll_from_bottom: 0,
        scroll_anchor_top: None,
        max_scroll: 0,
        modal: ActiveModal::None,
        slash_popup: crate::commands::chat::tui::state::SlashPopupState::default(),
        queue: std::collections::VecDeque::new(),
        decision_gate: None,
        current_cancel: tokio_util::sync::CancellationToken::new(),
        active_turn: None,
        active_goal: None,
        active_work: None,
        work_wake_at: None,
        current_query: String::new(),
        turn_start: std::time::Instant::now(),
        quota_refreshed_at: std::time::Instant::now(),
        idle_pass: crate::commands::chat::helpers::IdleMemoryPass::new(1),
        pending_job_turn: None,
        pending_delegate_turn: None,
        last_watchdog_sweep: None,
        watchdog_known_jobs: std::collections::HashSet::new(),
        watchdog_known_subs: std::collections::HashSet::new(),
        pending_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        history_path: None,
        ctrl_c_armed: None,
        esc_armed: None,
        spinner_tick: 0,
        cwd_label: "/workspace".to_string(),
        session_pinned_skills: Vec::new(),
        startup_session_name: None,
        version: "0.1.8".to_string(),
        update_status: None,
        last_rendered_rect: (100, 30),
        provider_items: Vec::new(),
        picker_loading: None,
        picker_tx,
        picker_rx,
        tabs_refresh_tx,
        tabs_refresh_rx,
        subagent_refresh_tx,
        subagent_refresh_rx,
        subagent_refresh_in_flight: false,
        subagent_refresh_queued: false,
        history_load_tx,
        history_load_rx,
        startup_history_seed_len: 0,
        session_switching: None,
        session_load_tx,
        session_load_rx,
        approval_reply_tx,
        approval_reply_rx,
        voice_active: false,
        voice_cancel: None,
        voice_speech_queue: crate::commands::voice::VoiceSpeechQueue::new(),
        voice_is_playing: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        voice_speaking_detected: false,
        voice_transcribing: false,
        voice_audio_level: 0.0,
        voice_auto_send: true,
        voice_pending_autosend_at: None,
        voice_stream_offset: 0,
        voice_stream_in_code: false,
        voice_spoken_any: false,
        voice_ack_sent: false,
        voice_reply_cancel: None,
        voice_tx,
        voice_rx,
        settled_cache: crate::commands::chat::tui::state::SettledTranscriptCache::default(),
        subagent_inspector_cache:
            crate::commands::chat::tui::state::SubagentInspectorCache::default(),
        team_grid: None,
        subagent_inspector_revision: 0,
        live_content_cache: crate::commands::chat::tui::state::LiveContentCache::default(),
        live_reasoning_cache: crate::commands::chat::tui::state::LiveReasoningCache::default(),
        template_agent: {
            let tmp = tempfile::tempdir().unwrap();
            let memory = std::sync::Arc::new(harness_memory::MemoryEngineKind::Sqlite(
                harness_memory::SqliteMemoryEngine::in_memory().unwrap(),
            ));
            let notes = std::sync::Arc::new(
                harness_notes::FileNotesEngine::new(tmp.path().join("notes"), None).unwrap(),
            );
            let registry = std::sync::Arc::new(harness_core::DefaultToolRegistry::new());
            let creds = harness_providers::CredentialManager::new(None).unwrap();
            let discovery = std::sync::Arc::new(harness_providers::ModelDiscovery::new(
                None,
                0,
                Default::default(),
            ));
            let provider = std::sync::Arc::new(
                harness_providers::GenericProviderClient::new(
                    "openai".to_string(),
                    "gpt-4o".to_string(),
                    creds,
                    discovery,
                    None,
                )
                .unwrap(),
            );
            std::sync::Arc::new(harness_core::Agent::new(
                provider,
                memory,
                notes,
                registry,
                harness_core::AgentConfig::default(),
            ))
        },
        background_sessions: std::collections::HashMap::new(),
        pending_modals: std::collections::VecDeque::new(),
        orphan_pending_modals: std::collections::HashMap::new(),
        orchestrator_draft: None,
        model_runs: Default::default(),
        active_orchestrator: None,
        phase: crate::commands::chat::tui::actions::orchestrator::Phase::Planner,
        handoff_streak: 0,
        memory_project_filter: None,
        compacted_added: 0,
        compacted_deleted: 0,
        session_max_added: 0,
        session_max_deleted: 0,
        diff_anim_from_added: 0,
        diff_anim_from_deleted: 0,
        diff_anim_target_added: 0,
        diff_anim_target_deleted: 0,
        diff_anim_start: None,
        active_item_cache: Vec::new(),
        diff_cache_fingerprint: 0,
        diff_cache_added: 0,
        diff_cache_deleted: 0,
        diff_cache_valid: false,
        session_lock: None,
        web_bridge: None,
        remote_turn_active: false,
        remote_event_rx: None,
        todo_diff: crate::commands::chat::tui::state::TodoDiffState::default(),
    };

    let in_flight = Vec::new();
    let info = FooterInfo {
        provider: "openai",
        model: "gpt-4",
        reasoning_effort: None,

        approval_level: harness_core::ApprovalLevel::Ask,
        bypass_armed: None,
        session_id: "s1",
        in_flight_tools: &in_flight,
        features: Default::default(),
    };

    ensure_settled_transcript(&mut st, &info, 84, 80);
    assert_eq!(st.settled_cache.turns_len, 1);
    let initial_lines_len = st.settled_cache.lines.len();
    assert!(initial_lines_len > 0);

    // A second call with identical state does not rebuild lines
    ensure_settled_transcript(&mut st, &info, 84, 80);
    assert_eq!(st.settled_cache.lines.len(), initial_lines_len);

    // Appending turn two incrementally adds only the second turn's lines
    st.turns.push(TurnRecord {
        user_query: "turn two".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: Duration::from_secs(2),
        reply: "reply two".to_string(),
        command_output: false,
        stats: None,
    });
    st.turn_meta.push(TurnMeta {
        mode: "Build".to_string(),
        model: "gpt-4".to_string(),
        output_tokens: Some(20),
        stats: None,
    });

    ensure_settled_transcript(&mut st, &info, 84, 80);
    assert_eq!(st.settled_cache.turns_len, 2);
    assert!(st.settled_cache.lines.len() > initial_lines_len);

    // Invalidating from the second turn (the subagent elapsed-text path) keeps the first
    // turn's cached lines untouched and re-renders only from there.
    let first_turn_lines: Vec<String> = st.settled_cache.lines[..initial_lines_len]
        .iter()
        .map(line_text)
        .collect();
    st.turns[1].reply = "reply two updated".to_string();
    st.settled_cache.invalidate_from_turn(1);
    assert_eq!(st.settled_cache.turns_len, 1);
    assert_eq!(st.settled_cache.lines.len(), initial_lines_len);
    ensure_settled_transcript(&mut st, &info, 84, 80);
    assert_eq!(st.settled_cache.turns_len, 2);
    let kept: Vec<String> = st.settled_cache.lines[..initial_lines_len]
        .iter()
        .map(line_text)
        .collect();
    assert_eq!(kept, first_turn_lines);
    let all: Vec<String> = st.settled_cache.lines.iter().map(line_text).collect();
    assert!(
        all.iter().any(|l| l.contains("reply two updated")),
        "updated turn must be re-rendered: {all:?}"
    );
}

fn pty_pane(title: &str, lines: &[&str]) -> TuiPtyPane {
    TuiPtyPane {
        title: title.to_string(),
        lines: lines.iter().map(|line| line.to_string()).collect(),
        running: true,
        idle_secs: 0,
    }
}

#[test]
fn pty_pane_hides_on_a_small_transcript_but_survives_half_screen() {
    let narrow = Rect {
        x: 0,
        y: 1,
        width: PTY_PANE_MIN_TRANSCRIPT_WIDTH - 1,
        height: 30,
    };
    assert!(pty_pane_rect(narrow).is_none());

    let short = Rect {
        x: 0,
        y: 1,
        width: 120,
        height: PTY_PANE_MIN_TRANSCRIPT_HEIGHT - 1,
    };
    assert!(pty_pane_rect(short).is_none());

    // Half of a roomy 176-column window is still wide enough for the overlay.
    let half = Rect {
        x: 0,
        y: 1,
        width: 84,
        height: 24,
    };
    let pane = pty_pane_rect(half).expect("half screen is still enough");
    assert_eq!(pane.width, PTY_PANE_MIN_WIDTH);
    assert_eq!(pane.height, PTY_PANE_ROWS);
    assert_eq!(pane.x + pane.width, half.width);
}

#[test]
fn pty_pane_draws_its_title_and_screen() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let backend = TestBackend::new(60, 12);
    let mut terminal = Terminal::new(backend).unwrap();
    let pane = pty_pane(
        "start · chat",
        &[
            "Compiling harness-cli v0.1.8",
            "Finished `dev` profile [unoptimized]",
        ],
    );

    terminal
        .draw(|frame| {
            let area = frame.area();
            render_pty_pane(frame, area, &pane);
        })
        .unwrap();

    let buffer = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }

    assert!(
        text.contains("pty · start · chat"),
        "the pane names the session:\n{text}"
    );
    assert!(
        text.contains("Compiling harness-cli"),
        "the pane shows the reported screen:\n{text}"
    );
    assert!(
        text.contains("Finished `dev` profile"),
        "the newest lines are drawn:\n{text}"
    );
    assert!(
        text.contains("running"),
        "the pane says the session is still live:\n{text}"
    );
}

#[test]
fn strip_terminal_indent_removes_common_padding() {
    let lines = vec![
        "                       ┃".to_string(),
        "                       ┃  Ask anything…".to_string(),
        "                       ┃  Build auto".to_string(),
    ];
    let stripped = strip_terminal_indent(&lines);
    assert_eq!(stripped[0], "┃");
    assert_eq!(stripped[1], "┃  Ask anything…");
    assert_eq!(stripped[2], "┃  Build auto");
}

#[test]
fn pty_pane_caps_width_on_very_wide_windows() {
    let wide = Rect {
        x: 0,
        y: 1,
        width: 320,
        height: 40,
    };
    let pane = pty_pane_rect(wide).expect("pane");
    assert_eq!(
        pane.width, PTY_PANE_MAX_WIDTH,
        "a wide window caps the terminal width cleanly"
    );
    assert_eq!(pane.height, PTY_PANE_ROWS);
    assert_eq!(pane.x + pane.width, wide.width);
}

#[test]
fn selection_highlight_keeps_text_and_splits_spans() {
    let line = Line::from(vec![
        Span::styled("abc", Style::default().fg(Color::Red)),
        Span::styled("def", Style::default().fg(Color::Green)),
    ]);
    let highlighted = highlight_line_selection(line, 1, 5);

    assert_eq!(line_text(&highlighted), "abcdef");
    let selected: String = highlighted
        .spans
        .iter()
        .filter(|span| span.style.bg == Some(bg_selection()))
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(selected, "bcde");
    // Original foreground colours survive the split.
    assert!(highlighted
        .spans
        .iter()
        .any(|span| span.content.contains('a') && span.style.fg == Some(Color::Red)));
}

#[test]
fn selection_highlight_selects_wide_glyphs_whole() {
    let line = Line::from("a中b");
    let highlighted = highlight_line_selection(line, 1, 2);
    let selected: String = highlighted
        .spans
        .iter()
        .filter(|span| span.style.bg == Some(bg_selection()))
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(selected, "中");
}

#[test]
fn tool_cards_in_box_truncate_to_ten_lines_and_expand_on_click() {
    let lines_20 = (1..=20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let item = TurnProcessItem {
        tool_name: "terminal".to_string(),
        call_formatted: "cargo check".to_string(),
        result_formatted: "✔ ok".to_string(),
        diff_lines: Vec::new(),
        output: lines_20,
        output_dropped: 0,
        arguments: Some(serde_json::json!({ "command": "cargo check" })),
        duration_secs: Some(1.0),
        is_error: false,
        diff_counts: None,
    };

    // When closed (open = false)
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
    assert!(joined_closed.contains("line 1"), "starts from head");
    assert!(joined_closed.contains("line 10"), "shows 10th line");
    assert!(!joined_closed.contains("line 11"), "line 11 is truncated");
    assert!(
        joined_closed.contains("(10 more lines)"),
        "shows bottom more lines indicator"
    );

    // When opened (open = true)
    let mut out_opened = Vec::new();
    let mut hits_opened = Vec::new();
    push_completed_tool_card(
        &mut out_opened,
        &mut hits_opened,
        &item,
        true,
        TranscriptClickTarget::ToggleTurnTools(0, 0),
        None,
        80,
        76,
        None,
    );
    let joined_opened = out_opened
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined_opened.contains("line 1"));
    assert!(
        joined_opened.contains("line 20"),
        "all 20 lines displayed when opened"
    );
    assert!(
        !joined_opened.contains("more lines"),
        "no remaining lines indicator"
    );
}

#[test]
fn push_card_row_clamps_content_to_width() {
    let mut out = Vec::new();
    let spans = vec![Span::raw(
        "\tlong_text_with_tabs\t\t\t\t\tthat_is_very_long",
    )];
    push_card_row(&mut out, None, None, Color::Blue, 40, spans);
    assert_eq!(out.len(), 1);
    let row_w = out[0]
        .spans
        .iter()
        .map(|s| s.content.width())
        .sum::<usize>();
    assert!(row_w <= 40, "row width {row_w} exceeded 40");
    assert!(
        !out[0].spans.iter().any(|s| s.content.contains('\t')),
        "row contains tab"
    );
}

#[test]
fn push_user_card_never_exceeds_width_with_tabs() {
    let mut out = Vec::new();
    let query = "Fix this:\n\t\tfoo\tbar\tbaz\tqux\tvery_long_variable_name_here";
    push_user_card(&mut out, query, 32, 28);
    for line in &out {
        let row_w = line.spans.iter().map(|s| s.content.width()).sum::<usize>();
        assert!(
            row_w <= 32,
            "user card row width {row_w} exceeded width 32: {line:?}"
        );
        assert!(
            !line.spans.iter().any(|s| s.content.contains('\t')),
            "user card row contains unexpanded tab"
        );
    }
}

#[test]
fn tool_output_with_tabs_and_diffs_never_exceeds_width() {
    let item = TurnProcessItem {
        tool_name: "terminal".to_string(),
        call_formatted: "gh run view\t23908298717\t--log".to_string(),
        result_formatted: "✔ ok\tcompleted".to_string(),
        diff_lines: vec![
            "+\treturn\t\ttrue;".to_string(),
            "-\treturn\t\tfalse;".to_string(),
        ],
        output: "\tJob\t123\tsuccess\n\tStep\tbuild\tpassed\r\n\tStep\ttest\tpassed".to_string(),
        output_dropped: 0,
        arguments: None,
        duration_secs: Some(0.5),
        is_error: false,
        diff_counts: None,
    };

    let mut out = Vec::new();
    let mut hits = Vec::new();
    push_completed_tool_card(
        &mut out,
        &mut hits,
        &item,
        true,
        TranscriptClickTarget::ToggleTurnTools(0, 0),
        None,
        60,
        56,
        None,
    );

    for line in &out {
        let row_w = line.spans.iter().map(|s| s.content.width()).sum::<usize>();
        assert!(
            row_w <= 60,
            "tool card row width {row_w} exceeded 60: {line:?}"
        );
        assert!(
            !line.spans.iter().any(|s| s.content.contains('\t')),
            "tool card line contains unexpanded tab"
        );
        assert!(
            !line.spans.iter().any(|s| s.content.contains('\r')),
            "tool card line contains carriage return"
        );
    }
}

#[test]
fn conversation_uses_full_terminal_width_edge_to_edge() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut st = super::test_dummy_tui_state();
    st.turns.push(TurnRecord {
        user_query: "hello".to_string(),
        reasoning: None,
        tools: Vec::new(),
        tool_items: Vec::new(),
        duration: Duration::from_secs(1),
        reply: "world".to_string(),
        command_output: false,
        stats: None,
    });
    st.turn_meta.push(TurnMeta {
        mode: "Build".to_string(),
        model: "gpt-4".to_string(),
        output_tokens: Some(10),
        stats: None,
    });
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
    let (w, h) = (100u16, 32u16);
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| draw(f, &mut st, &snap, &info)).unwrap();

    let buf = terminal.backend().buffer();
    let rows: Vec<String> = (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
        .collect();

    // The card rail (user card and composer alike) sits in column 0: the
    // conversation column is not inset from the left edge any more.
    let bar_row = rows
        .iter()
        .find(|r| r.contains('▎'))
        .expect("card rail row");
    assert_eq!(
        bar_row.find('▎'),
        Some(0),
        "card rail must start at the left edge:\n{bar_row}"
    );

    // The hint row reaches the right edge: its right-hand text ends in the
    // last column instead of stopping short of it.
    let hint_row = rows
        .iter()
        .find(|r| r.contains("ctrl+p"))
        .expect("hint row");
    assert_eq!(
        hint_row.trim_end().chars().count(),
        w as usize,
        "hint row must reach the right edge:\n{hint_row}"
    );
}

#[test]
fn landing_uses_full_terminal_width_edge_to_edge() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut st = super::test_dummy_tui_state();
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
    let (w, h) = (100u16, 32u16);
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| draw(f, &mut st, &snap, &info)).unwrap();

    let buf = terminal.backend().buffer();
    let rows: Vec<String> = (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
        .collect();

    // The landing composer card spans the full terminal: its accent rail sits
    // in column 0 and its card surface reaches the last column, instead of
    // being clamped to a centered 84-column column.
    let card_y = rows
        .iter()
        .position(|r| r.starts_with('▎'))
        .expect("landing composer card row") as u16;
    assert_eq!(buf[(0, card_y)].symbol(), "▎");
    assert_eq!(
        buf[(w - 1, card_y)].bg,
        bg_surface(),
        "composer card surface must reach the right edge:\n{}",
        rows[card_y as usize]
    );

    // The hint row reaches the right edge as well.
    let hint_row = rows
        .iter()
        .find(|r| r.contains("ctrl+p"))
        .expect("hint row");
    assert_eq!(
        hint_row.trim_end().chars().count(),
        w as usize,
        "hint row must reach the right edge:\n{hint_row}"
    );
}
