# To-Do List View and Changed-Item Coloring Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace Luna TUI's muted delta-only/checklist todo display with a clean, collapsible live to-do list backed by the existing `TodoSnapshot` that omits checkbox clutter and clearly colors task statuses and newly changed/updated items using centralized theme tokens (while keeping core `todo_list` tool replies delta-only).

**Architecture:** `harness-core` already persists the authoritative per-session todo list to disk and returns delta-only strings to the LLM; `ChatUi` already exposes `todo_snapshot` and `todo_collapsed` inside `TuiLiveSnapshot`. We re-expose the existing (currently unused) `todo_done`/`todo_active`/`todo_pending` palette tokens in `theme.rs`, track snapshot diffs in `TuiState` to identify added/updated task IDs per session, render a bounded collapsible to-do list strip above the composer separate from `MAX_CHROME_ROWS`, color `todo_list` transcript delta rows by status/action, and re-wire `/todo`, `Ctrl+Shift+O`, and the command palette toggle to `todo_collapsed`.

**Tech Stack:** Rust (`ratatui`, `unicode-width`, `colored`), Cargo workspace (`harness-cli`, `harness-core` unchanged in LLM contract).

**Spec:** User request (2026-12-29): *"in luna harness instead of showing this checklist for to-do, actually just show the to-do list and color the changed or updated to-do item/s properly, give me a plan"*

## Current State Summary

- `crates/harness-core/src/tools/todo.rs`: Mutating actions (`add`, `update`, `remove`, `clear_done`, `clear`) return **delta-only** text (since commit `9d480bfa`) so large lists do not bloat model context (~4.5k tokens/update on ~140 items). **Keep this as-is.**
- `crates/harness-cli/src/commands/chat/todo.rs`: `refresh_panel` reads the full `TodoSnapshot` from `todo_scope.path()` and updates `ChatUi::set_todo_panel` → `TuiLiveSnapshot.todo_snapshot`. When all tasks are done, it drops the panel and removes the file.
- `crates/harness-cli/src/commands/chat/ui/chrome.rs:59-61`: `todo_panel_rows()` is stubbed to return `Vec::new()`.
- `crates/harness-cli/src/commands/chat/tui/render/cards.rs:3126-3133, 3707-3719, 3847-3905`: `todo_list` cards show a hardcoded `"✓ "` header prefix and a single all-`text_muted()` delta line (`push_todo_delta_row`). `build_chrome_lines` (`cards.rs:521`) ignores `snap.todo_snapshot`.
- `crates/harness-cli/src/commands/chat/tui/theme.rs:60-63`: `ThemePalette` defines `todo_done`, `todo_active`, and `todo_pending` across all palettes (and `appearance.rs:234-236` supports user overrides), but no public accessor functions exist.
- `crates/harness-cli/src/commands/chat/tui/input/keys.rs:177-215`: `Ctrl+Shift+O` is a no-op; `Ctrl+T` opens the team grid while `catalog.rs:261`, `palette.rs:44-47`, and `modals.rs:1627` still claim `Ctrl+T` toggles the todo panel.
- `crates/harness-cli/src/commands/chat/commands/dispatch/ui.rs:26-33`: `/todo` emits a stale message instead of toggling the list.

## Global Constraints

- Do **not** revert `crates/harness-core/src/tools/todo.rs` to return the full list on mutating actions; LLM context must stay delta-only.
- All colors resolve through `crates/harness-cli/src/commands/chat/tui/theme.rs` — no hardcoded `Color::Rgb` in views or renderers (`agents.md` §1).
- No magic numbers — row caps and highlight durations must be named constants (`agents.md` §1).
- All TUI row widths/truncation measure display cells (`unicode_width::UnicodeWidthStr::width()` / `truncate_str`), never `chars().count()`.
- No `[ ]` / `[✓]` checkbox framing or `"To-Do Tasks - [ ] X/Y done"` header copy; render a clean list using `TodoStatus::glyph()` (`○`, `▸`, `✔`).
- Every shipped commit increments `[workspace.package] version` patch in `Cargo.toml` (`0.4.33` → `0.4.34`) (`agents.md` §4).
- Stay targeted with local verification (`cargo test -p harness-cli <filter>`).

## Review Focus

