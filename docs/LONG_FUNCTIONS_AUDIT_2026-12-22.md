# Long-function audit (2026-12-22)

Functions over 300 lines in the TUI action/render core. Brace-counted
lengths; a function is a split candidate only when it also mixes concerns
(event handling + state mutation + rendering), not merely because it is long.

| File | Line | Length | Function | Split signal |
|---|---|---|---|---|
| `crates/harness-cli/src/commands/chat/tui/mod.rs` | 132 | ~616 | `run` | Event loop: arm handling for ticks, keys, mouse, remote events, approvals, worker sync. Already factored into `actions/*` helpers; remaining bulk is select-arm glue. Split candidate: remote-event arm and approval arm. |
| `crates/harness-cli/src/commands/chat/tui/render/cards.rs` | 1845 (pre-split numbering) | ~411 | `render_active_turn_process` | Live thinking + live content + tool cards + PTY pane in one fn. Cache logic already extracted (`LiveContentCache`, `LiveReasoningCache`, fingerprints). Split candidate: thinking block vs content block vs tool cards. |

`sessions.rs` has no function over 300 lines (session switching, mode
application, and persistence helpers are each well under the bar).

Notes:
- Length alone did not justify splitting either function in this pass: both
  are single-responsibility render/loop drivers whose sub-steps already live
  in helpers. Revisit only when the next feature in either threatens a
  second concern (e.g. a new live-pane kind in `render_active_turn_process`,
  or a new event source in `run`).
- The interactive classic REPL loop (`interactive/mod.rs::run`) mirrors the
  TUI loop shape but stays under the bar after the resize-debounce arm.

## Allocation audit (2026-12-22)

Per-frame allocations on the TUI render path, by cost:

- `in_flight_tools.clone()` every frame — **fixed**: length-fingerprint gate
  in `tui/mod.rs` reuses the cached vec unless call/result/output lengths,
  duration bits, error flag, or diff-line count changed.
- Live markdown reparse per token — **fixed**: 50ms append-only debounce for
  both live content and live reasoning, gated to scrolled-up viewports.
- `serde_json::to_string(args)` per item per frame — **fixed**:
  allocation-free structural FNV hash (`fnv_json_value`).
- `format!("{:?}", active_theme())` per frame — **fixed**: discriminant mix.
- Viewport line clones + plain-text rebuild per frame — bounded by viewport
  height, not transcript size; left as-is (borrow rework risks selection
  semantics). Revisit only with profiling evidence.
- Footer/badge `format!` strings — per settled turn, not per frame; negligible.

## Ctrl+O expanded render cost (verified 2026-12-22)

Retained tool output is bounded at settle/attach time
(`MAX_RETAINED_OUTPUT_LINES=40`, `MAX_RETAINED_OUTPUT_CHARS=8KiB` in
`render/transcript.rs`), and expanded rendering flows through the settled
cache. Ctrl+O cost is therefore linear in retained bytes per expanded turn,
never in raw tool output.

## TTFT probe feasibility (2026-12-22)

Time-to-first-token is not currently a measurable field on `TurnOutcome`:
the provider streaming boundary yields content/tool deltas to observers, but
no first-delta timestamp is carried into the completed outcome. A truthful
TTFT probe therefore needs a v2 instrumentation slice: stamp the first
content/tool delta in the agent loop, add an optional `first_token_ms` to
`TurnOutcome`, default it through the daemon `TurnFinished` event, and only
then format it in footers. Until that slice lands, TTFT stays a documented
v2 candidate rather than a fabricated `0ms` footer value.

## Large-history parsing (2026-12-22)

`parse_turns_from_history` is linear, but every production caller first bounds
the replay through `session.resume_max_messages` (default 1,000 messages).
Session switching and inspector replay already run that bounded parse off the
immediate event path. Chunking the parser itself would therefore change only
internal batching, not the amount loaded; a real improvement requires a
streaming/paged store replay API. The ignored 5k-message smoke test guards
against accidental quadratic behavior meanwhile.

