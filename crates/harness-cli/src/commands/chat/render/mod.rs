//! Pure rendering for the interactive transcript: how one tool call, one tool result, one
//! reasoning line and one activity line are turned into terminal text.
//!
//! Everything here is a function of its arguments — no terminal handles, no cursor movement, no
//! locks — so the transcript's appearance can be asserted in tests without a pty.

#[cfg(test)]
use colored::Colorize;
#[cfg(test)]
use harness_core::{ApprovalRequest, Role, StoredMessage};
#[cfg(test)]
use std::time::Duration;

mod blocks;
mod diff;
mod human_output;
mod landing;
mod notices;
mod paths;
mod results;
mod tools;
mod transcript;

/// Re-exports keep every item reachable as `crate::commands::chat::render::X`; some are only
/// called from outside the binary's own paths, hence the unused-import allowance.
#[allow(unused_imports)]
pub use blocks::{
    activity_line, compaction_line, needs_separator, reasoning_rows, right_aligned_user_message,
    truncate_to_cells, truncate_visible, user_block_width, wrap_rows, OutputBlockKind,
    COMPACTION_SPIN_HOLD, LIVE_CALL_MIN_CHARS, LUNA_LABEL, MAX_INLINE_RESULT_LINES,
    MAX_TOOL_ARG_CHARS, MAX_TOOL_RESULT_CHARS, MIN_COMPACTION_LABEL_CELLS, USER_BLOCK_MIN_CHARS,
    USER_BLOCK_PERCENT,
};
#[allow(unused_imports)]
pub use diff::{
    count_diff_lines, extract_patch_diff, extract_tool_diff, extract_write_diff, format_patch_diff,
    format_unified_diff, is_diff_or_write_tool, item_diff_counts, turn_diff_counts,
};
pub(crate) use human_output::format_human_output;
#[allow(unused_imports)]
pub use landing::{
    landing_rows, landing_star_positions, landing_star_rows, LANDING_FALL_FRAMES, LANDING_STAR,
    LANDING_STARS, LANDING_TRAIL, LANDING_TRAIL_CELLS, PROMPT,
};
#[allow(unused_imports)]
pub use notices::{
    background_job_resume_prompt, background_subagent_resume_prompt, format_delegate_notification,
    format_elapsed_secs, format_job_command, format_job_notification, format_job_system_message,
    format_subagent_system_message, interrupted_message_resume_prompt,
    BACKGROUND_JOB_RESUME_PREFIX, BACKGROUND_SUBAGENT_RESUME_PREFIX,
};
#[allow(unused_imports)]
pub use paths::{shorten_path, shorten_paths_in_text};
#[allow(unused_imports)]
pub use results::{
    format_approval_verdict, format_live_tool_output, format_process_header,
    format_process_header_for_width, format_tool_result, format_tool_result_for,
    process_header_parts,
};
pub use tools::{format_tool_call, is_pty_tool, tool_activity_detail};
#[allow(unused_imports)]
pub use transcript::{
    bounded_tool_output_for, clean_user_query_for_transcript, format_footer_duration,
    format_turn_footer, has_verdict, humanize_footer_tokens, is_non_tool_event,
    parse_turns_from_history, render_all_turns, render_transcript, render_turn_lines,
    reply_for_display, turn_footer_parts, FooterPart, TurnProcessItem, TurnRecord, TurnStats,
};

/// Helpers the rendering tests reach through the facade. They are internal to the module, so
/// they are re-exported at crate scope rather than widening the public API.
#[cfg(test)]
pub(crate) use blocks::SPINNER_FRAMES;
#[cfg(test)]
pub(crate) use landing::{
    can_host_star, overlay_stars, LANDING_COMPACT_MIN_WIDTH, LANDING_FULL_MIN_WIDTH,
    LANDING_LEFT_MARGIN, LANDING_MOON, LANDING_MOON_MIN_WIDTH, LANDING_TITLE,
};
#[cfg(test)]
pub(crate) use transcript::MAX_RETAINED_OUTPUT_LINES;

#[cfg(test)]
mod tests;