1. **Session switching**: Switching to another session that already has open todos must replace `last_snapshot` without falsely coloring every item as newly changed.
2. **All-done / empty retirement**: When `snap.todo_snapshot` transitions to `None` (all tasks done or cleared), the list panel disappears cleanly and `TodoDiffState` clears so the next list starts fresh.
3. **Large lists (> `MAX_TODO_PANEL_ROWS`)**: A 100+ item list must stay bounded in height (never swallowing the transcript), anchor the visible window on the changed/updated item(s) (falling back to first `in_progress`, then first `pending`), and show a `… N more` indicator.
4. **Wide/Unicode text & narrow terminals**: Task text with CJK/emoji characters or narrow widths (e.g. 40 cols) must truncate cleanly by cell width without overflowing the panel rect.
5. **Non-mutating or error `todo_list` calls**: `todo_list` errors must keep `red_err()` styling; `add`/`remove`/`in_progress` headers must not display a misleading `"✓ "` checkmark.

---

### Task 1: Expose centralized todo color accessors in `theme.rs`

**Files:**
- Modify: `crates/harness-cli/src/commands/chat/tui/theme.rs:600-665`
- Test: `crates/harness-cli/src/commands/chat/tui/render/tests/render_tests.rs`

**Interfaces:**
- Consumes: existing `ThemePalette.{todo_done, todo_active, todo_pending}` fields already populated for dark, light, transparent, and colourful variants and overridable via `appearance.rs`.
- Produces:
  - `pub fn todo_done() -> Color`
  - `pub fn todo_active() -> Color`
  - `pub fn todo_pending() -> Color`
  - `pub fn todo_changed_fg(status: harness_core::tools::todo::TodoStatus) -> Color` (returns the matching status color; avoids duplicating status-to-color `match` blocks across panel and delta renderers)

- [ ] **Step 1: Write the failing test**

In `crates/harness-cli/src/commands/chat/tui/render/tests/render_tests.rs`, add `todo_theme_accessors_resolve_from_active_palette` asserting that under the active palette `todo_done()`, `todo_active()`, and `todo_pending()` equal `palette().todo_done`, `palette().todo_active`, and `palette().todo_pending` respectively, and are distinct from one another on `DARK_PALETTE` and `LIGHT_PALETTE`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p harness-cli todo_theme_accessors_resolve_from_active_palette`
Expected: FAIL with missing functions `todo_done`, `todo_active`, `todo_pending`.

- [ ] **Step 3: Add `todo_done()`, `todo_active()`, `todo_pending()` (and `todo_changed_fg`) in `crates/harness-cli/src/commands/chat/tui/theme.rs`**

Follow the exact `#[inline] pub fn <name>() -> Color { palette().<name> }` pattern used at `theme.rs:480-630`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p harness-cli todo_theme_accessors_resolve_from_active_palette`
Expected: PASS

- [ ] **Step 5: Commit**

Wait until all tasks are complete or commit per task during execution.

---

### Task 2: Track todo snapshot diffs per session in `TuiState`

**Files:**
- Modify: `crates/harness-cli/src/commands/chat/tui/state.rs` (around `TuiState` struct at line 1274 and its constructor)
- Modify: `crates/harness-cli/src/commands/chat/tui/render/mod.rs` (update diff tracker once per render with `info.session_id` and `snap.todo_snapshot`)
- Test: `crates/harness-cli/src/commands/chat/tui/render/tests/render_tests_part2.rs`

**Interfaces:**
- Consumes: `harness_core::tools::todo::{TodoItem, TodoSnapshot, TodoStatus}`
- Produces:
  ```rust
  #[derive(Debug, Clone, Default)]
  pub struct TodoDiffState {
      pub session_id: String,
      pub last_snapshot: Option<TodoSnapshot>,
      /// IDs added or modified (status or text changed) in the most recent snapshot update.
      pub changed_ids: HashSet<u64>,
      /// Previous status for modified items, for optional transition cue (e.g. pending -> in_progress).
      pub previous_statuses: HashMap<u64, TodoStatus>,
  }
  ```
  with `pub fn update(&mut self, session_id: &str, snapshot: Option<&TodoSnapshot>)` on `TodoDiffState`, and field `pub todo_diff: TodoDiffState` on `TuiState`.

**Behavior contract for `TodoDiffState::update`:**
- If `self.session_id != session_id`: replace `session_id`, store `snapshot.cloned()` as `last_snapshot`, clear `changed_ids` and `previous_statuses` (no false highlights on session switch or startup hydration).
- If `snapshot` is `None`: clear `last_snapshot`, `changed_ids`, and `previous_statuses`.
- If `self.last_snapshot.as_ref() == Some(curr)`: no-op (preserve existing `changed_ids` so highlights stay visible across unrelated spinner ticks/keystrokes until the next real todo change).
- Otherwise (real update within the same session):
  - `prev_by_id`: map of previous `id -> &TodoItem`.
  - Collect into `changed_ids` every item in `curr` where `prev_by_id` has no entry (added) OR `prev.status != item.status || prev.text != item.text` (updated).
  - For updated items whose status changed, record `id -> prev.status` in `previous_statuses`.
  - If `changed_ids` is non-empty (i.e. not pure removal), replace `self.changed_ids` and `self.previous_statuses`. If the update only removed items, clear `changed_ids` and `previous_statuses`.
  - Update `self.last_snapshot = Some(curr.clone())`.

