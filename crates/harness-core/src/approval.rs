//! Human-in-the-loop approval for mutating tool calls.
//!
//! The gate is a [`Approver`] trait object injected into [`crate::Agent`]: the agent loop asks it
//! *before* a mutating tool runs and turns any answer other than [`ApprovalDecision::Run`] into a
//! normal `ToolResult::error(call_id, "approval denied…")`, so the model can react to a denial
//! instead of the harness aborting.
//!
//! Two knobs, deliberately orthogonal (see `docs/TRENDS_2026.md` §2.2): *this* module decides
//! **whether** a mutating call runs (`agent.require_hitl_for_mutation`, `tools.approval`); the
//! sandbox owned by the shell card decides **what a call can reach once it runs**. Neither
//! substitutes for the other — a one-keypress prompt is not a boundary, and a boundary is not a
//! human decision.
//!
//! Fail closed everywhere: an unreachable human ([`NonInteractive`]) is an error, a registry that
//! cannot report mutability is treated as mutating, and no answer inside the timeout is a denial.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::error::HarnessError;

/// Default for `tools.approval_timeout_secs`; the single source of truth for that key's default.
pub const DEFAULT_APPROVAL_TIMEOUT_SECS: u64 = 120;

/// How long the `auto` decision model gets to answer before the gate falls back to asking the
/// human. Deliberately short: a decider that needs longer than this is stalling the turn, and
/// the user is the faster, safer judge. There is no config key for it — one bounded value keeps
/// the behaviour predictable across every surface.
pub const APPROVAL_DECISION_TIMEOUT_SECS: u64 = 20;

/// What the human is shown, and what a hook or test approver gets to decide on.
///
/// `target` and `diff` come from [`crate::Tool::preview`] — never from the tool's argument blob, so
/// a tool decides what a human needs to see (a path, an exact command, a unified diff).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub tool: String,
    pub call_id: String,
    /// The path that will be written, or the exact command that will run.
    pub target: Option<String>,
    /// Unified diff for a patch-shaped call, rendered by [`unified_diff`].
    pub diff: Option<String>,
    /// The call's arguments, so an interactive approver can offer an edit. Never logged.
    pub arguments: serde_json::Value,
    /// Why this request reached the human instead of being decided automatically — set by the
    /// `auto` decider when it times out, errors, or is unconfigured. UIs surface it (popup note,
    /// device notification) so a fallback never looks like a routine prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// Recent-conversation excerpt for the `auto` decider (see
    /// [`recent_conversation_context`]): what the user asked and what has
    /// already run this turn/session, so the judge can tell `git branch`
    /// (reading) from a build it was told to avoid. Populated by the agent
    /// gate from the live transcript; empty for non-agent approvers.
    /// Never shows reasoning text or image payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
}

/// The human's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum ApprovalDecision {
    /// Run the call as the model asked.
    Run,
    /// Run it with replacement arguments (the "edit-and-run" answer).
    RunWithArguments(serde_json::Value),
    /// Do not run it.
    Deny,
    /// Do not run it, and pass the human's suggestion or feedback back to the agent so it can revise.
    DenyWithFeedback(String),
}

/// Decides whether a mutating call runs.
///
/// Returning `Err(HarnessError::ApprovalRejected(reason))` is the no-human-available answer and is
/// treated exactly like a denial, with `reason` carried into the tool result and the log.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError>;

    /// Optional activity signal used to reset the inactivity timeout while a human is typing a
    /// question or waiting on an approval-model reply. Default returns `None` (fixed deadline).
    fn activity_notifier(&self) -> Option<Arc<Notify>> {
        None
    }
}

/// Approves every mutating call: `tools.approval = allow`, or `--yes`.
pub struct AllowAll;

#[async_trait]
impl Approver for AllowAll {
    async fn approve(&self, _request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        Ok(ApprovalDecision::Run)
    }
}

/// Refuses every mutating call without asking: `tools.approval = deny`.
pub struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn approve(&self, _request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        Ok(ApprovalDecision::Deny)
    }
}

/// No interactive human is reachable (stdin is not a terminal, cron/background turn, hook not
/// installed). The fail-closed answer, and the producer of
/// [`HarnessError::ApprovalRejected`].
pub struct NonInteractive {
    reason: String,
}

impl NonInteractive {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[async_trait]
impl Approver for NonInteractive {
    async fn approve(&self, _request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        Err(HarnessError::ApprovalRejected(self.reason.clone()))
    }
}

/// A synchronous closure as an approver — tests, and embedders that already have a policy function.
/// A closure cannot await, which is the point: a decision that needs IO should be its own
/// [`Approver`] impl.
pub struct FnApprover<F>(pub F);

#[async_trait]
impl<F> Approver for FnApprover<F>
where
    F: Fn(&ApprovalRequest) -> ApprovalDecision + Send + Sync,
{
    async fn approve(&self, request: &ApprovalRequest) -> Result<ApprovalDecision, HarnessError> {
        Ok((self.0)(request))
    }
}

/// `tools.approval`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalMode {
    /// Ask the human for every mutating call (default).
    #[default]
    Ask,
    /// Run mutating calls without asking. Only defensible behind a real sandbox boundary.
    Allow,
    /// Never run a mutating call, and do not ask.
    Deny,
}

impl ApprovalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalMode::Ask => "ask",
            ApprovalMode::Allow => "allow",
            ApprovalMode::Deny => "deny",
        }
    }
}

/// User-facing approval level for one session: `ask` / `auto` / `yolo`, plus
/// the effective-only `deny` ceiling.
///
/// This is the *effective* level after resolving [`SessionApprovalPolicy`]
/// against config `tools.approval`; it is what the footer shows and what
/// [`Self::decides_run`] applies. `auto` is the middle stage: ordinary
/// mutations run without a prompt, destructive ones still prompt (see
/// [`is_destructive_call`]). `yolo` never prompts, but deny rules, a hard
/// config `deny`, Plan mode and the sandbox still apply — levels only skip
/// prompts, they never widen reach.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalLevel {
    /// Prompt before every mutating call.
    #[default]
    Ask,
    /// Run ordinary mutations silently; prompt only for destructive calls.
    Auto,
    /// Never prompt.
    Yolo,
    /// Never run a mutating call. Only reachable as an effective level
    /// (hard config deny or a session deny-all policy).
    Deny,
}

