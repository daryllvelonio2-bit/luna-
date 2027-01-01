//! Built-in `github` skill shipped inside Luna Harness.
//!
//! Guides the agent to work with GitHub through the official `gh` CLI via Luna's
//! terminal tool using the user's own authenticated session, with strict safety
//! rules for visible GitHub writes and structured output conventions.

use crate::skills::Skill;

pub const GITHUB_SKILL_NAME: &str = "github";

pub const GITHUB_SKILL_DESCRIPTION: &str =
    "Work with GitHub through the official `gh` CLI — pull requests, issues, GitHub Actions \
     runs and logs, releases, repos, code/issue search, and raw REST/GraphQL API calls via `gh api`. \
     Use for github.com URLs, owner/repo references, CI debugging, PRs, issues, or releases. \
     Don't use for Gerrit, GitLab, or Bitbucket.";

pub const GITHUB_SKILL_INSTRUCTIONS: &str = r#"# GitHub (via `gh` CLI)

All GitHub work in Luna goes through **`gh`**, the official GitHub CLI, invoked via Luna's `terminal` tool. It handles authentication, pagination, and structured JSON output — never scrape `github.com` HTML.

> **GitHub writes are visible to other people.** Comments, reviews, merges, labels, new issues, releases, and workflow dispatches notify watchers and usually cannot be undone. **Never** run write commands unless the user explicitly asked for that specific action, and state what you are about to do before running it. Reading is always fine.

## Setup and Authentication

1. **Check first.** Run:
   ```bash
   gh auth status
   ```
   - On Windows PowerShell, if `gh` is not on `PATH`, check whether it is installed via `Get-Command gh` or standard install locations before assuming it is missing.
   - If `gh` is not installed, tell the user how to install it (`winget install --id GitHub.cli` on Windows, `brew install gh` on macOS, or the official package for Linux).

2. **If not logged in:**
   - Do **not** run interactive `gh auth login` without the user's involvement and **never** ask the user to paste a token into chat.
   - Tell the user Luna can log in for them: the optional GitHub popup in the TUI, `/connect` → "Log in to GitHub (optional)", Settings → Socials → GitHub → "Sign in", or `luna github login` in their terminal. Luna runs `gh auth login` in the browser and shows the one-time code on screen, after which `gh auth status` is green for the rest of the session.
   - If `gh` is missing, tell the user how to install it (`winget install --id GitHub.cli` on Windows, `brew install gh` on macOS, or the official package for Linux), then run `luna github login`.
   - Never print, echo, or log `GH_TOKEN` or the output of `gh auth token`.
   - If `gh` fails with `HTTP 401` (`Bad credentials`), tell the user their token expired or was revoked and ask them to re-run `luna github login` (or `gh auth login`, or update `GH_TOKEN`).

3. **Git over HTTPS (clone, fetch, push):**
   - Before cloning, check if the repository already exists in the current workspace.
   - Prefer `gh repo clone owner/repo` and `gh pr checkout <num>` so Git uses `gh`'s configured credentials when available.
   - Run plain `git` commands (`fetch`, `pull`, `push`) cleanly. Do not run `gh auth setup-git` unless the user asks for it.
   - If `git` asks for credentials, ask the user to complete GitHub authentication in their terminal.
   - If `git commit` asks who you are, ask the user which `user.name` and `user.email` to use and configure them with `git config --global` (or repo-local `git config` if they prefer).

## Contributing a Change

Inside a checkout:

```bash
git checkout -b my-branch
git commit -am "..."
git push -u origin my-branch
```

Then open a pull request:

```bash
gh pr create --base main --head my-branch --title "..." --body "..."
```

If GraphQL write commands (`gh pr create`, `gh pr comment`, `gh issue create`) return `HTTP 403` because of strict GraphQL restrictions, fall back to the REST API:

```bash
gh api -X POST repos/{owner}/{repo}/pulls -f title="..." -f body="..." -f head=my-branch -f base=main
gh api -X POST repos/{owner}/{repo}/issues/{number}/comments -f body="..."
```