## Release checklist (final sweep)

1. Let the newest `main` CI run finish green (fmt + clippy + workspace tests + web typecheck/build).
2. Run `scripts/auto_build_install.py` (reuses the CI `luna-binary-linux` artifact) and smoke-launch `~/.local/bin/luna --version`.
3. Manual/headless verify: large-session switch, tool-heavy turn, cancel, narrow terminal, mode cycle on TUI/classic/web.
   - 2026-12-22 headless evidence on `luna 0.3.0 (5c2fa307)`: forked the 3,666-message session `s601b7270` → `se67a08e4` (0.38s) and resumed it with a trivial turn (10.1s incl. model round-trip); a 4-tool-call `--json` turn settled with usage/footer stats; SIGINT at 6s during a counting turn produced no partial `result` event; web API mode cycle Default→Work→Plan→Default read back correctly with approvals untouched; a background child completed, `delegate_task(action:"talk")` returned `ResumedWithMessage`, and its second leg completed (`WOKE-OK`).
   - The web control endpoint needs an *active* materialized session (the forked session above was not active in the already-running daemon), so web `talk`/`progress` on a finished agent is covered by the shared core path + typecheck rather than this probe; narrow-terminal rendering is covered by the width-fit unit tests. A human pass on the three interactive surfaces remains the only outstanding manual item.

## Persistent-agent summary

Finished (Completed/Failed, not killed) subagents stay addressable for the registry lifetime. `talk`, `queue`, `steer`, `interrupt`, and `resume_full` wake them on the same session; `kill` on a finished agent is terminal. Only killed finished records prune past 32, with ancillary-map cleanup. Surfaces: `delegate_task` tool actions, TUI drawer (`q`/`s`/`x`/`p`), web drawer (Talk/Queue/Interrupt/Resume), classic `/subagents` viewer (`r`/`t`). Provider fallback routing is intentionally unchanged.