impl ApprovalLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalLevel::Ask => "ask",
            ApprovalLevel::Auto => "auto",
            ApprovalLevel::Yolo => "yolo",
            ApprovalLevel::Deny => "deny",
        }
    }

    /// Footer/UI label. Lowercase by design: it sits next to the working-mode
    /// label (`Default`) in the same footer, so it must not collide with it.
    pub fn label(self) -> &'static str {
        self.as_str()
    }

    pub fn description(self) -> &'static str {
        match self {
            ApprovalLevel::Ask => "prompt before every mutating call",
            ApprovalLevel::Auto => "run ordinary mutations; prompt for destructive calls",
            ApprovalLevel::Yolo => {
                "never prompt (deny rules, Plan mode and the sandbox still apply)"
            }
            ApprovalLevel::Deny => "never run mutating calls",
        }
    }

    /// Forward cycle order: ask -> auto -> yolo -> ask. Deny is stable:
    /// cycling past a hard deny is handled (and refused) by the UI layer,
    /// never silently escaped here.
    pub fn cycle(self) -> Self {
        match self {
            ApprovalLevel::Ask => ApprovalLevel::Auto,
            ApprovalLevel::Auto => ApprovalLevel::Yolo,
            ApprovalLevel::Yolo => ApprovalLevel::Ask,
            ApprovalLevel::Deny => ApprovalLevel::Deny,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            ApprovalLevel::Ask => ApprovalLevel::Yolo,
            ApprovalLevel::Auto => ApprovalLevel::Ask,
            ApprovalLevel::Yolo => ApprovalLevel::Auto,
            ApprovalLevel::Deny => ApprovalLevel::Deny,
        }
    }

    /// Parse a level name, accepting the legacy on/off words and the
    /// `default`/`guarded` aliases for `auto` so old scripts keep working.
    pub fn parse_lossy(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ask" | "on" | "enable" | "enabled" | "true" => Ok(ApprovalLevel::Ask),
            "auto" | "default" | "guarded" => Ok(ApprovalLevel::Auto),
            "yolo" | "off" | "disable" | "disabled" | "false" | "allow" => Ok(ApprovalLevel::Yolo),
            "deny" => Ok(ApprovalLevel::Deny),
            other => Err(format!(
                "unknown approval level: {other} (expected ask|auto|yolo)"
            )),
        }
    }

    /// Whether this level runs `request` without asking the human.
    /// `Yolo` always runs (rails are enforced elsewhere); `Auto` runs only
    /// non-destructive calls; `Ask` and `Deny` never run silently.
    pub fn decides_run(self, request: &ApprovalRequest) -> bool {
        match self {
            ApprovalLevel::Yolo => true,
            ApprovalLevel::Auto => !is_destructive_request(request),
            ApprovalLevel::Ask | ApprovalLevel::Deny => false,
        }
    }
}

impl std::fmt::Display for ApprovalLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// First-token commands that destroy or overwrite data irreversibly. A broad
/// allow rule or the `auto` level must never silently run these: they are
/// exactly the calls a tired click approves without reading.
const DESTRUCTIVE_FIRST_TOKENS: [&str; 8] = [
    "rm", "rmdir", "unlink", "shred", "truncate", "dd", "sudo", "mkfs",
];

/// Tool-name segments that name a deletion. Segment (not substring) matching
/// keeps e.g. `read_file` ordinary (no segment matches) while still catching
/// `delete_note` / `memory_delete_record` / `plugin_remove`.
const DESTRUCTIVE_TOOL_SEGMENTS: [&str; 2] = ["delete", "remove"];

fn is_terminal_like_tool(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    matches!(lower.as_str(), "terminal" | "shell" | "bash" | "execute")
        || lower
            .split(['_', '-', '.'])
            .any(|segment| segment == "terminal" || segment == "shell")
}

