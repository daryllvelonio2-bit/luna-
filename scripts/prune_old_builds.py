#!/usr/bin/env python3
"""Keep only the newest builds/releases; delete everything older.

Retention rule (default keep = 3, override with --keep / RETENTION_KEEP):
  * Artifacts: keep the newest 3 per artifact name, delete the rest.
  * Releases: keep the newest 3 GitHub Releases, delete older releases
    together with their tags.

Runs automatically from CI (artifact prune after upload), Release Build
(artifact prune after upload, release prune after publishing) and the
standalone Retention workflow (schedule / manual / after CI+Release runs).
Tags that have no Release are not touched unless their Release is pruned.

Environment:
  GITHUB_TOKEN / GH_TOKEN  token with actions+contents write (falls back to
                           `gh auth token` when unset, for local runs)
  GITHUB_REPO              owner/repo (default: daryllvelonio2-bit/luna-)
  RETENTION_KEEP           how many to keep per name / in total (default: 3)

Examples:
  python3 scripts/prune_old_builds.py --dry-run
  python3 scripts/prune_old_builds.py --artifacts-only
  python3 scripts/prune_old_builds.py --releases-only --keep 3
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from collections import defaultdict

API_BASE = "https://api.github.com"
TOKEN = ""


class BuildError(RuntimeError):
    pass


class _StripAuthOnRedirect(urllib.request.HTTPRedirectHandler):
    """See auto_build_install.py: never forward the token to the blob host."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        redirected = super().redirect_request(req, fp, code, msg, headers, newurl)
        if redirected is not None:
            redirected.remove_header("Authorization")
        return redirected


OPENER = urllib.request.build_opener(_StripAuthOnRedirect)


def resolve_token() -> str:
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN") or ""
    if token:
        return token
    try:
        out = subprocess.run(
            ["gh", "auth", "token"], capture_output=True, text=True, timeout=10
        )
        if out.returncode == 0:
            return out.stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        pass
    return ""


def api_request(method, path, parse=True):
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "luna-prune-old-builds/1.0",
    }
    if TOKEN:
        headers["Authorization"] = f"Bearer {TOKEN}"
    req = urllib.request.Request(
        f"{API_BASE}{path}", headers=headers, method=method
    )
    try:
        with OPENER.open(req, timeout=60) as resp:
            raw = resp.read()
            if not parse:
                return raw
            return __import__("json").loads(raw) if raw else {}
    except urllib.error.HTTPError as exc:
        detail = exc.read().decode("utf-8", errors="replace")
        raise BuildError(f"GitHub API {method} {path} -> HTTP {exc.code}: {detail}")


def get_paged(path, key=None):
    items = []
    page = 1
    while True:
        sep = "&" if "?" in path else "?"
        data = api_request("GET", f"{path}{sep}per_page=100&page={page}")
        batch = data.get(key, []) if isinstance(data, dict) else data
        if not batch:
            break
        items.extend(batch)
        if len(batch) < 100:
            break
        page += 1
    return items


def excess_artifacts(artifacts, keep):
    """Return (excess, grouped); excess = all but newest `keep` per name."""
    grouped = defaultdict(list)
    for art in artifacts:
        grouped[art.get("name", "?")].append(art)
    excess = []
    for items in grouped.values():
        ordered = sorted(
            items,
            key=lambda x: (x.get("created_at") or "", x.get("id") or 0),
            reverse=True,
        )
        excess.extend(ordered[keep:])
    return excess, grouped


def excess_releases(releases, keep):
    """Return (excess, ordered); newest by published_at (fallback created_at)."""
    ordered = sorted(
        releases,
        key=lambda r: (
            r.get("published_at") or r.get("created_at") or "",
            r.get("id") or 0,
        ),
        reverse=True,
    )
    return ordered[keep:], ordered


def main(argv=None) -> int:
    global TOKEN
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--keep",
        type=int,
        default=int(os.environ.get("RETENTION_KEEP", "3")),
        help="how many to keep (default: RETENTION_KEEP or 3)",
    )
    parser.add_argument("--dry-run", action="store_true", help="list only, delete nothing")
    parser.add_argument("--artifacts-only", action="store_true")
    parser.add_argument("--releases-only", action="store_true")
    args = parser.parse_args(argv)
    if args.keep < 1:
        parser.error("--keep must be >= 1")

    TOKEN = resolve_token()
    if not TOKEN:
        print(
            "ERROR: GITHUB_TOKEN/GH_TOKEN is required (or a logged-in `gh`).",
            file=sys.stderr,
        )
        return 2
    repo = os.environ.get("GITHUB_REPO", "daryllvelonio2-bit/luna-")
    failures = 0
    deleted = 0
    planned = 0

    if not args.releases_only:
        artifacts = get_paged(f"/repos/{repo}/actions/artifacts", "artifacts")
        excess, grouped = excess_artifacts(artifacts, args.keep)
        print(
            f"artifacts: {len(artifacts)} total across {len(grouped)} name(s); "
            f"keeping newest {args.keep} per name, deleting {len(excess)}"
        )
        for art in excess:
            planned += 1
            label = (
                f"artifact id={art.get('id')} name={art.get('name')} "
                f"created={art.get('created_at')}"
            )
            if args.dry_run:
                print(f"  would delete {label}")
                continue
            try:
                api_request(
                    "DELETE",
                    f"/repos/{repo}/actions/artifacts/{art.get('id')}",
                    parse=False,
                )
                deleted += 1
                print(f"  deleted {label}")
            except BuildError as exc:
                failures += 1
                print(f"  WARNING failed to delete {label}: {exc}", file=sys.stderr)

    if not args.artifacts_only:
        releases = get_paged(f"/repos/{repo}/releases")
        excess, ordered = excess_releases(releases, args.keep)
        print(
            f"releases: {len(releases)} total; keeping newest {args.keep}, "
            f"deleting {len(excess)} (with their tags)"
        )
        for rel in excess:
            planned += 1
            tag = rel.get("tag_name") or "?"
            label = f"release id={rel.get('id')} tag={tag}"
            if args.dry_run:
                print(f"  would delete {label} (+ tag refs/tags/{tag})")
                continue
            try:
                api_request(
                    "DELETE", f"/repos/{repo}/releases/{rel.get('id')}", parse=False
                )
                deleted += 1
                print(f"  deleted {label}")
            except BuildError as exc:
                failures += 1
                print(f"  WARNING failed to delete {label}: {exc}", file=sys.stderr)
                continue
            try:
                api_request(
                    "DELETE",
                    f"/repos/{repo}/git/refs/tags/{urllib.parse.quote(tag)}",
                    parse=False,
                )
                print(f"  deleted tag refs/tags/{tag}")
            except BuildError as exc:
                failures += 1
                print(
                    f"  WARNING failed to delete tag refs/tags/{tag}: {exc}",
                    file=sys.stderr,
                )

    print(
        f"summary: planned={planned} deleted={deleted} "
        f"failures={failures} dry_run={args.dry_run}"
    )
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