**Snapshot compatibility (blocking path, code-checked 2026-12-22; tests cited, not run in this pass).** `a_blocking_child_keeps_its_snapshot_after_finish` (`crates/harness-core/src/tools/delegate/tests.rs:1988`) spawns with `background: false`, then asserts both `progress_snapshot(id)` is `Some` (not paused) and `execute(action: "snapshot")` succeeds with content containing `paused`. Code basis: `spawn_blocking` (`delegate.rs:2417`, dispatched when `!background` at `:2401-2410`) inserts `SubagentControls` before running (`:2440-2444`); its join loop records the finished task (`:2540-2546`: insert at `:2542`, `drop(tasks)` at `:2545`, then `prune_finished_with_cleanup` at `:2546` — inside the outer block but after the tasks lock is dropped) and keeps controls (`:2548-2549` comment) — no `controls` removal occurs in the Ok arm (the sole `controls`-map removal in `delegate.rs` is the pruned-id cleanup through the local `map` at `:694-699` in `remove_pruned_from_ancillary_maps` (`:685-712`); the other ancillary-map removals are `kill`'s cancel/wake-context removals at `:1287-1288` and cancel-token removal on finish at `:1164` (worker), `:1455` (wake) and `:2772` (background)). The join loop's `Err` arm (`:2556-2565`) is JoinError-only: a child panic never reaches it, because the spawned task wraps `run_subagent_with_fallbacks` in `AssertUnwindSafe` + `catch_unwind` (`:2477-2492`) and reports a panic as `Err(PANICKED_SUBAGENT)` through the Ok arm, which records it as `Failed` (`:2520-2523`) and likewise retains controls; the Err arm itself records no finished task and removes no controls (the aborted child's controls entry is orphaned for the registry lifetime: `kill` itself needs a task record (`:1250-1253`), and `prune_finished_tasks` selects only records (`:657-666`), so the orphan is neither killable through the tool surface nor prunable even if its `killed` flag were somehow set), reporting the abort positionally (`usize::MAX`, `"an aborted task"`, rendered as `[Subagent 18446744073709551615]` by `render_sync_results` at `:2591`); its id is therefore unreported in the blocking render, though observable earlier via the `Started` notification (`:2462-2469`), which is a notification only — it is not stored in the task table, so it confers no task-record existence (the retained controls entry, inserted at `:2440-2444`, is what `progress_snapshot` and the `snapshot` action resolve by). `prune_finished_tasks` (`delegate.rs:650`) prunes only finished-but-killed records past the cap (`SUBAGENT_FINISHED_HISTORY = 32`, `delegate.rs:81`), so a non-killed finished child keeps its controls for the registry lifetime and a killed-but-unpruned id also retains controls (cleanup path: `prune_finished_with_cleanup` at `delegate.rs:1226` → `cleanup_pruned_ids` at `:1213` → `remove_pruned_from_ancillary_maps` at `delegate.rs:685`). `progress_snapshot` (`delegate.rs:1297`) returns `None` only when no controls entry exists (unknown id, or a killed id pruned past the cap); the `snapshot` action (`delegate.rs:1692-1703`) surfaces that as `no live control channel for subagent '<id>'`. The recordless aborted case resolves differently per surface and must not be conflated with the `None` case above: the aborted child's controls entry is retained, so a direct `progress_snapshot` call (which resolves by id alone) still answers `Some`, and the `snapshot` action (`:1692-1703`, which likewise calls `progress_snapshot` directly without a task-record lookup) also succeeds for it — so the aborted child is reachable through the `snapshot` tool action despite having no task record. Every other task-based tool action (`poll`/`talk`/`queue`/`steer`/`interrupt`/`pause`/`resume`/`resume_full`/`kill`, which resolve by task record: `poll_action` at `:2134-2137`, `talk` at `:1496-1504`, `queue_message` at `:1537-1541`, `steer` at `:1561-1565`, `interrupt` at `:1590-1594`, `pause` at `:1614-1618`, `resume` at `:1630-1634`, `resume_full` at `:1514-1518`, `kill` at `:1250-1253`) cannot reach it. Background counterparts are pinned separately by `controls_survive_finish_so_snapshot_stays_some` (`crates/harness-core/src/tools/delegate/tests.rs:1923`, Completed and Failed via `spawn_one_background_child` at `:1658`); the retention test `pruning_a_killed_child_cleans_its_ancillary_maps` (`crates/harness-core/src/tools/delegate/tests.rs:1135`) additionally pins that a retained completed child still answers `progress_snapshot` after pruning. No dedicated blocking-Failed *snapshot* test exists (the other three blocking delegate tests — `children_run_on_the_provider_the_tool_was_rebound_to` (`crates/harness-core/src/tools/delegate/tests.rs:287`; `"background": false` at `:309`, succeeds), `a_reasoning_only_child_is_failed_not_completed_with_the_placeholder` (`tests.rs:993`; `"background": false` at `:1014`, pins Failed status), and `test_delegate_task_tool` (`crates/harness-core/tests/shell_tools_test.rs:625`; `"background": false` at `:764`, succeeds) — assert no snapshot for a blocking child), so that case follows from the same code path rather than a test assertion.

## Final audit backlog (honest remainder)

- **TTFT instrumentation** — deferred v2 slice (see above); boundary documented in core, no fabricated metric.
- **Large-history chunking** — needs a paged store replay API; parser is already window-bounded by `resume_max_messages` (default 1,000) at every caller, with an ignored 5k-message smoke guarding against quadratic regressions.
- **Viewport line clones per frame** — bounded by viewport height; borrow rework risks selection semantics, revisit only with profiling evidence.
- **`tui/mod.rs::run` (~616 lines) and `render_active_turn_process` (~411)** — split candidates only; sub-steps already live in helpers, revisit when a new feature threatens a second concern.
- **Manual verification** — large-session switch, tool-heavy turn, cancel, narrow terminal, and mode cycle across TUI/classic/web still need a human pass after install.