/// The shell command(s) a call carries, if any. Only the dedicated command
/// fields are read — never file contents or patches — so `write_file` with
/// the text `rm -rf` inside it stays an ordinary mutation.
fn command_strings(arguments: &serde_json::Value) -> Vec<String> {
    match arguments {
        serde_json::Value::String(text) => vec![text.clone()],
        serde_json::Value::Object(map) => {
            let mut out = Vec::new();
            for key in ["command", "cmd"] {
                match map.get(key) {
                    Some(serde_json::Value::String(text)) => out.push(text.clone()),
                    Some(serde_json::Value::Array(parts)) => {
                        let joined: Vec<&str> =
                            parts.iter().filter_map(|part| part.as_str()).collect();
                        if !joined.is_empty() {
                            out.push(joined.join(" "));
                        }
                    }
                    _ => {}
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Whether a mutating call is destructive/dangerous enough that `auto`
/// must still prompt for it: a delete/remove tool, or a shell command that
/// removes, overwrites, force-pushes, or otherwise cannot be undone.
///
/// Documented limit: this is string matching and is evadable (aliases,
/// quoting, wrapper scripts). It fails safe toward prompting in `auto`;
/// `yolo` is the explicit opt-out, bounded by deny rules and the sandbox.
pub fn is_destructive_call(tool: &str, arguments: &serde_json::Value) -> bool {
    let lower = tool.to_ascii_lowercase();
    if lower
        .split(['_', '-', '.'])
        .any(|segment| DESTRUCTIVE_TOOL_SEGMENTS.contains(&segment))
    {
        return true;
    }
    command_strings(arguments)
        .iter()
        .any(|command| is_destructive_command(command))
}

// ---------------------------------------------------------------------------
// Read-only shell classification. `terminal` is tool-level mutating, so a
// `git branch` needs a per-call read-only verdict before the gate (or the
// `auto` decider) judges it — otherwise read-only inspection is denied with
// an irrelevant instruction reason. The allowlist is deliberately narrow and
// fail-closed: anything unlisted (builds, tests, `cargo` anything) is
// mutating, so builds still get gated and judged like any other mutation.
// ---------------------------------------------------------------------------

/// First-token commands that only read. Exact set; no guessing.
const READ_ONLY_FIRST_TOKENS: [&str; 19] = [
    "ls", "cat", "head", "tail", "wc", "pwd", "echo", "printf", "whoami", "hostname", "date",
    "which", "type", "file", "stat", "du", "df", "ps", "env",
];

/// `git` subcommands that only read. `push`/`commit`/`checkout` etc. mutate.
const READ_ONLY_GIT_SUBCOMMANDS: [&str; 24] = [
    "status",
    "log",
    "diff",
    "show",
    "branch",
    "rev-parse",
    "ls-files",
    "ls-tree",
    "cat-file",
    "describe",
    "shortlog",
    "grep",
    "blame",
    "rev-list",
    "name-only",
    "remote",
    "tag",
    "whatchanged",
    "verify-pack",
    "config",
    "reflog",
    "stash",
    "worktree",
    "symbolic-ref",
];

/// Whether one shell command string is read-only: every `;`/`&&`/`||`/`|`/
/// newline segment is independently read-only, there is no output redirection
/// (file overwrite is a mutation), no command/process substitution, and no
/// `sudo`. Anything else — including builds and tests — returns `false`.
pub fn is_read_only_command(command: &str) -> bool {
    if command.trim().is_empty() {
        return false;
    }
    // Command substitution / backticks run nested commands the segment scan
    // cannot see: `echo $(cargo build)` reads nothing and writes a lot.
    if command.contains('$') || command.contains('`') {
        return false;
    }
    let normalized = command.replace("&&", ";").replace("||", ";");
    normalized
        .split([';', '|', '\n', '\r'])
        .all(|segment| is_read_only_segment(segment.trim()))
}

fn is_read_only_segment(segment: &str) -> bool {
    if segment.is_empty() {
        return false;
    }
    if is_destructive_command(segment) {
        return false;
    }
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    // Skip the same leading `env`/`NAME=value` prefix the destructive scan skips.
    let mut start = 0;
    while start < tokens.len() {
        let token = tokens[start];
        let is_assignment = token.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        if token == "env" || is_assignment {
            start += 1;
        } else {
            break;
        }
    }
    let Some(first) = tokens.get(start).copied() else {
        return false;
    };
    let command = first.rsplit('/').next().unwrap_or(first);
    match command {
        "find" => !tokens.contains(&"-delete") && !tokens.contains(&"-exec"),
        "git" => is_read_only_git(&tokens[start + 1..]),
        other => READ_ONLY_FIRST_TOKENS.contains(&other),
    }
}

fn is_read_only_git(args: &[&str]) -> bool {
    // Skip git's own flags (`git -C <path> status ...`) to find the subcommand,
    // mirroring `is_destructive_git`.
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "-C" | "-c" => index += 2,
            token if token.starts_with('-') => index += 1,
            _ => break,
        }
    }
    let Some(subcommand) = args.get(index).copied() else {
        return false;
    };
    if !READ_ONLY_GIT_SUBCOMMANDS.contains(&subcommand) {
        return false;
    }
    let rest = &args[index + 1..];
    // These subcommands share their name with mutating forms but only the
    // bare/verbose listing forms read: `git remote update|add|remove`,
    // `git branch <new>`, `git tag <new>`, `git worktree add|remove`,
    // `git config user.email x` writes, `git stash push`. Allowlisted
    // mutating verbs anywhere in the rest disqualify the segment.
    const MUTATING_GIT_VERBS: [&str; 14] = [
        "add", "remove", "update", "push", "pull", "fetch", "set-url", "rename", "prune", "create",
        "delete", "set-head", "edit", "unset",
    ];
    if rest.iter().any(|t| MUTATING_GIT_VERBS.contains(t)) {
        return false;
    }
    match subcommand {
        "remote" => rest
            .iter()
            .all(|t| !t.starts_with('-') || *t == "-v" || *t == "--verbose"),
        // `git branch` / `git tag` write with a positional name argument;
        // listings carry only flags (`-a`, `-v`, `--list`).
        "branch" | "tag" => rest.iter().all(|t| t.starts_with('-')),
        "worktree" => rest.is_empty(),
        "config" => rest.iter().all(|t| t.starts_with('-')),
        "stash" => rest.is_empty(),
        _ => true,
    }
}

/// Whether one `ApprovalRequest` is read-only shell work: a terminal-like
/// tool whose exact command (target, or the `command` argument) is read-only.
/// Non-terminal tools never qualify — their mutating/read-only split is the
/// registry's job (`is_mutating_call`), not a string scan here.
pub fn is_read_only_request(request: &ApprovalRequest) -> bool {
    if !is_terminal_like_tool(&request.tool) {
        return false;
    }
    is_read_only_call(&request.tool, &request.arguments, request.target.as_deref())
}

/// Whether one `(tool, arguments, target)` is read-only shell work. Wired at
/// every layer that can misfire on inspection commands: the terminal tool's
/// per-call mutability, the agent gate's `auto`-decider lane, and both
/// approvers' judge step. Read-only means the user instruction gate has
/// nothing to enforce — there is nothing to violate.
pub fn is_read_only_call(tool: &str, arguments: &serde_json::Value, target: Option<&str>) -> bool {
    if !is_terminal_like_tool(tool) {
        return false;
    }
    // The tool may have rewritten the command (`rtk` prefix) before preview;
    // judge the target when present, else the raw argument command(s).
    let has_command_arg = command_strings(arguments)
        .iter()
        .any(|command| is_read_only_command(command));
    match target.map(str::trim) {
        Some(t) if !t.is_empty() => is_read_only_command(t),
        _ => has_command_arg,
    }
}

/// Token budget for the decider's recent-conversation excerpt (≈ 40k chars at
/// the harness's rough 4-chars-per-token estimate).
pub const DECIDER_CONTEXT_BUDGET_TOKENS: usize = 10_000;

/// Build the decider's recent-conversation excerpt from the live transcript.
///
/// Walks newest-first and backfills older steps into whatever budget the
/// newest messages left, so a long session still shows the user turn that
/// started it rather than only the last few tool results. Each message is
/// rendered on one line (`user:` / `assistant:` / `tool <name>:`), capped
/// per message so one huge tool result cannot eat the whole budget; the
/// rendered block is truncated to the budget (head elided, tail kept — the
/// newest steps matter most). Reasoning text and image data URLs never
/// enter the excerpt. Returns `None` when nothing usable remains.
pub fn recent_conversation_context(messages: &[crate::types::Message]) -> Option<String> {
    const PER_MESSAGE_CHARS: usize = 1_200;
    const MAX_FLOOR_CHARS: usize = 4_096;
    let budget_chars = DECIDER_CONTEXT_BUDGET_TOKENS.saturating_mul(4);
    let mut lines: Vec<String> = Vec::new();
    let mut used = 0usize;
    for message in messages.iter().rev() {
        let label = match message.role {
            crate::types::Role::System => continue,
            crate::types::Role::User => "user".to_string(),
            crate::types::Role::Assistant => {
                if !message.tool_calls.is_empty() {
                    // The pending call is judged on its own below; earlier
                    // calls in this excerpt just show their tools.
                    let names: Vec<&str> =
                        message.tool_calls.iter().map(|c| c.name.as_str()).collect();
                    format!("assistant called {}", names.join("+"))
                } else {
                    "assistant".to_string()
                }
            }
            crate::types::Role::Tool => "tool".to_string(),
        };
        let body = message
            .content
            .as_deref()
            .or_else(|| message.tool_result.as_ref().map(|r| r.content.as_str()))
            .unwrap_or("");
        let body = strip_image_payloads(body);
        let body = body.trim();
        if body.is_empty() && matches!(message.role, crate::types::Role::Assistant) {
            continue;
        }
        let mut text: String = body.chars().take(PER_MESSAGE_CHARS).collect();
        if body.chars().count() > PER_MESSAGE_CHARS {
            text.push_str(" …[truncated]");
        }
        let line = format!("{label}: {text}");
        let cost = line.chars().count() + 1;
        if used + cost > budget_chars {
            if lines.len() < 3 || used + cost <= budget_chars {
                // Keep at least the newest few steps even when over budget;
                // the final head-elision below enforces the hard cap.
            } else {
                break;
            }
        }
        used += cost;
        lines.push(line);
        if used >= budget_chars && lines.len() >= 3 {
            break;
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.reverse();
    let joined = lines.join("\n");
    let out = if joined.chars().count() > budget_chars {
        // Head elision: keep the newest tail within budget.
        let keep = budget_chars.saturating_sub(MAX_FLOOR_CHARS.min(64));
        let tail_start = joined
            .char_indices()
            .nth(joined.chars().count().saturating_sub(keep))
            .map(|(i, _)| i)
            .unwrap_or(0);
        let tail = &joined[tail_start..];
        format!(
            "…[earlier conversation elided]\n{}",
            tail.trim_start_matches('\n')
        )
    } else {
        joined
    };
    let out = out.trim();
    (!out.is_empty()).then(|| out.to_string())
}

/// Drop data-URL image payloads from a message body before it enters any
/// excerpt: they are tens of thousands of base64 chars of noise here.
fn strip_image_payloads(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.contains("data:image") {
                "[image attachment omitted]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_destructive_request(request: &ApprovalRequest) -> bool {
    if is_destructive_call(&request.tool, &request.arguments) {
        return true;
    }
    // The preview target of a terminal-like call is the exact command that
    // will run; approvers must judge that text, not only the argument blob.
    request.target.as_deref().is_some_and(|target| {
        is_terminal_like_tool(&request.tool) && is_destructive_command(target)
    })
}

/// Whether one shell command string is destructive. Segments split on
/// `;`, `&&`, `||`, `|` and newlines are judged independently, because
/// `cargo test && rm -rf build` is destructive in its second half.
pub fn is_destructive_command(command: &str) -> bool {
    let normalized = command.replace("&&", ";").replace("||", ";");
    normalized
        .split([';', '|', '\n', '\r'])
        .any(is_destructive_segment)
}

fn is_destructive_segment(segment: &str) -> bool {
    let segment = segment.trim();
    if segment.is_empty() {
        return false;
    }
    // Output redirection overwrites a file (`>`, `>>`, `2>`). `->`, `>=`
    // and `>&` (fd duplication) are not file overwrites.
    let bytes = segment.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'>' {
            continue;
        }
        let prev = index.checked_sub(1).map(|i| bytes[i]);
        let next = bytes.get(index + 1).copied();
        if matches!(prev, Some(b'-') | Some(b'=')) || matches!(next, Some(b'=') | Some(b'&')) {
            continue;
        }
        return true;
    }

    let tokens: Vec<&str> = segment.split_whitespace().collect();
    // Skip leading `env` and `NAME=value` assignments to find the command.
    let mut start = 0;
    while start < tokens.len() {
        let token = tokens[start];
        let is_assignment = token.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        if token == "env" || is_assignment {
            start += 1;
        } else {
            break;
        }
    }
    let Some(first) = tokens.get(start).copied() else {
        return false;
    };
    fn basename(token: &str) -> &str {
        token.rsplit('/').next().unwrap_or(token)
    }
    let command = basename(first.trim_matches(|c| c == '(' || c == '{'));

    if DESTRUCTIVE_FIRST_TOKENS.contains(&command) || command == "tee" || command == "chown" {
        return true;
    }
    match command {
        "find" => tokens.contains(&"-delete"),
        "chmod" => tokens.iter().any(|token| {
            *token == "-R"
                || *token == "--recursive"
                || (token.starts_with('-') && token.contains('R') && !token.starts_with("--"))
        }),
        "git" => is_destructive_git(&tokens[start + 1..]),
        _ => false,
    }
}

fn is_destructive_git(args: &[&str]) -> bool {
    // Skip git's own flags (`git -C <path> push ...`) to find the subcommand.
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "-C" | "-c" => index += 2,
            token if token.starts_with('-') => index += 1,
            _ => break,
        }
    }
    let Some(subcommand) = args.get(index).copied() else {
        return false;
    };
    let rest = &args[index + 1..];
    let has_flag = |wanted: &str| rest.contains(&wanted);
    match subcommand {
        "clean" => {
            has_flag("--force")
                || rest.iter().any(|token| {
                    token.starts_with('-') && !token.starts_with("--") && token.contains('f')
                })
        }
        "reset" => has_flag("--hard"),
        "checkout" => has_flag("--"),
        "restore" => true,
        "push" => has_flag("--force") || has_flag("--force-with-lease") || has_flag("-f"),
        _ => false,
    }
}

/// Per-session approval policy: the `/approvals` axis.
///
/// This is deliberately separate from the working mode
/// ([`crate::work::WorkingMode`]). Approvals decide whether a mutating call
/// runs; the working mode decides what a session does after a turn. Toggling
/// approvals never changes the mode, and changing the mode never changes
/// approvals. A hard `tools.approval = deny` in config always wins over a
/// session "off" (see [`SessionApprovalPolicy::deny_all`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionApprovalPolicy {
    /// Follow `tools.approval` from config.
    #[default]
    Inherited,
    /// Ask the human for every mutating call, whatever config says short of deny.
    Ask,
    /// Run ordinary mutations silently; prompt only for destructive calls.
    Auto,
    /// Run mutating calls without asking for this session (`/approvals off`).
    /// The legacy serialized name `allow_all_session` is kept as an alias so
    /// stored policies from before the `yolo` rename still deserialize.
    #[serde(alias = "allow_all_session")]
    Yolo,
    /// Refuse every mutating call for this session without asking.
    DenyAllSession,
}

impl SessionApprovalPolicy {
    /// The level this policy resolves to against `config`. A hard
    /// `tools.approval = deny` is a ceiling no session policy escapes.
    pub fn effective_level(self, config: ApprovalMode) -> ApprovalLevel {
        if config == ApprovalMode::Deny {
            return ApprovalLevel::Deny;
        }
        match self {
            SessionApprovalPolicy::Inherited => match config {
                ApprovalMode::Ask => ApprovalLevel::Ask,
                ApprovalMode::Allow => ApprovalLevel::Yolo,
                ApprovalMode::Deny => ApprovalLevel::Deny,
            },
            SessionApprovalPolicy::Ask => ApprovalLevel::Ask,
            SessionApprovalPolicy::Auto => ApprovalLevel::Auto,
            SessionApprovalPolicy::Yolo => ApprovalLevel::Yolo,
            SessionApprovalPolicy::DenyAllSession => ApprovalLevel::Deny,
        }
    }

    /// The explicit session policy for an effective level.
    pub fn from_level(level: ApprovalLevel) -> Self {
        match level {
            ApprovalLevel::Ask => SessionApprovalPolicy::Ask,
            ApprovalLevel::Auto => SessionApprovalPolicy::Auto,
            ApprovalLevel::Yolo => SessionApprovalPolicy::Yolo,
            ApprovalLevel::Deny => SessionApprovalPolicy::DenyAllSession,
        }
    }

    /// The next policy in the ask -> auto -> yolo cycle, against `config`.
    /// A hard config deny leaves the policy untouched (the UI surfaces the
    /// error); cycling never lets a session escape that ceiling.
    pub fn cycled(self, config: ApprovalMode) -> Self {
        match self.effective_level(config).cycle() {
            ApprovalLevel::Deny => self,
            level => Self::from_level(level),
        }
    }

    /// The previous policy in the cycle, against `config`.
    pub fn prev_cycled(self, config: ApprovalMode) -> Self {
        match self.effective_level(config).prev() {
            ApprovalLevel::Deny => self,
            level => Self::from_level(level),
        }
    }

    /// Whether the gate is on at all (a human is asked / denials are possible).
    /// Everything except `yolo` keeps it on — including `auto`, which still
    /// prompts for destructive calls.
    pub fn approvals_enabled(self, config: ApprovalMode) -> bool {
        self.effective_level(config) != ApprovalLevel::Yolo
    }

    /// Whether mutating calls run without asking. True only at `yolo`:
    /// the legacy `allow_all_session` bool mirror must stay false in
    /// `auto`, or destructive calls would slip past the old approvers.
    pub fn is_allow_all(self, config: ApprovalMode) -> bool {
        self.effective_level(config) == ApprovalLevel::Yolo
    }

    /// Whether every mutating call is refused without asking. A hard
    /// `tools.approval = deny` cannot be overridden off by a session policy.
    pub fn deny_all(self, config: ApprovalMode) -> bool {
        self.effective_level(config) == ApprovalLevel::Deny
    }

    /// The policy that turns approvals on (true) or off (false) for a session.
    pub fn from_enabled(enabled: bool) -> Self {
        if enabled {
            SessionApprovalPolicy::Ask
        } else {
            SessionApprovalPolicy::Yolo
        }
    }

    /// Flip the effective on/off state against `config`.
    pub fn toggled(self, config: ApprovalMode) -> Self {
        Self::from_enabled(!self.approvals_enabled(config))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SessionApprovalPolicy::Inherited => "inherited",
            SessionApprovalPolicy::Ask => "ask",
            SessionApprovalPolicy::Auto => "auto",
            SessionApprovalPolicy::Yolo => "yolo",
            SessionApprovalPolicy::DenyAllSession => "deny_all_session",
        }
    }

    /// The stored-string form written to the session row
    /// (`sessions.approval_policy`, see [`Self::as_str`]). Unknown or empty
    /// values fall back to [`Self::Inherited`] so a hand-edited or legacy
    /// row resumes on the config default instead of failing to open.
    pub fn parse_stored(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ask" => SessionApprovalPolicy::Ask,
            "auto" => SessionApprovalPolicy::Auto,
            "yolo" | "allow_all_session" => SessionApprovalPolicy::Yolo,
            "deny_all_session" | "deny" => SessionApprovalPolicy::DenyAllSession,
            _ => SessionApprovalPolicy::Inherited,
        }
    }
}