- Push to a feature branch and open a PR; **do not** push directly to `main` or `master` unless the user asks.
- If you lack push access, ask before running `gh repo fork --remote` to create a fork and push there.

For a small single-file edit without cloning (the existing file `sha` is required on update):

```bash
BASE_SHA=$(gh api repos/{owner}/{repo}/git/ref/heads/main --jq .object.sha)
gh api -X POST repos/{owner}/{repo}/git/refs -f ref=refs/heads/my-branch -f sha="$BASE_SHA"
FILE_SHA=$(gh api "repos/{owner}/{repo}/contents/path/to/file?ref=my-branch" --jq .sha)
gh api -X PUT repos/{owner}/{repo}/contents/path/to/file -f branch=my-branch \
  -f message="..." -f sha="$FILE_SHA" -f content="$(base64 -w0 < new_file)" \
  --jq .content.html_url
gh pr create -R {owner}/{repo} --base main --head my-branch --title "..." --body "..."
```

## Conventions

- **Name the repo explicitly** with `-R owner/repo` unless inside a checkout of it. Most commands also accept a full URL (`gh pr view https://github.com/o/r/pull/123`).
- **Use structured output:** `--json field1,field2 --jq '<expr>'`. Passing `--json` with no fields prints the available field names.
- **Pass `--limit N`** on list commands, and supply every flag a write command needs (`--title`, `--body`, ...) so commands never prompt or hang. **Never** pass `--web`.
- **Keep output small.** List files first (`--name-only`), use `--log-failed`, and bound long output (`head`/`tail` on POSIX, `Select-Object -First/-Last` in PowerShell).
- **PowerShell 5.1 note:** Avoid bash-only `&&`/`||` chaining and POSIX utilities (`head`, `tail`, `base64 -w0`); use `;` with `$LASTEXITCODE` and PowerShell cmdlets when running on Windows.
- After any write, report the resulting URL back to the user.

## Pull Requests

```bash
gh pr list -R owner/repo --state open --limit 20 \
  --json number,title,author,isDraft,reviewDecision,updatedAt
gh pr list -R owner/repo --search "review-requested:@me" --json number,title,url
gh pr view 123 -R owner/repo --json title,body,author,state,baseRefName,headRefName,files,reviews,comments,statusCheckRollup
gh pr diff 123 -R owner/repo --name-only
gh pr diff 123 -R owner/repo
gh pr checks 123 -R owner/repo
```

Line-level review comments (API only):

```bash
gh api repos/owner/repo/pulls/123/comments --paginate \
  --jq '.[] | {path, line, user: .user.login, body}'
```

Writes (only when requested): `gh pr create`, `gh pr comment`, `gh pr review` (`--approve` | `--request-changes` | `--comment`), `gh pr merge` (`--squash` | `--merge` | `--rebase`), `gh pr edit`, `gh pr close` / `reopen` / `ready`, `gh pr checkout`.

## Issues

```bash
gh issue list -R owner/repo --state open --label bug --limit 30 --json number,title,labels,assignees,updatedAt
gh issue view 42 -R owner/repo --json title,body,state,author,labels,comments
```

Writes (only when requested): `gh issue create`, `gh issue comment`, `gh issue edit`, `gh issue close` / `reopen`.

## GitHub Actions

To debug a failing PR or branch: check `gh pr checks` → find the failing run ID via `gh run list --branch <branch>` → read only the failed steps:

```bash
gh run list -R owner/repo --limit 10 --json databaseId,workflowName,headBranch,status,conclusion,event,createdAt
gh run list -R owner/repo --branch my-branch --workflow ci.yml
gh run view <run-id> -R owner/repo --json jobs --jq '.jobs[] | {databaseId, name, conclusion}'
gh run view <run-id> -R owner/repo --log-failed
gh run view <run-id> -R owner/repo --job <job-id> --log
gh workflow list -R owner/repo
```