- [ ] **Step 1: Write the failing unit tests**

In `crates/harness-cli/src/commands/chat/tui/render/tests/render_tests_part2.rs`, add tests covering:
- `todo_diff_detects_added_and_updated_items`: initial snapshot in session `"s1"` highlights nothing; subsequent status change marks only that id and records `previous_statuses`; text edit marks that id; adding a new item marks only the new id; unchanged re-call preserves `changed_ids`.
- `todo_diff_resets_cleanly_on_session_switch_and_none`: switching `"s1"` → `"s2"` clears `changed_ids` even when `"s2"` has items; passing `None` clears all fields.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p harness-cli todo_diff_`
Expected: FAIL with `TodoDiffState` not found.

- [ ] **Step 3: Implement `TodoDiffState` and add `todo_diff: TodoDiffState` to `TuiState`**

Also call `st.todo_diff.update(info.session_id, snap.todo_snapshot.as_ref())` inside `render_conversation` (`render/mod.rs`) before building the todo panel lines.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p harness-cli todo_diff_`
Expected: PASS

---

### Task 3: Render a clean, bounded, collapsible To-Do list panel above the composer

**Files:**
- Modify: `crates/harness-cli/src/commands/chat/tui/render/cards.rs` (add `build_todo_panel_lines`)
- Modify: `crates/harness-cli/src/commands/chat/tui/render/mod.rs:1126-1135, 1475-1495` (render panel strip directly above `chrome_lines`, with its own height cap independent of `MAX_CHROME_ROWS`)
- Test: `crates/harness-cli/src/commands/chat/tui/render/tests/render_tests_part2.rs`

**Interfaces:**
- Consumes: `snap.todo_snapshot: Option<TodoSnapshot>`, `snap.todo_collapsed: bool`, `&st.todo_diff: &TodoDiffState`, `theme::{todo_done, todo_active, todo_pending, accent_plan, bg_surface, bg_selection, border_subtle, text_primary, text_muted, text_dim}`, `TodoStatus::glyph()`.
- Produces:
  ```rust
  pub(crate) const MAX_TODO_PANEL_ROWS: usize = 6;
  pub(crate) fn build_todo_panel_lines(
      snapshot: &TodoSnapshot,
      diff: &TodoDiffState,
      collapsed: bool,
      width: usize,
  ) -> Vec<Line<'static>>
  ```

**Visual design (clean list, no checklist framing):**
- Returns empty `Vec` when `snapshot.items.is_empty()` or `snapshot.is_finished()`.
- Header row (always 1 line when visible):
  - `  Todos  {done}/{total}` (plus ` · {active} active` when `active > 0`) styled with `accent_plan()` title and `text_muted()` counts on `bg_surface()` with a subtle left rail `│` in `accent_plan()`.
  - Right-trimmed subtle hint (`Ctrl+Shift+O` or `/todo`) only when `width >= 52`.
  - When `collapsed == true`, return just the 1-line header with a concise tail preview of the first changed/updated item (or active item) so the user still sees progress in 1 row.
- List rows (capped at `MAX_TODO_PANEL_ROWS` task rows):
  - Window selection: pick anchor index = first item in `diff.changed_ids`, else first `TodoStatus::InProgress`, else first `TodoStatus::Pending`, else `0`. Center/clamp the window of size `MAX_TODO_PANEL_ROWS` around the anchor.
  - Row format (NO `[ ]` / `[✓]` boxes): `│  {glyph} #{id} {text}` where `glyph` is `item.status.glyph()` (`○`, `▸`, `✔`).
  - Color rules:
    - **Changed / updated item** (`diff.changed_ids.contains(&item.id)`):
      - Row background: `bg_selection()` (padded to `width` so the highlight bar is clean across the row).
      - Left rail / glyph: `todo_done()` / `todo_active()` / `todo_pending()` with `Modifier::BOLD`.
      - Text: `todo_done()` / `todo_active()` / `todo_pending()` (matching the new status color) with `Modifier::BOLD` so the user immediately spots which item(s) just changed and what state they moved into.
    - **Unchanged item**:
      - Row background: `bg_surface()`.
      - `Done`: `todo_done()` glyph, `text_dim()`/`text_muted()` text.
      - `InProgress`: `todo_active()` glyph (`Modifier::BOLD`), `text_primary()` text.
      - `Pending`: `todo_pending()` glyph, `text_muted()` text.
  - If items are clipped above or below the window, append 1 muted row: `│  … {hidden} more` (`text_dim()`).
  - Always measure and truncate text with `truncate_str` (cell-width safe).
  - Do not draw the panel when `area.height < MIN_HEIGHT_FOR_TODO_PANEL` (e.g. `14` rows) so tiny terminals always keep composer + transcript usable.

