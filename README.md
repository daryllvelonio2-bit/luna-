> ⚠️ **ENVIRONMENT BRANCH — `env/shiina-aarch64-alpine-musl` ONLY**
> This branch is for exactly one device/environment: **aarch64 + Alpine Linux v3.22.7 + musl libc 1.2.5** (Shiina Android-phone sandbox, target `aarch64-unknown-linux-musl`). See [`docs/ENV_SHIINA_AARCH64_ALPINE_MUSL.md`](docs/ENV_SHIINA_AARCH64_ALPINE_MUSL.md).
> **Do NOT merge this branch into `main` or any other branch, and do not open a PR from it.** Changes from `main`/other branches may be brought **into** this branch only.

# 🌙 Luna

### The agent harness that remembers your project — and knows when to forget the transcript.

[![Latest release](https://img.shields.io/github/v/release/daryllvelonio2-bit/luna-)](https://github.com/daryllvelonio2-bit/luna-/releases/latest)
[![CI](https://github.com/daryllvelonio2-bit/luna-/actions/workflows/ci.yml/badge.svg)](https://github.com/daryllvelonio2-bit/luna-/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/rust-2021-orange)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)

Chatbots forget everything the moment you close the tab. Scripts overwrite the wrong file and
nobody checks. **Luna lives in your terminal instead**: it reads your repo, writes code, runs
tools, remembers what matters in plain Markdown *you* own — and when the context window fills
up, it folds the conversation into a structured checkpoint instead of quietly losing the plot.

Bring your own keys. Run it on Linux, macOS, or Windows. Keep your data on your machine.

```bash
luna auth add --provider openai --label work --priority   # your key, your rules
luna                                                      # full-screen TUI chat
luna exec --json "fix the failing test" | jq -c .         # same agent, scriptable
luna usage --since 7d                                     # what it actually cost
```

> **▶ Get v0.1.33:** [latest release](https://github.com/daryllvelonio2-bit/luna-/releases/tag/v0.1.33)
> — Linux and Windows binaries included.

| You will feel this when… | Luna does |
| --- | --- |
| You close the terminal and come back next week | Sessions, notes, and memory resume where you left them — the model doesn't start from zero |
| A long task blows past 100k tokens | Auto-compact folds the old history mid-process; `/compact` resets the *whole* transcript to a checkpoint on demand |
| An edit lands wrong | `/rewind 3` restores the files from before turn 3 — every write is snapshotted first |
| Your API key gets rejected mid-request | The dead key is retired and the request fails over to your next key *inside the same call* — no ten-minute `Retry-After` séance |
| You ask "what did that cost?" | `luna usage` shows tokens and spend per model — and a model with no known price is shown as **unpriced**, never guessed |
| A tool wants to touch your files | Nothing mutates without passing the approval gate (`ask`/`auto`/`yolo` levels, Tab to cycle), your permission rules, and the workspace boundary — `deny > ask > allow`, always |

---

## 🧠 Memory that survives the session

Luna's memory is not a black box database you can't read. It's **Markdown files on your disk** —
domains, topics, and one record per file — with a rebuildable search index on top.

- **Model-driven, not heuristic-driven.** What gets remembered — and what gets corrected or
  forgotten — is the model's call, via `save_memory` / `update_memory` / `forget_memory`.
  Contradictions supersede cleanly instead of silently coexisting.
- **Notes with a memory pointer.** Every note you save is a readable `.md` file, and Luna
  registers a 1–5 word pointer in memory so it stays aware of the note without bloating
  every prompt with its full text.
- **A knowledge graph that derives itself.** Records already *are*
  subject → predicate → object triples, so reindexing seeds the KG, per-domain links, and
  graph traversal from them automatically — no empty-graph theater.
- **Context injection that respects the hierarchy.** Durable facts (your profile, project
  workflow rules, constraints) are injected up front; raw transcripts never crowd the
  always-loaded prompt. They stay searchable, exactly where they belong.

Inspect it yourself, any time:

```bash
luna memory status        # what's stored, by domain and topic
luna memory reindex       # rebuild search, KG, links, and graph from the Markdown
luna memory traverse project.rootbound
luna notes project list   # your notes workspace, per project
```

Full design: [`docs/MEMORY_STORE.md`](docs/MEMORY_STORE.md)

---

## 🗜️ Context that manages itself

Two different jobs, two different folds — Luna keeps them separate:

| | Auto-compact | `/compact` |
| --- | --- | --- |
| **When** | Mid-process, while a turn is running | Between turns, when *you* ask |
| **What it does** | Folds the *oldest* history, keeps a recent tail, rebinds the in-flight turn | Folds the **entire** live transcript into one checkpoint — nothing stays verbatim |
| **Lands you at** | A working tail sized by your percent/turns setting | System prompt + checkpoint. Near zero. Back to that fresh-session feeling |

Every fold writes a **structured handoff checkpoint** — Objective, Requirements, Decisions,
Work State, Next Move, Relevant Files, Important Context — preserving exact paths, symbols,
commands, flags, versions, and error strings, and marking unverified claims as unverified.
A second `/compact` on an already-empty transcript errors cleanly instead of spending a
summariser call re-folding its own summary.

```yaml
# ~/.luna/config.yaml
agent:
  auto_compact_enabled: true
  auto_compact_threshold: 1000000   # fold bar, clamped to 70% of the model's known window
  auto_compact_percent: 50          # share of context to fold away (1–90)
  auto_compact_turns: 20            # fallback when no percent is set
```

Pick a cheaper model just for summaries with `/compact-model`, and a separate one for the
background memory saver with `/bgsaver-model` — scoped to this session or global.

---

## 🔑 Every model. Your keys. Failover built in.

No lock-in, no Luna tax: pre-configured catalogs for OpenAI, Anthropic, Gemini, Groq,
Ollama, DeepSeek, OpenRouter, Together, Mistral, and more — with **dynamic model fetching**
straight from the provider endpoint and a local cache, so new models show up without a
Luna update.

```bash
luna auth add --provider openai --label my-work-key --priority
luna auth add --provider openai --label my-backup-key
luna auth strategy --provider openai --strategy fill_first   # round_robin | fill_first | least_used | random | never
luna models list --provider openai
```

Multiple labeled keys per provider, a priority key, and five rotation strategies. A key a
provider rejects (401/403) or rate-limits (429) is retired for the session and the request
fails over immediately — the last remaining key is never retired, and under `never` your
priority key stays put by design.

---

## 🛡️ Guardrails with teeth

An agent that can run `cargo test` can also run the wrong thing. Luna assumes that and
builds the walls in layers:

- **Approval gate.** Mutating tools (`write_file`, `patch`, `terminal`) ask first when
  `agent.require_hitl_for_mutation` is on. Read-only tools never prompt.
- **Permission rules.** Standing policy evaluated *before* the human is asked —
  `{ deny: "*git push --force*" }`, `{ allow: "cargo *" }` — so you stop approving the
  same thing for the twentieth time. A rule decides whether you're asked, never what a
  tool can reach. → [`docs/PERMISSIONS.md`](docs/PERMISSIONS.md)
- **Workspace boundary.** Every path resolves through one sandbox: `..` folding, symlink
  escapes refused, `ws-evil` is not inside `ws`. `--yes` approves a mutation; it never
  widens the box.
- **Network boundary.** `tools.network: deny` installs a seccomp filter in every terminal
  child: sockets are `AF_UNIX`-only, everything else returns `EPERM` before a packet
  leaves the machine — and `web_search`/`web_fetch` aren't even registered.
- **Stale-write refusal.** `write_file`/`patch` refuse a file that changed since you last
  read it. A stale overwrite is data loss, so it's refused, not clobbered.
- **Checkpoints & `/rewind`.** Every turn snapshots the files it's about to change.
  Review with `/diff`, undo with `/rewind 3`. Shell-command changes are named
  *unrecorded* — visible, and honestly not undoable. → [`docs/CHECKPOINTS.md`](docs/CHECKPOINTS.md)
- **Lifecycle hooks.** Shell commands on harness events (`pre_tool_use` can refuse or
  rewrite a call; `post_tool_use` can redact what the model reads). Off by default;
  repo-supplied hooks need explicit trust. → [`docs/HOOKS.md`](docs/HOOKS.md)
- **Five-failure guardrail.** The loop runs as long as it's making progress, and halts
  only on 5 consecutive non-working calls — reset instantly by any success. No thrashing,
  no premature surrender.

---

## 🤖 Works everywhere you do

One core, every surface — the same agent, tools, rules, and checkpoints everywhere:

| Surface | Command | For |
| --- | --- | --- |
| Full-screen TUI | `luna` / `luna tui` | Daily driving: cards, modals, live subagent rows, context gauge |
| Classic CLI | `luna chat --cli` | Inline scrollback REPL, no full-screen takeover |
| Headless | `luna exec "…"` (`--json` for NDJSON events) | Scripts and CI. Fail-closed: uncovered mutations are denied, denials exit non-zero → [`docs/EXEC.md`](docs/EXEC.md) |
| Web GUI + API | `luna web` | Browser UI with REST/WebSocket API (`harness-web`) |
| Gateways | `luna gateway` | Telegram, Discord, WhatsApp |
| Voice | `luna voice` | Wake word "Luna", VAD capture, streaming TTS, barge-in interrupts the turn |
| Autonomous loop | `luna goal` | Multi-turn loop until an objective is achieved or stopped |
| Supervised | `luna supervisor chat` | Auto-rebuild & restart while the agent patches itself |

**Extensible by design:** MCP servers over stdio (`mcp__<server>__<tool>`), JavaScript
plugins in an embedded QuickJS sandbox, declarative Markdown skills
(`luna skill install <owner/repo>`), desktop automation, and background **subagents** you
can watch live — a child that goes 180s without activity is the only one that fails, and
`delegate_task(action: "wait")` leaves it running in the background instead of killing
your afternoon.

An orchestrator flow hands control between models *in the same session* — planner plans,
executor executes, one transcript, no child-session sprawl.

---

## 📊 Costs you can see

Every turn lands in `~/.luna/usage.db`: tokens in/out, provider, model, duration, tool
calls, denials, and cost.

Each finished turn also prints a one-line stats footer under its reply, in both the
classic REPL and the TUI:

```
8:46:12pm → 8:47:03pm · 51s · 13.5k tok (↑12.1k ↓1400) · 38% cached · 5 rounds · avg 10s/round · 3 tools · avg 1.8s/tool · 27.5 tok/s
```

Clock range, elapsed, total + split tokens, cached share (only when the provider
reports it), model rounds, per-round/per-tool averages, and completion-only tok/s.
Cancelled turns show clock + elapsed only; resumed history shows no footer rather
than invented zeros. Switching sessions to a large one shows a chilling-Luna
loading screen instead of freezing, and changing the working mode announces
`Working mode changed to Plan/Work/Default` explicitly.

```bash
luna usage                          # totals + per-model breakdown
luna usage --since 7d --by model    # last week, grouped
luna usage --recent --json          # machine-readable
```

Prices come from `usage.prices` over a small built-in table. Unknown model? It's counted
as **unpriced** — Luna would rather show you a gap than invent a number.
→ [`docs/USAGE.md`](docs/USAGE.md)

---

## 🚀 Install

### Option A — release binaries (fastest)

Download from [v0.1.33](https://github.com/daryllvelonio2-bit/luna-/releases/tag/v0.1.33):
`luna-linux-x86_64` (+ `.tar.gz`), or `luna-windows-x86_64.exe` (+ `.zip`). Put the binary
on your `PATH` as `luna`, then:

```bash
luna setup        # guided onboarding: keys, auto-compact, notes dir, search backend
luna auth add --provider openai --label work --priority
luna              # talk to it
```

Existing installs self-update: the `/update` command and the launch-time update modal
(installs the artifact CI already built, shows byte-accurate progress, leaves the running
binary untouched until next launch).

### Option B — build from source

```bash
git clone https://github.com/daryllvelonio2-bit/luna-.git
cd luna-
cd web && npm ci && npm run build && cd ..     # web/dist is generated, never committed
cargo build --release --bin luna
./target/release/luna --version                # e.g. luna 0.1.33 (e181cf9d)
```

Linux, macOS, and Windows are supported; state lives under `~/.luna`
(`%USERPROFILE%\.luna` on Windows). On Windows use the Rust MSVC toolchain with the
Visual Studio C++ build tools (SQLite compiles from source), and leave `tools.network`
at its default — its seccomp filter is Linux-only and fails closed elsewhere.

### Everyday commands

| Command | What for |
| --- | --- |
| `luna` | Open the TUI chat. `--provider/-m --model` to pick, `--session`/`--continue`/`--fork` to resume |
| `luna chat`, `luna tui`, `luna exec` | Interactive, full-screen, headless — same agent |
| `luna auth …` / `luna models …` / `luna fetch …` | Keys, rotation, dynamic model catalogs |
| `luna memory …` / `luna notes …` | Markdown memory store, knowledge graph, per-project notes |
| `luna sessions …` | List, resume, fork stored sessions |
| `luna usage …` / `luna diff` / `luna hooks` | Cost ledger, per-turn file diffs, loaded hooks |
| `luna config …` / `luna profile …` / `luna setup …` | Resolved config, personas, onboarding |
| `luna eval run --suite tests/eval --offline` | Regression gate over the real agent loop (no key, no quota) |
| `luna mcp list` / `luna mcp tools` | Configured MCP servers and the tools the agent actually sees |
| `luna web` / `luna gateway` / `luna voice` / `luna goal` | Browser GUI, chat gateways, hands-free voice, autonomous loops |

Inside chat, the slash menu carries the rest: `/compact`, `/auto-compact`, `/compact-model`,
`/bgsaver-model`, `/default_model`, `/rewind`, `/diff`, `/summarize`, `/fork`, `/todo`,
`/tasks`, `/skills`, `/update` — run `/help` for the full list.

### Updates

Luna checks GitHub for a newer stable release in the background when it opens — no
account, API key, or `gh` login needed, and opening Luna never waits on the network.
When one exists you'll see `/update to install vX.Y.Z`; run `/update` (or
`luna update`) to install it, `/update dismiss` to stop being reminded about that
version. Opt out with `update.check = false` in config or `LUNA_NO_UPDATE_CHECK=1`.

---

## 🔧 Under the hood

A 14-crate Rust workspace. Library crates decide *what happens*; only `harness-cli`
decides how it looks.

| Crate | Responsibility |
| --- | --- |
| `harness-core` | Agent loop, tools, sessions, compaction folds, checkpoints |
| `harness-providers` | Provider catalog, dynamic discovery, Luna Auth & key rotation/failover |
| `harness-memory` | Markdown-native memory store, search index, knowledge graph, links |
| `harness-notes` + `harness-note-graph` | File-backed notes, pointer bridge, note graphs |
| `harness-cli` | TUI + CLI + `exec`, slash commands, voice, gateways, supervisor |
| `harness-web` | Browser GUI and REST/WebSocket API server |
| `harness-mcp` | Model Context Protocol client over stdio |
| `harness-plugins` | QuickJS plugin runtime and Markdown skill loader |
| `harness-desktop` + `harness-desktop-linux` | Desktop automation primitives and the Linux accessibility backend |
| `harness-scheduler` | Scheduled/autonomous runs |
| `harness-onboarding` | First-run setup flows (including the auto-compact step) |
| `harness-app` | Runtime wiring: sessions, compaction setup, agent assembly |

**Deep dives:** [`docs/HOOKS.md`](docs/HOOKS.md) ·
[`docs/PERMISSIONS.md`](docs/PERMISSIONS.md) ·
[`docs/CHECKPOINTS.md`](docs/CHECKPOINTS.md) ·
[`docs/EXEC.md`](docs/EXEC.md) ·
[`docs/USAGE.md`](docs/USAGE.md) ·
[`docs/EVALS.md`](docs/EVALS.md) ·
[`docs/MEMORY_STORE.md`](docs/MEMORY_STORE.md) ·
working rules in [`agents.md`](agents.md) and [`docs/AGENT_RULES.md`](docs/AGENT_RULES.md)

### Development

CI is the gate — `.github/workflows/ci.yml` runs `cargo fmt --check`,
`cargo clippy … -D warnings`, `cargo test --workspace`, and a release build on Linux and
Windows, and binaries are built and installed from GitHub Actions artifacts, never from a
local `cargo install`. Work happens on a branch, merges fast-forward to `main` only when
CI is green, and cuts a release by pushing a `v*` tag.

```bash
luna eval run --suite tests/eval --offline    # end-to-end loop regressions, offline
luna eval run --suite tests/eval --live       # same suite against a real provider
```

---

## License

MIT OR Apache-2.0 — see `Cargo.toml`.

<p align="center"><i>Your keys. Your notes. Your machine. 🌙</i></p>