Writes (only when requested): `gh run rerun <run-id> -R owner/repo [--failed]`, `gh run cancel <run-id> -R owner/repo`, `gh workflow run ci.yml -R owner/repo --ref main [-f key=val]`. Avoid blocking `gh run watch` indefinitely unless the user wants to wait for completion.

## Repositories and Releases

```bash
gh repo view owner/repo --json name,description,defaultBranchRef,stargazerCount,licenseInfo,pushedAt
gh repo list <owner> --limit 50 --json name,description,isPrivate
gh repo clone owner/repo [dir] -- --depth=1
gh release list -R owner/repo --limit 10
gh release view v1.2.3 -R owner/repo --json tagName,name,body,assets
gh release download v1.2.3 -R owner/repo --pattern '*.tar.gz' --dir ./dl
```

Read one file without cloning:

```bash
gh api "repos/owner/repo/contents/path/to/file?ref=main" --jq .content
```
(Decode the base64 content with `base64 -d` on POSIX or `[System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b64))` in PowerShell.)

Writes (only when requested): `gh release create`, `gh repo create`, `gh repo fork`, `gh gist create`.

## Search

```bash
gh search repos --topic cli --language rust --sort stars --limit 10 --json fullName,description,stargazersCount
gh search issues "memory leak" --repo owner/repo --state open --json number,title,url
gh search prs --author @me --state open --json repository,number,title,url
gh search code "fn main" --repo owner/repo --json path,url
```

## Raw API

Use `gh api` for anything without a dedicated subcommand (`-f` for strings, `-F` for typed values). Any method other than `GET` is a write:

```bash
gh api repos/owner/repo/issues --paginate --jq '.[].title'
gh api graphql -F owner=o -F name=r -f query='
  query($owner: String!, $name: String!) {
    repository(owner: $owner, name: $name) {
      pullRequests(states: OPEN, first: 10) { nodes { number title } }
    }
  }'
gh api rate_limit --jq .resources.core
```

## Troubleshooting

- **`HTTP 401` (expired or revoked credential):** Ask the user to re-run `gh auth login` (or refresh `GH_TOKEN`) in their own terminal.
- **Not logged in:** Ask the user to run `gh auth login` (never ask them to paste a token into chat).
- **`HTTP 404` on a private repo:** Confirm the owner/repo spelling and that the logged-in GitHub account has access to it (and that any fine-grained token/SSO grant covers it).
- **`HTTP 403` rate limit:** Check `gh api rate_limit` and wait until reset.
- **`HTTP 403` on GraphQL writes:** Retry using the REST API endpoint (`gh api -X POST ...`).
- **`HTTP 403` SAML / OAuth App restrictions:** Ask the user to authorize SSO for the organization on GitHub.
- **`HTTP 403` policy blocking push to `main`:** Push to a feature branch and open a PR instead.
- **`gh auth status` reports invalid token oddly:** Double-check with `gh api user` instead of inspecting or printing tokens.
- **GitHub Enterprise host:** Pass `--hostname <host>` only if the user explicitly authenticated against that host.
"#;

pub fn github_skill() -> Skill {
    Skill::builtin(
        GITHUB_SKILL_NAME,
        GITHUB_SKILL_DESCRIPTION,
        GITHUB_SKILL_INSTRUCTIONS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_github_skill_is_adapted_for_luna() {
        let s = github_skill();
        assert_eq!(s.name, "github");
        assert!(s.instructions.contains("gh auth status"));
        assert!(s.instructions.contains("gh pr list"));
        assert!(s.instructions.contains("gh run view"));
        assert!(s.instructions.contains("gh api"));
        assert!(s.instructions.contains("Luna"));
        assert!(!s.instructions.contains("agy-plugin-proxy"));
        assert!(!s.instructions.contains("Antigravity"));
        assert!(!s.instructions.contains("fork_github_repository"));
        assert!(!s.instructions.contains("project_resources"));
    }
}