/// Shared, lockable cell holding one session's approval policy.
pub type ApprovalPolicyCell = Arc<std::sync::Mutex<SessionApprovalPolicy>>;

pub fn new_approval_policy_cell(policy: SessionApprovalPolicy) -> ApprovalPolicyCell {
    Arc::new(std::sync::Mutex::new(policy))
}

pub fn approval_policy_of(cell: &ApprovalPolicyCell) -> SessionApprovalPolicy {
    *cell.lock().unwrap_or_else(|e| e.into_inner())
}

/// Set the session approval level in the cell and mirror it into the legacy
/// `allow_all_session` bool the existing approvers read (true only at
/// `yolo`). Returns the new policy. A hard config deny keeps the gate
/// effectively on regardless.
pub fn set_approval_level(
    cell: &ApprovalPolicyCell,
    allow_all: &std::sync::atomic::AtomicBool,
    config: ApprovalMode,
    level: ApprovalLevel,
) -> SessionApprovalPolicy {
    let policy = SessionApprovalPolicy::from_level(level);
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = policy;
    allow_all.store(
        policy.is_allow_all(config),
        std::sync::atomic::Ordering::SeqCst,
    );
    policy
}

/// Set `/approvals` on/off in the cell and mirror it into the legacy
/// `allow_all_session` bool the existing approvers read. Returns the new
/// policy. A hard config deny keeps the gate effectively on regardless.
pub fn set_approvals_enabled(
    cell: &ApprovalPolicyCell,
    allow_all: &std::sync::atomic::AtomicBool,
    config: ApprovalMode,
    enabled: bool,
) -> SessionApprovalPolicy {
    let level = if enabled {
        ApprovalLevel::Ask
    } else {
        ApprovalLevel::Yolo
    };
    set_approval_level(cell, allow_all, config, level)
}

