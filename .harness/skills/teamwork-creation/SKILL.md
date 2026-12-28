---
name: teamwork-creation
description: Design and initialize a reusable job-based multi-agent team space with shared memory, teammate messaging, and thinking effort defaulting to high. Use when the user invokes /team or asks to create a team of specialist agents.
---

# Teamwork Creation

Create a **team space** where an **orchestrator** and specialist **job-based members** share Memory & Notes, communicate directly with one another via inbox messages and `BOARD.md`, and launch into the visualization UI with:

```bash
luna team <name>
```

## Non-Negotiable Rules

1. **Job-based profiles ONLY**: Each member's `profiles/<member>/profile.md` defines ONLY their reusable role persona, craft, and behavior (e.g., researcher, coder, reviewer, tester). **NEVER** bake project-specific goals, deadlines, or one-off targets into a member's profile. Put all current goals and task assignments in `GOAL.md`, `BOARD.md`, and messages.
2. **Teammate awareness**: Every member MUST know they belong to a team, know every teammate's name and job/role, and know how to message them using `team_message(to, body, kind)`, `team_inbox()`, and `team_board(action, content)`. (The runtime injects this roster automatically from `team.json`, and you should mention collaboration in each profile's behavior.)
3. **No worker delegation**: Only the **orchestrator** can delegate work or control teammates (`delegate_task`, `team_pause`, `team_kill`). Specialist members cannot delegate — this is enforced by the runtime (`is_team_worker = true`).
4. **Thinking effort defaults to `high`**: Always set `"reasoning_effort": "high"` for the orchestrator and every member unless the user explicitly overrides a specific member.
5. **Shared memory & notes**: Always set `"shared_memory": true` so every member shares the user's memory, notes, and credentials while keeping separate conversation sessions (`team_<team>_<member>`).
6. **Direct launch command**: After setup is approved, give the user the exact launch command: **`luna team <name>`** (and optional web mode: `luna team <name> --web`).

## Interactive Workflow

Walk through these steps concisely before writing files:

1. **Team space directory**: Ask whether to create the team folder in the current working directory (`./<team-slug>`) or at a specific path.
2. **Goal & context**: Ask what the team is working on right now, key constraints, stack/repo context, and definition of done. (Save this in `GOAL.md`, NOT inside member profiles!)
3. **Recommended roster & workflow**: Propose a lean, well-scoped team roster with:
   - **Orchestrator** (`is_orchestrator: true`, default name `orchestrator`): single user contact point; decomposes work, updates `BOARD.md`, notifies teammates, synthesizes and verifies results.
   - **Specialist members** (`is_orchestrator: false`): clear job-based roles matched to the user's needs (for example: `researcher`, `architect`, `coder`, `reviewer`, `tester`, `writer`).
   - Short workflow describing how handoffs flow between roles.
4. **Provider, model & thinking per agent**: Offer a recommended default (e.g., inherit user's active provider/model or suggest best fit per job), let the user override any member's `provider`/`model`, and keep **`reasoning_effort: "high"`** as the default for everyone.
5. **Missing pieces check**: Suggest anything helpful the user didn't mention (shared conventions, verification gates, artifact naming under `artifacts/`, escalation rules to the orchestrator).
6. **Get approval**, then create and register the team space!

## Team Space Layout

Create the following structure inside `<team_dir>`:

```text
<team_dir>/
  team.json                     # Team manifest (members, jobs, models, reasoning_effort, shared_memory)
  GOAL.md                       # Current goal, context & constraints (task-specific)
  BOARD.md                      # Shared live task board (Pending / Active / Blocked / Done)
  messages.jsonl                # Chronological team communication log (created on first message)
  artifacts/                    # Shared outputs, specs, reports, diffs
  inbox/
    <member>.jsonl              # Per-member inbox (empty file initially)
  state/
    <member>.json               # Live status, latest tool call/result, unread count
  profiles/
    <member>/
      profile.md                # Strictly job-based persona + behavior (NO task goals)
```

### `team.json` Schema

```json
{
  "name": "<team-slug>",
  "team_dir": "<absolute-path-to-team-dir>",
  "orchestrator": "orchestrator",
  "goal_summary": "<one-line summary of GOAL.md>",
  "shared_memory": true,
  "members": [
    {
      "name": "orchestrator",
      "role": "Lead Orchestrator",
      "job": "Coordinates teammates, keeps BOARD.md current, routes handoffs, and reports verified results to the user",
      "provider": null,
      "model": null,
      "reasoning_effort": "high",
      "is_orchestrator": true
    },
    {
      "name": "researcher",
      "role": "Researcher",
      "job": "Investigates codebases, docs, and prior decisions and posts structured findings with evidence",
      "provider": null,
      "model": null,
      "reasoning_effort": "high",
      "is_orchestrator": false
    }
  ]
}
```

## Registration & Verification

After writing `<team_dir>/team.json`, `<team_dir>/GOAL.md`, `<team_dir>/BOARD.md`, and each `profiles/<member>/profile.md`, run:

```bash
luna team register "<absolute-path-to-team-dir>"
```

This creates any missing `inbox/`, `state/`, and `artifacts/` directories and registers `<team-slug>` in `~/.luna/teams/<team-slug>.json`.

## Final Reply After Creation

Report concisely:
- Team name and folder path
- Roster table (Member | Role/Job | Provider/Model | Thinking)
- Exact launch command:
  ```bash
  luna team <team-slug>
  ```
- Remind the user that in visualization mode the center input box talks to the **orchestrator**, clicking/pressing `Enter` on any member card opens that member's full conversation, and teammates message each other via `team_message` / `team_inbox` / `team_board`.
