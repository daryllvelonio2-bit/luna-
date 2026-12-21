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