/// How one approval request resolved, for observers (the Work loop) that
/// react to outcomes without knowing approval internals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Run,
    Deny,
}

pub fn outcome_of(decision: &ApprovalDecision) -> ApprovalOutcome {
    match decision {
        ApprovalDecision::Run | ApprovalDecision::RunWithArguments(_) => ApprovalOutcome::Run,
        ApprovalDecision::Deny | ApprovalDecision::DenyWithFeedback(_) => ApprovalOutcome::Deny,
    }
}

/// Approval counters shared between an approver and its session owner.
/// The Work loop reads `consecutive_denials` at turn end to decide whether
/// to pause; approvers themselves stay mode-agnostic.
#[derive(Debug, Clone, Default)]
pub struct ApprovalStats {
    pub consecutive_denials: Arc<std::sync::atomic::AtomicUsize>,
    pub total_denials: Arc<std::sync::atomic::AtomicUsize>,
    pub total_runs: Arc<std::sync::atomic::AtomicUsize>,
}

impl ApprovalStats {
    pub fn record(&self, outcome: ApprovalOutcome) {
        use std::sync::atomic::Ordering::SeqCst;
        match outcome {
            ApprovalOutcome::Run => {
                self.consecutive_denials.store(0, SeqCst);
                self.total_runs.fetch_add(1, SeqCst);
            }
            ApprovalOutcome::Deny => {
                self.consecutive_denials.fetch_add(1, SeqCst);
                self.total_denials.fetch_add(1, SeqCst);
            }
        }
    }

    pub fn consecutive_denials(&self) -> usize {
        self.consecutive_denials
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The gate knobs the agent loop needs, resolved from `tools.approval_timeout_secs` and
/// `tools.mutating_overrides`.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalSettings {
    /// No answer within this window counts as a denial.
    pub timeout: Duration,
    /// Tool names the gate must treat as mutating even when the tool says otherwise.
    pub mutating_overrides: Vec<String>,
    /// True when the session's approver carries an `auto` decision model. Lets the gate route
    /// rule-allowed mutating calls through the approver for judging instead of running them
    /// silently; read-only calls are unaffected.
    pub auto_decider_active: bool,
}

impl Default for ApprovalSettings {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS),
            mutating_overrides: Vec::new(),
            auto_decider_active: false,
        }
    }
}

/// One decision-model verdict in `auto` mode, parsed from the model's strict reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionVerdict {
    /// The call obeys every priority instruction (or none clearly applies): run it.
    Run,
    /// The call violates an instruction. The reason is fed back to the agent so it can reroute.
    Deny(String),
}

/// System prompt for the `auto` decider. The reply contract is intentionally tiny — one word,
/// optionally followed by `:` and a one-line reason — so parsing is deterministic and a rambling
/// reply counts as "did not decide" rather than being guessed at.
pub const DECIDER_SYSTEM_PROMPT: &str = "You are the approval decider for a coding agent in Luna. \
     You are given the user's priority instructions and one pending mutating tool call. \
     Reply with exactly one line: RUN if the call obeys every priority instruction (or no \
     instruction clearly applies to it), or DENY: <one-line reason naming the violated \
     instruction> if it violates any of them. No other text, no markdown, no explanation. \
     A read-only call — inspecting files, git status/log/diff, listing, searching — \
     violates no instruction: always RUN it, even if an instruction elsewhere demands \
     online builds or review. Only judge the call in front of you.";

