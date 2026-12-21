//! What the chat remembers between sessions: prompt history, and the terminal state to restore.
use super::keys;
use super::render::TurnRecord;

/// Puts the terminal's key reporting back the way it was found, however the chat ends.
pub(super) struct KittyKeyboardGuard;

impl Drop for KittyKeyboardGuard {
    fn drop(&mut self) {
        keys::disable_kitty_keyboard();
    }
}

/// Wipe the terminal on session exit, so only the shell prompt remains.
/// Cosmetic: a failure to write is ignored on purpose (see `commands::clear_screen`).
pub(crate) fn clear_on_exit() {
    crate::commands::clear_screen();
}

pub(super) fn load_prompt_history(
    path: Option<&std::path::Path>,
    initial_turns: &[TurnRecord],
) -> Vec<String> {
    let seed_turns = prompt_history_from_turns(initial_turns);
    let mut prompts = seed_turns.clone();
    let file_entries = prompt_history_file_entries(path);
    merge_prompt_history_file(
        &mut prompts,
        &file_entries,
        &seed_turns,
        seed_turns.len(),
        |_| {},
    );
    prompts
}

/// The cross-session `history.txt` entries, trimmed and consecutive-deduped,
/// as the synchronous loader reads them. Deferred startup reads these on a
/// blocking thread and merges them ahead of the turn-derived seed.
pub(super) fn prompt_history_file_entries(path: Option<&std::path::Path>) -> Vec<String> {
    let mut entries = Vec::new();
    if let Some(p) = path {
        if let Ok(content) = std::fs::read_to_string(p) {
            for line in content.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty()
                    && entries
                        .last()
                        .map(|s: &String| s != trimmed)
                        .unwrap_or(true)
                {
                    entries.push(trimmed.to_string());
                }
            }
        }
    }
    entries
}

/// Prompt history derivable without touching disk: the replayed session's own queries,
/// in order, with the same trimming and consecutive-dedupe `load_prompt_history` applies
/// to the file half. Seeding startup from this alone lets the first frame draw before
/// `history.txt` is read; the file half merges in afterwards (see
/// [`merge_prompt_history_file`]).
pub(super) fn prompt_history_from_turns(initial_turns: &[TurnRecord]) -> Vec<String> {
    let mut prompts = Vec::new();
    for turn in initial_turns {
        let q = turn.user_query.trim();
        if !q.is_empty() && !q.starts_with('•') && prompts.last().map(|s| s != q).unwrap_or(true)
        {
            prompts.push(q.to_string());
        }
    }
    prompts
}

/// Merge history-file entries ahead of a turn-seeded `seed`, exactly as the
/// synchronous `load_prompt_history` built them: file entries first, then turn
/// queries, consecutive duplicates collapsed. `seed` is replaced in place.
///
/// Entries appended to `seed` after startup (beyond `seed_turns_len`, the
/// turn-derived prefix length) survive at the tail. `on_inserted` is called
/// once with the number of file entries inserted before the turn-derived
/// entries; when the turn-derived prefix and the file tail share an entry,
/// that entry is dropped from the prefix.
pub(super) fn merge_prompt_history_file(
    seed: &mut Vec<String>,
    file_entries: &[String],
    seed_turns: &[String],
    seed_turns_len: usize,
    mut on_inserted: impl FnMut(usize),
) {
    let mut merged: Vec<String> = Vec::with_capacity(file_entries.len() + seed.len());
    for entry in file_entries {
        if merged.last().map(|s: &String| s != entry).unwrap_or(true) {
            merged.push(entry.clone());
        }
    }
    on_inserted(merged.len());
    for turn_prompt in seed_turns {
        if merged.last().map(|s| s != turn_prompt).unwrap_or(true) {
            merged.push(turn_prompt.clone());
        }
    }
    // Entries typed during the deferral window sit at the seed's tail beyond the
    // turn-derived prefix; keep any the file+turns merge does not already end with.
    let extra_start = seed_turns_len.min(seed.len());
    for extra in seed.iter().skip(extra_start) {
        if merged.last().map(|s| s != extra).unwrap_or(true) {
            merged.push(extra.clone());
        }
    }
    *seed = merged;
}

/// Adjust a history cursor after [`merge_prompt_history_file`] replaced `seed`:
/// file entries were inserted ahead of the turn-derived entries, so a cursor that
/// pointed at a turn-derived entry shifts by the inserted count; a cursor on a
/// post-startup entry keeps pointing at the same string. Clamped into range.
pub(super) fn adjust_history_cursor(
    cursor: Option<usize>,
    inserted_before_turns: usize,
    turn_seed_len: usize,
    new_len: usize,
) -> Option<usize> {
    cursor.map(|idx| {
        let shifted = if idx < turn_seed_len {
            idx + inserted_before_turns
        } else {
            idx
        };
        shifted.min(new_len.saturating_sub(1))
    })
}

pub(super) fn append_prompt_history(path: Option<&std::path::Path>, prompt: &str) {
    if let Some(p) = path {
        use std::io::Write;
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
        {
            let _ = writeln!(file, "{}", prompt);
        }
    }
}