- [ ] **Step 1: Write the failing tests**

Add tests in `crates/harness-cli/src/commands/chat/tui/render/tests/render_tests_part2.rs`:
- `todo_panel_renders_list_without_checklist_boxes`: asserts no `"[ ]"`, `"[✓]"`, or `"To-Do Tasks"` appears; asserts header has `"Todos"` and `"1/3"`; asserts all 3 task texts appear.
- `todo_panel_colors_changed_items_and_uses_status_colors`: updates item `#1` from `Pending` → `InProgress` and `#2` from `InProgress` → `Done`; asserts item `#1` spans carry `bg_selection()`, `Modifier::BOLD`, and `todo_active()`; asserts item `#2` carries `bg_selection()`, `Modifier::BOLD`, and `todo_done()`; asserts unchanged item `#0` has `bg_surface()` and no `BOLD`.
- `todo_panel_windows_long_lists_around_changed_item`: creates 20 items, marks `#17` changed; asserts task rows ≤ `MAX_TODO_PANEL_ROWS`, `#17` is visible, and `"more"` count appears.
- `todo_panel_collapses_to_single_line`: asserts `collapsed = true` returns exactly 1 line containing `"Todos"` and counts.
- `todo_panel_truncates_wide_unicode_to_terminal_width`: passes wide CJK/emoji text at `width = 40` and asserts every line's `.width() <= 40`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p harness-cli todo_panel_`
Expected: FAIL with `build_todo_panel_lines` not defined.

- [ ] **Step 3: Implement `build_todo_panel_lines` in `cards.rs` and wire it into `render_conversation` in `render/mod.rs`**

Place the panel lines immediately above `chrome_lines` so `MAX_CHROME_ROWS` continues protecting transient notices and the idle `"Luna: ..."` row. Subtract `todo_h` when computing `transcript_h` in `render/mod.rs:1129-1130`, and guard with `area.height >= MIN_HEIGHT_FOR_TODO_PANEL`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p harness-cli todo_panel_`
Expected: PASS

---

### Task 4: Color `todo_list` transcript delta rows and fix header icon

**Files:**
- Modify: `crates/harness-cli/src/commands/chat/tui/render/cards.rs:3126-3133, 3847-3905`
- Modify: `crates/harness-cli/src/commands/chat/tui/render/tests/render_tests.rs:1195-1235`

**Interfaces:**
- Consumes: `theme::{todo_done, todo_active, todo_pending, red_err, text_primary, text_muted, text_dim, accent_plan, bg_surface}`
- Produces:
  - Updated `format_opencode_tool_header` `"todo_list"` arm: uses `todo_action_prefix(arguments, fallback_call)` instead of hardcoded `"✓ "` (so `add` uses `"○ "`, `update` uses `"▸ "` / `"✔ "` / `"○ "` matching the call's status, `remove`/`clear` uses `"✖ "` / `"⌫ "`, `list` uses `"☰ "`).
  - Updated `push_todo_delta_row`: parses the first non-empty delta line into `(glyph, status_color, text_color, is_bold)` rather than coloring every span `text_muted()`:
    - `done` update → `✔`, `todo_done()`, `todo_done()` bold on `[id] done <text>`, `text_dim()` on trailing `(x/y tasks completed)`
    - `in_progress` update → `▸`, `todo_active()`, `todo_active()` bold
    - `pending` update or `added` → `○`, `todo_pending()` (or `accent_plan()` bold for `added` so newly added items stand out)
    - `removed` / `cleared` → `✖` / `⌫`, `red_err()`

- [ ] **Step 1: Write/update the failing tests**

Update `finished_todo_update_shows_only_the_delta_line` in `render_tests.rs:1195` (keeping the assertion that the old full list does not leak into the delta row) and add assertions that:
- the `done` glyph and status/task text use `todo_done()` with `Modifier::BOLD` (not `text_muted()`);
- an `in_progress` delta uses `todo_active()`;
- a `removed` delta uses `red_err()`;
- `format_opencode_tool_header("todo_list", ...)` does not return `"✓ "` for `add` or `remove`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p harness-cli finished_todo_update_shows_only_the_delta_line`
Expected: FAIL because current `push_todo_delta_row` uses `text_muted()` for all spans.