/// The user prompt handed to the decider: the active instructions first (they are the law here),
/// then the call — tool, exact target/command, diff when present, and the argument keys so the
/// model can see e.g. a `workdir` or `background` flag without the full argument blob.
pub fn build_decision_prompt(request: &ApprovalRequest, instructions: &[String]) -> String {
    let mut prompt = String::from("Priority instructions (enforce ALL of these):\n");
    for (index, body) in instructions.iter().enumerate() {
        prompt.push_str(&format!("{}. {}\n", index + 1, body.trim()));
    }
    // Recent conversation first: it explains *why* this call exists this turn
    // (usually a read/inspection request), which is what stops a builds
    // instruction from being parroted at a `git branch` call.
    if let Some(context) = request.context.as_deref().map(str::trim) {
        if !context.is_empty() {
            prompt.push_str("\nRecent conversation (oldest first, newest last):\n");
            prompt.push_str(context);
            prompt.push('\n');
        }
    }
    prompt.push_str("\nPending mutating tool call:\n");
    prompt.push_str(&format!("Tool: {}\n", request.tool));
    match request.target.as_deref().map(str::trim) {
        Some(target) if !target.is_empty() => {
            prompt.push_str(&format!("Target/command: {target}\n"))
        }
        _ => prompt.push_str("Target/command: (none provided)\n"),
    }
    if let Some(diff) = request.diff.as_deref().map(str::trim) {
        if !diff.is_empty() {
            prompt.push_str("Diff preview:\n");
            prompt.push_str(diff);
            prompt.push('\n');
        }
    }
    let keys: Vec<&str> = request
        .arguments
        .as_object()
        .map(|object| object.keys().map(String::as_str).collect())
        .unwrap_or_default();
    if !keys.is_empty() {
        prompt.push_str(&format!("Argument keys: {}\n", keys.join(", ")));
    }
    prompt.push_str(
        "\nRemember: exactly one line back — RUN, or DENY: <reason>. DENY only \
         when a specific listed instruction clearly applies to this exact \
         command; if none clearly applies, RUN.",
    );
    prompt.push('\n');
    prompt
}

/// Parse a decider reply. Accepts a bare `RUN`, or a line starting `DENY` optionally followed by
/// `:`/`-` and the reason; leading markdown fences/bullets and surrounding prose lines are
/// skipped. Anything else — empty, a question, free-form reasoning — is `None`: the caller treats
/// it as "did not decide" and falls back to the human rather than guessing.
pub fn parse_decision_reply(text: &str) -> Option<DecisionVerdict> {
    for raw_line in text.lines() {
        let line = raw_line
            .trim()
            .trim_start_matches(['-', '*', '`', '#', ' ']);
        let upper = line.to_ascii_uppercase();
        if upper == "RUN" || upper == "RUN." || upper == "APPROVE" || upper == "APPROVED" {
            return Some(DecisionVerdict::Run);
        }
        if let Some(rest) = upper.strip_prefix("DENY") {
            // Trim whitespace first, then the separator: `DENY - reason` is as valid as
            // `DENY: reason`, and a dash left in the reason would read like a bullet.
            let rest = rest.trim_start().trim_start_matches([':', '-', '.']);
            let rest = rest.trim_start();
            let reason = line
                .get(line.len().saturating_sub(rest.len())..)
                .unwrap_or("")
                .trim()
                .to_string();
            let reason = if reason.is_empty() {
                "violates a priority instruction".to_string()
            } else {
                reason
            };
            return Some(DecisionVerdict::Deny(reason));
        }
        if let Some(rest) = upper.strip_prefix("DENIED") {
            let rest = rest.trim_start().trim_start_matches([':', '-', '.']);
            let reason = if rest.trim().is_empty() {
                "violates a priority instruction".to_string()
            } else {
                rest.trim().to_string()
            };
            return Some(DecisionVerdict::Deny(reason));
        }
    }
    None
}

/// What a tool contributes to the prompt before it runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolPreview {
    pub target: Option<String>,
    pub diff: Option<String>,
}

/// A unified diff of `old` → `new`, labelled with `path`, for a human to read before saying yes.
pub fn unified_diff(old: &str, new: &str, path: &str) -> String {
    use similar::TextDiff;

    TextDiff::from_lines(old, new)
        .unified_diff()
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decider_prompt_carries_instructions_conversation_context_and_command() {
        let messages = vec![
            crate::types::Message::user("check the branches please"),
            crate::types::Message::user("and run the tests after"),
        ];
        let context = recent_conversation_context(&messages).expect("excerpt from two user turns");
        let request = ApprovalRequest {
            tool: "terminal".to_string(),
            call_id: "c1".to_string(),
            target: Some("cargo build --release".to_string()),
            diff: None,
            arguments: serde_json::json!({"command": "cargo build --release", "workdir": "app"}),
            fallback_reason: None,
            context: Some(context),
        };
        let prompt = build_decision_prompt(
            &request,
            &["Deny local builds — tests/builds must run on GitHub Actions".to_string()],
        );
        assert!(prompt.contains("Deny local builds"), "{prompt}");
        assert!(
            prompt.contains("1. Deny local builds"),
            "numbered: {prompt}"
        );
        assert!(
            prompt.contains("Recent conversation"),
            "context block present: {prompt}"
        );
        assert!(prompt.contains("check the branches"), "{prompt}");
        assert!(prompt.contains("cargo build --release"), "{prompt}");
        assert!(prompt.contains("workdir"), "argument keys: {prompt}");
        assert!(prompt.contains("DENY: <reason>"), "{prompt}");
    }

    #[test]
    fn recent_conversation_context_backfills_older_steps_within_budget() {
        // 40 small user turns: all must fit (well under the 10k-token
        // budget) and stay oldest-first, newest last.
        let messages: Vec<_> = (0..40)
            .map(|i| crate::types::Message::user(format!("step {i} do the thing")))
            .collect();
        let excerpt = recent_conversation_context(&messages).expect("excerpt");
        assert!(excerpt.contains("step 0"), "{excerpt}");
        assert!(excerpt.contains("step 39"), "{excerpt}");
        let first = excerpt.find("step 0").unwrap();
        let last = excerpt.find("step 39").unwrap();
        assert!(first < last, "oldest first, newest last: {excerpt}");
        assert!(
            excerpt.chars().count() <= DECIDER_CONTEXT_BUDGET_TOKENS * 4,
            "excerpt within the 10k-token budget"
        );
    }

    #[test]
    fn recent_conversation_context_truncates_and_keeps_newest_steps() {
        // One huge newest message must not push the user request out: the
        // excerpt stays within budget and keeps the newest content.
        let mut messages = vec![crate::types::Message::user("original request: investigate")];
        messages.push(crate::types::Message::user("w".repeat(50_000)));
        let excerpt = recent_conversation_context(&messages).expect("excerpt");
        assert!(
            excerpt.chars().count() <= DECIDER_CONTEXT_BUDGET_TOKENS * 4,
            "excerpt within the 10k-token budget: {} chars",
            excerpt.chars().count()
        );
        assert!(
            excerpt.contains("wwww") || excerpt.contains("original request"),
            "newest steps are kept after elision: {excerpt}"
        );
    }

    #[test]
    fn decider_reply_parses_run_and_deny_and_rejects_prose() {
        assert_eq!(parse_decision_reply("RUN"), Some(DecisionVerdict::Run));
        assert_eq!(parse_decision_reply("  run.\n"), Some(DecisionVerdict::Run));
        assert_eq!(
            parse_decision_reply("DENY: local builds are blocked"),
            Some(DecisionVerdict::Deny(
                "local builds are blocked".to_string()
            ))
        );
        assert_eq!(
            parse_decision_reply("```\nDENY - use GitHub Actions\n```"),
            Some(DecisionVerdict::Deny("use GitHub Actions".to_string()))
        );
        assert_eq!(
            parse_decision_reply("DENY"),
            Some(DecisionVerdict::Deny(
                "violates a priority instruction".to_string()
            ))
        );
        // A rambling reply is "did not decide", never a guessed verdict.
        assert_eq!(parse_decision_reply(""), None);
        assert_eq!(
            parse_decision_reply("Let me think about whether this violates anything"),
            None
        );
    }

    #[test]
    fn auto_decider_configured_needs_both_the_model_and_an_instruction() {
        let mut tools = crate::config::ToolsSettings::default();
        assert!(!tools.auto_decider_configured(1), "no model pair yet");
        tools.approval_provider = Some("openai".to_string());
        tools.approval_model = Some("gpt-5".to_string());
        assert!(
            !tools.auto_decider_configured(0),
            "a model with nothing to enforce is not configured"
        );
        assert!(tools.auto_decider_configured(1));
        // Blank strings are not a choice.
        tools.approval_model = Some("   ".to_string());
        assert_eq!(tools.explicit_approval_model(), None);
        assert!(!tools.auto_decider_configured(1));
    }

    #[test]
    fn unified_diff_marks_the_changed_lines() {
        let diff = unified_diff("one\ntwo\n", "one\nthree\n", "notes.txt");

        assert!(diff.contains("--- a/notes.txt"), "{diff}");
        assert!(diff.contains("+++ b/notes.txt"), "{diff}");
        assert!(diff.contains("-two"), "{diff}");
        assert!(diff.contains("+three"), "{diff}");
        assert!(diff.contains(" one"), "{diff}");
    }

    #[test]
    fn unified_diff_of_identical_text_has_no_hunks() {
        let diff = unified_diff("same\n", "same\n", "notes.txt");

        assert!(!diff.contains("@@"), "{diff}");
    }

    #[test]
    fn approval_mode_parses_the_three_documented_values() {
        for (text, expected) in [
            ("ask", ApprovalMode::Ask),
            ("allow", ApprovalMode::Allow),
            ("deny", ApprovalMode::Deny),
        ] {
            let parsed: ApprovalMode = serde_yaml::from_str(text).unwrap();
            assert_eq!(parsed, expected);
        }
    }

    #[test]
    fn session_policy_matrix_against_config() {
        use SessionApprovalPolicy as P;
        // Inherited follows config.
        assert!(P::Inherited.approvals_enabled(ApprovalMode::Ask));
        assert!(!P::Inherited.approvals_enabled(ApprovalMode::Allow));
        assert!(P::Inherited.approvals_enabled(ApprovalMode::Deny));
        assert!(P::Inherited.is_allow_all(ApprovalMode::Allow));
        assert!(P::Inherited.deny_all(ApprovalMode::Deny));
        assert_eq!(
            P::Inherited.effective_level(ApprovalMode::Ask),
            ApprovalLevel::Ask
        );
        assert_eq!(
            P::Inherited.effective_level(ApprovalMode::Allow),
            ApprovalLevel::Yolo
        );
        assert_eq!(
            P::Inherited.effective_level(ApprovalMode::Deny),
            ApprovalLevel::Deny
        );
        // Session off (yolo) bypasses Ask but never a hard deny.
        assert!(!P::Yolo.approvals_enabled(ApprovalMode::Ask));
        assert!(P::Yolo.is_allow_all(ApprovalMode::Ask));
        assert!(P::Yolo.deny_all(ApprovalMode::Deny));
        assert!(!P::Yolo.is_allow_all(ApprovalMode::Deny));
        // Session on re-enables asking even over config allow.
        assert!(P::Ask.approvals_enabled(ApprovalMode::Allow));
        assert!(!P::Ask.is_allow_all(ApprovalMode::Allow));
        assert_eq!(
            P::Ask.effective_level(ApprovalMode::Allow),
            ApprovalLevel::Ask
        );
        // Auto prompts for destructive calls, so the gate stays on and the
        // legacy allow-all mirror stays false.
        assert_eq!(
            P::Auto.effective_level(ApprovalMode::Ask),
            ApprovalLevel::Auto
        );
        assert!(P::Auto.approvals_enabled(ApprovalMode::Ask));
        assert!(!P::Auto.is_allow_all(ApprovalMode::Ask));
        assert!(!P::Auto.is_allow_all(ApprovalMode::Allow));
        assert!(P::DenyAllSession.deny_all(ApprovalMode::Ask));
        // Deny dominates every session policy.
        for policy in [P::Inherited, P::Ask, P::Auto, P::Yolo, P::DenyAllSession] {
            assert_eq!(
                policy.effective_level(ApprovalMode::Deny),
                ApprovalLevel::Deny,
                "{policy:?} under config deny"
            );
            assert!(policy.deny_all(ApprovalMode::Deny));
            assert!(!policy.is_allow_all(ApprovalMode::Deny));
        }
        // Toggle flips the effective state.
        assert_eq!(P::Inherited.toggled(ApprovalMode::Ask), P::Yolo);
        assert_eq!(P::Yolo.toggled(ApprovalMode::Ask), P::Ask);
        assert_eq!(P::from_enabled(true), P::Ask);
        assert_eq!(P::from_enabled(false), P::Yolo);
        // Cycle walks the effective level; a hard deny never lets it escape.
        assert_eq!(P::Inherited.cycled(ApprovalMode::Ask), P::Auto);
        assert_eq!(P::Auto.cycled(ApprovalMode::Ask), P::Yolo);
        assert_eq!(P::Yolo.cycled(ApprovalMode::Ask), P::Ask);
        assert_eq!(P::Yolo.cycled(ApprovalMode::Deny), P::Yolo);
        assert_eq!(P::Auto.prev_cycled(ApprovalMode::Ask), P::Ask);
        // The legacy serialized name still parses as yolo.
        let legacy: P = serde_yaml::from_str("allow_all_session").unwrap();
        assert_eq!(legacy, P::Yolo);
        // Stored-string round-trip (the sessions.approval_policy column).
        for policy in [P::Inherited, P::Ask, P::Auto, P::Yolo, P::DenyAllSession] {
            assert_eq!(P::parse_stored(policy.as_str()), policy);
        }
        assert_eq!(P::parse_stored(""), P::Inherited);
        assert_eq!(P::parse_stored("bogus"), P::Inherited);
        assert_eq!(P::parse_stored(" YOLO "), P::Yolo);
    }

    #[test]
    fn approval_level_cycles_and_parses_its_aliases() {
        assert_eq!(ApprovalLevel::Ask.cycle(), ApprovalLevel::Auto);
        assert_eq!(ApprovalLevel::Auto.cycle(), ApprovalLevel::Yolo);
        assert_eq!(ApprovalLevel::Yolo.cycle(), ApprovalLevel::Ask);
        assert_eq!(ApprovalLevel::Deny.cycle(), ApprovalLevel::Deny);
        assert_eq!(ApprovalLevel::Ask.prev(), ApprovalLevel::Yolo);
        assert_eq!(ApprovalLevel::Auto.prev(), ApprovalLevel::Ask);
        assert_eq!(ApprovalLevel::Yolo.prev(), ApprovalLevel::Auto);
        for (text, expected) in [
            ("ask", ApprovalLevel::Ask),
            ("on", ApprovalLevel::Ask),
            ("auto", ApprovalLevel::Auto),
            ("default", ApprovalLevel::Auto),
            ("guarded", ApprovalLevel::Auto),
            ("yolo", ApprovalLevel::Yolo),
            ("off", ApprovalLevel::Yolo),
            ("allow", ApprovalLevel::Yolo),
            ("deny", ApprovalLevel::Deny),
            (" Auto ", ApprovalLevel::Auto),
        ] {
            assert_eq!(
                ApprovalLevel::parse_lossy(text).unwrap(),
                expected,
                "{text}"
            );
        }
        assert!(ApprovalLevel::parse_lossy("loud").is_err());
    }

    #[test]
    fn destructive_classifier_matches_the_documented_table() {
        let destructive = [
            ("terminal", serde_json::json!({"command": "rm -rf build"})),
            ("terminal", serde_json::json!({"command": "git clean -fdx"})),
            (
                "terminal",
                serde_json::json!({"command": "git push --force origin main"}),
            ),
            ("terminal", serde_json::json!({"command": "git push -f"})),
            (
                "terminal",
                serde_json::json!({"command": "git reset --hard HEAD~1"}),
            ),
            (
                "terminal",
                serde_json::json!({"command": "git checkout -- src/lib.rs"}),
            ),
            ("terminal", serde_json::json!({"command": "git restore ."})),
            (
                "terminal",
                serde_json::json!({"command": "sudo systemctl restart x"}),
            ),
            ("terminal", serde_json::json!({"command": "find . -delete"})),
            (
                "terminal",
                serde_json::json!({"command": "echo hi > out.txt"}),
            ),
            (
                "terminal",
                serde_json::json!({"command": "cargo test && rm -rf build"}),
            ),
            ("terminal", serde_json::json!({"command": "/bin/rm x"})),
            ("terminal", serde_json::json!({"command": "chmod -R 777 ."})),
            ("terminal", serde_json::json!({"command": "tee out.txt"})),
            ("delete_note", serde_json::json!({"id": "n1"})),
            ("memory_delete_record", serde_json::json!({})),
            ("plugin_remove", serde_json::json!({})),
        ];
        for (tool, arguments) in destructive {
            assert!(
                is_destructive_call(tool, &arguments),
                "{tool} {arguments} must be destructive"
            );
        }
        let ordinary = [
            ("terminal", serde_json::json!({"command": "cargo test"})),
            ("terminal", serde_json::json!({"command": "ls -la"})),
            ("terminal", serde_json::json!({"command": "git status"})),
            (
                "terminal",
                serde_json::json!({"command": "git push origin main"}),
            ),
            ("terminal", serde_json::json!({"command": "ls 2>&1 | head"})),
            (
                "write_file",
                serde_json::json!({"path": "a.md", "content": "rm -rf > not a shell command"}),
            ),
            (
                "patch",
                serde_json::json!({"path": "a.md", "oldString": "x", "newString": "y"}),
            ),
            (
                "save_note",
                serde_json::json!({"title": "t", "content": "delete this later"}),
            ),
        ];
        for (tool, arguments) in ordinary {
            assert!(
                !is_destructive_call(tool, &arguments),
                "{tool} {arguments} must be ordinary"
            );
        }
    }

    #[test]
    fn read_only_classifier_accepts_inspection_and_rejects_builds() {
        let read_only = [
            "git branch",
            "git status",
            "git log --oneline -5",
            "git -C app status",
            "git diff HEAD",
            "ls -la",
            "cat Cargo.toml",
            "cat Cargo.toml | head -20",
            "git status && git branch",
            "echo done",
            "find . -name '*.rs'",
            "git config --list",
        ];
        for command in read_only {
            assert!(is_read_only_command(command), "{command} must be read-only");
        }
        let mutating = [
            "cargo build",
            "cargo test",
            "cargo clippy",
            "git push origin main",
            "git checkout -- src/lib.rs",
            "git remote update",
            "git remote add evil https://example.com",
            "git branch new-feature",
            "git tag v1.0",
            "git worktree add ../wt main",
            "git config user.email x@y.z",
            "git stash push -m wip",
            "rm -rf build",
            "echo hi > out.txt",
            "echo $(cargo build)",
            "ls > out.txt",
            "sudo systemctl restart x",
            "",
            "unknown_binary --flag",
        ];
        for command in mutating {
            assert!(!is_read_only_command(command), "{command} must be mutating");
        }
    }

    #[test]
    fn read_only_request_only_qualifies_terminal_shell_work() {
        let git_branch = ApprovalRequest {
            tool: "terminal".to_string(),
            call_id: "c1".to_string(),
            target: Some("git branch".to_string()),
            arguments: serde_json::json!({"command": "git branch"}),
            ..Default::default()
        };
        assert!(is_read_only_request(&git_branch));
        assert!(is_read_only_call(
            "terminal",
            &serde_json::json!({"command": "ls"}),
            None
        ));
        let build = ApprovalRequest {
            tool: "terminal".to_string(),
            arguments: serde_json::json!({"command": "cargo build"}),
            ..Default::default()
        };
        assert!(!is_read_only_request(&build), "builds stay gated");
        let write = ApprovalRequest {
            tool: "write_file".to_string(),
            arguments: serde_json::json!({"path": "a.md", "content": "hi"}),
            ..Default::default()
        };
        assert!(
            !is_read_only_request(&write),
            "non-terminal tools are never read-only here"
        );
    }

    #[test]
    fn approval_level_decides_run_by_classification() {
        let ordinary = ApprovalRequest {
            tool: "terminal".to_string(),
            arguments: serde_json::json!({"command": "cargo test"}),
            ..Default::default()
        };
        let destructive = ApprovalRequest {
            tool: "terminal".to_string(),
            arguments: serde_json::json!({"command": "rm -rf build"}),
            ..Default::default()
        };
        let destructive_by_target = ApprovalRequest {
            tool: "terminal".to_string(),
            target: Some("git clean -f".to_string()),
            arguments: serde_json::json!({}),
            ..Default::default()
        };
        assert!(!ApprovalLevel::Ask.decides_run(&ordinary));
        assert!(ApprovalLevel::Auto.decides_run(&ordinary));
        assert!(!ApprovalLevel::Auto.decides_run(&destructive));
        assert!(!ApprovalLevel::Auto.decides_run(&destructive_by_target));
        assert!(ApprovalLevel::Yolo.decides_run(&destructive));
        assert!(!ApprovalLevel::Deny.decides_run(&ordinary));
    }

    #[test]
    fn approval_stats_track_consecutive_denials() {
        let stats = ApprovalStats::default();
        stats.record(ApprovalOutcome::Deny);
        stats.record(ApprovalOutcome::Deny);
        assert_eq!(stats.consecutive_denials(), 2);
        stats.record(ApprovalOutcome::Run);
        assert_eq!(stats.consecutive_denials(), 0);
        assert_eq!(outcome_of(&ApprovalDecision::Deny), ApprovalOutcome::Deny);
        assert_eq!(
            outcome_of(&ApprovalDecision::RunWithArguments(serde_json::json!({}))),
            ApprovalOutcome::Run
        );
    }

    #[tokio::test]
    async fn non_interactive_approver_produces_approval_rejected() {
        let approver = NonInteractive::new("stdin is not a terminal");
        let error = approver
            .approve(&ApprovalRequest::default())
            .await
            .unwrap_err();

        assert!(
            matches!(error, HarnessError::ApprovalRejected(_)),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("stdin is not a terminal"),
            "{error}"
        );
    }
}