- [ ] **Step 3: Implement colored delta row and action-accurate header icon in `cards.rs`**

Use a small helper `todo_delta_style(line: &str) -> (&'static str, Color, bool)` and split any trailing ` (x/y tasks completed)` suffix so counts render in `text_dim()` while the changed task renders in the status color + `Modifier::BOLD`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p harness-cli finished_todo_update_shows_only_the_delta_line`
Expected: PASS

---

### Task 5: Wire `/todo`, `Ctrl+Shift+O`, and palette toggle to `todo_collapsed`

**Files:**
- Modify: `crates/harness-cli/src/commands/chat/ui/chrome.rs` (add `toggle_todo_collapsed(&self) -> bool` next to `has_todo_panel` at line 97)
- Modify: `crates/harness-cli/src/commands/chat/commands/dispatch/ui.rs:26-33` (`/todo` toggles `todo_collapsed` and refreshes panel instead of printing stale copy)
- Modify: `crates/harness-cli/src/commands/chat/tui/input/keys.rs:177-183` (`Ctrl+Shift+O` calls `env.ui.toggle_todo_collapsed()`)
- Modify: `crates/harness-cli/src/commands/chat/tui/actions/modals_dispatch.rs:2195-2197` (`PaletteAction::ToggleTodoPanel` calls `env.ui.toggle_todo_collapsed()`)
- Modify: `crates/harness-cli/src/commands/chat/commands/catalog.rs:260-262`, `crates/harness-cli/src/commands/chat/tui/render/modals.rs:1627`, `crates/harness-cli/src/commands/chat/tui/render/palette.rs:44-47` (update stale `Ctrl+T` hint to `Ctrl+Shift+O`, since `Ctrl+T` toggles the team grid)
- Test: `crates/harness-cli/src/commands/chat/ui/tests.rs`

**Interfaces:**
- Produces: `pub fn toggle_todo_collapsed(&self) -> bool` on `ChatUi` (flips `self.todo_collapsed`, calls `self.notify_tui()`, returns new collapsed value).

- [ ] **Step 1: Write the failing test**

In `crates/harness-cli/src/commands/chat/ui/tests.rs`, add `toggle_todo_collapsed_flips_snapshot_flag` verifying that `ChatUi::live_snapshot().todo_collapsed` flips `false -> true -> false`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p harness-cli toggle_todo_collapsed_flips_snapshot_flag`
Expected: FAIL with method not found.

- [ ] **Step 3: Implement `toggle_todo_collapsed`, wire `/todo`, `Ctrl+Shift+O`, `ToggleTodoPanel`, and fix stale `Ctrl+T` labels**

Also ensure `ui::tests` and `todo.rs::a_finished_list_drops_the_snapshot` remain green (note: `ui.todo_panel_rows(80)` can remain `Vec::new()` for the legacy classic box renderer, or keep its contract explicit so we don't change classic non-TUI redraw semantics unnecessarily).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p harness-cli toggle_todo_collapsed_flips_snapshot_flag a_finished_list_drops_the_snapshot`
Expected: PASS

---

### Task 6: Bump patch version & run targeted verification

**Files:**
- Modify: `Cargo.toml:21` (`version = "0.4.33"` → `"0.4.34"`)

- [ ] **Step 1: Bump `[workspace.package] version` in `Cargo.toml` to `"0.4.34"`**

- [ ] **Step 2: Run targeted test and lint suite**

Run:
```bash
cargo test -p harness-cli -- todo
cargo test -p harness-core -- todo
cargo clippy -p harness-cli --tests -- -D warnings
cargo fmt --check
```
Expected: All pass with zero warnings/errors.

- [ ] **Step 3: Commit (and push/merge when checks pass per `agents.md`)**

## Open Scope Question (confirm before implementing)

- **Web UI (`web/src/components/ChatView.tsx`)**: This plan covers the **Luna TUI (`harness-cli`)** only, where the checklist framing/muted-only delta regression lives. Confirm if you also want the web `TodoListCard` (`web/src/components/ChatView.tsx:427-497`) updated to drop checkbox framing and highlight recently changed items during delta replay.
- **Classic non-TUI mode (`todo.rs:format_result_lines`)**: Plan keeps single-line deltas in classic CLI; confirm if you also want ANSI status colors on those lines.
