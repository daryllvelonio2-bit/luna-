#!/usr/bin/env python3
"""Automated remote build + install for the rust-agent-harness `luna` binary.

Default path (fast): reuse the `luna-binary-linux` artifact from the latest
successful CI run for the requested ref (`ci.yml`'s parallel `release` job
already builds it on every push) — no second compile. Falls back to
dispatching `release-build.yml` and downloading its artifact when no usable
CI run exists yet (fresh branch, non-Linux host, CI artifact expired).

Environment variables:
  GITHUB_TOKEN  - PAT with `workflow` + `contents` scope (required)
  GITHUB_REPO   - owner/repo            (default: daryllvelonio2-bit/luna-)
  GITHUB_REF    - branch/tag/SHA        (default: main)
  INSTALL_DIR   - install directory     (default: ~/.local/bin)
  WORKFLOW_ID   - fallback workflow     (default: release-build.yml)
  CI_WORKFLOW_ID - CI workflow to reuse (default: ci.yml)
  --force-release / AUTO_BUILD_FORCE_RELEASE=1 - skip CI reuse, dispatch release-build
"""

import calendar
import io
import json
import os
import stat
import sys
import time
import zipfile
import urllib.error
import urllib.request

GITHUB_TOKEN = os.environ.get("GITHUB_TOKEN", "")
GITHUB_REPO = os.environ.get("GITHUB_REPO", "daryllvelonio2-bit/luna-")
GITHUB_REF = os.environ.get("GITHUB_REF", "main")
INSTALL_DIR = os.environ.get("INSTALL_DIR", os.path.expanduser("~/.local/bin"))
WORKFLOW_ID = os.environ.get("WORKFLOW_ID", "release-build.yml")
CI_WORKFLOW_ID = os.environ.get("CI_WORKFLOW_ID", "ci.yml")
FORCE_RELEASE = os.environ.get("AUTO_BUILD_FORCE_RELEASE", "") in ("1", "true", "True")
ARTIFACT_NAME = (
    "luna-binary-windows" if sys.platform.startswith("win") else "luna-binary-linux"
)
API_BASE = "https://api.github.com"
POLL_INTERVAL = 15  # seconds
TIMEOUT_SECS = 30 * 60  # 30 minutes
CI_WAIT_SECS = 12 * 60  # how long to wait for an in-flight CI run before falling back


class BuildError(RuntimeError):
    pass


class _StripAuthOnRedirect(urllib.request.HTTPRedirectHandler):
    """Follow a redirect without carrying the API token to the new host.

    GitHub answers an artifact download with a 302 to a pre-signed Blob URL.
    urllib forwards request headers on redirect, so the `Authorization` header
    reaches Azure, which rejects it as malformed and the download fails with
    HTTP 401 even though the build succeeded. The signed URL needs no token.
    """

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        redirected = super().redirect_request(req, fp, code, msg, headers, newurl)
        if redirected is not None:
            redirected.remove_header("Authorization")
        return redirected


OPENER = urllib.request.build_opener(_StripAuthOnRedirect)


def api_request(method, path, data=None, parse=True):
    """Make an authenticated GitHub API request."""
    url = f"{API_BASE}{path}"
    headers = {
        "Accept": "application/vnd.github+json",
        "Authorization": f"Bearer {GITHUB_TOKEN}",
        "User-Agent": "luna-auto-build/1.0",
    }
    body = None
    if data is not None:
        body = json.dumps(data).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with OPENER.open(req, timeout=60) as resp:
            raw = resp.read()
            if not parse:
                return raw
            return json.loads(raw) if raw else {}
    except urllib.error.HTTPError as exc:
        detail = exc.read().decode("utf-8", errors="replace")
        raise BuildError(f"GitHub API {method} {path} -> HTTP {exc.code}: {detail}")


def resolve_workflow_id(workflow_id=WORKFLOW_ID):
    """Return the numeric workflow id for `workflow_id`."""
    workflows = api_request("GET", f"/repos/{GITHUB_REPO}/actions/workflows")
    for wf in workflows.get("workflows", []):
        if wf.get("path", "").endswith(workflow_id) or wf.get("name") == workflow_id:
            return wf["id"]
    raise BuildError(f"Workflow '{workflow_id}' not found in repo {GITHUB_REPO}")


def trigger_build(workflow_id):
    """Trigger a workflow_dispatch run; return the run id."""
    # A dispatch is asynchronous: for a few seconds the runs list still holds the previous run,
    # which is how a cancelled run used to be mistaken for the one just requested. Only a run
    # created at or after this moment can be the answer.
    dispatched_at = time.time() - 5
    api_request(
        "POST",
        f"/repos/{GITHUB_REPO}/actions/workflows/{workflow_id}/dispatches",
        data={"ref": GITHUB_REF, "inputs": {"ref": GITHUB_REF}},
    )
    deadline = time.time() + 120
    while time.time() < deadline:
        time.sleep(3)
        runs = api_request(
            "GET",
            f"/repos/{GITHUB_REPO}/actions/workflows/{workflow_id}/runs?per_page=10",
        )
        fresh = []
        for run in runs.get("workflow_runs", []):
            if run.get("head_branch") != GITHUB_REF:
                continue
            created = run.get("created_at", "")
            try:
                created_at = calendar.timegm(time.strptime(created, "%Y-%m-%dT%H:%M:%SZ"))
            except ValueError:
                continue
            if created_at >= dispatched_at:
                fresh.append(run)
        if fresh:
            run = max(fresh, key=lambda r: r.get("created_at", ""))
            print(f"Triggered build run #{run['run_number']} (id {run['id']}) on ref {GITHUB_REF}")
            return run["id"]
    raise BuildError(f"No new {WORKFLOW_ID} run appeared for ref {GITHUB_REF} after dispatch")


def list_runs(workflow_id, status=None, per_page=10):
    path = (
        f"/repos/{GITHUB_REPO}/actions/workflows/{workflow_id}/runs"
        f"?per_page={per_page}"
    )
    if status:
        path += f"&status={status}"
    return api_request("GET", path).get("workflow_runs", [])


def run_artifact(run_id):
    """Return the platform artifact dict for a run, or None if absent."""
    artifacts = api_request(
        "GET", f"/repos/{GITHUB_REPO}/actions/runs/{run_id}/artifacts"
    )
    for art in artifacts.get("artifacts", []):
        if art.get("name") == ARTIFACT_NAME:
            return art
    return None


def ref_matches(run):
    return run.get("head_branch") == GITHUB_REF or (
        GITHUB_REF and run.get("head_sha", "").startswith(GITHUB_REF)
    )


def find_ci_artifact():
    """Reuse a successful CI run's binary artifact for GITHUB_REF.

    CI's `release` job uploads `luna-binary-linux` on every run, so a pushed
    branch usually already has one — re-dispatching release-build would just
    recompile the same tree. If a run for this ref is still in flight, wait
    for it (bounded) so the just-pushed commit is what gets installed rather
    than an older successful run's artifact. Returns the artifact id, or
    None to fall back to a release-build dispatch.
    """
    if sys.platform.startswith("win"):
        return None  # no Windows CI artifact; release workflow path only
    ci_id = resolve_workflow_id(CI_WORKFLOW_ID)
    deadline = time.time() + CI_WAIT_SECS
    while True:
        ref_runs = [r for r in list_runs(ci_id, per_page=25) if ref_matches(r)]
        if not ref_runs:
            return None
        newest = ref_runs[0]
        if newest.get("status") in ("queued", "in_progress"):
            if time.time() >= deadline:
                print("Timed out waiting for CI; falling back to a release build.")
                return None
            print("CI run in flight for this ref; waiting for its artifact...")
            time.sleep(POLL_INTERVAL)
            continue
        if newest.get("status") != "completed" or newest.get("conclusion") != "success":
            print(
                f"Latest CI run #{newest['run_number']} did not succeed "
                f"({newest.get('conclusion')}); falling back to a release build."
            )
            return None
        art = run_artifact(newest["id"])
        if not art:
            return None
        print(
            f"Reusing CI artifact from run #{newest['run_number']} "
            f"(id {newest['id']}, {newest.get('head_branch')}) — no rebuild."
        )
        return art["id"]


def wait_for_completion(run_id):
    """Poll the run until it finishes; raise on failure."""
    deadline = time.time() + TIMEOUT_SECS
    while time.time() < deadline:
        run = api_request("GET", f"/repos/{GITHUB_REPO}/actions/runs/{run_id}")
        status = run.get("status")
        conclusion = run.get("conclusion")
        print(f"Run status: {status} ({conclusion or 'pending'})")
        if status == "completed":
            if conclusion == "success":
                return
            raise BuildError(f"Build failed with conclusion: {conclusion}")
        time.sleep(POLL_INTERVAL)
    raise BuildError("Build timed out waiting for completion")


def download_artifact(artifact_id):
    """Download an artifact zip by id; return raw bytes."""
    print(f"Downloading artifact '{ARTIFACT_NAME}' (id {artifact_id})...")
    return api_request(
        "GET",
        f"/repos/{GITHUB_REPO}/actions/artifacts/{artifact_id}/zip",
        parse=False,
    )


def download_run_artifact(run_id):
    """Download the platform artifact zip for a run; return raw bytes."""
    artifacts = api_request(
        "GET", f"/repos/{GITHUB_REPO}/actions/runs/{run_id}/artifacts"
    )
    for art in artifacts.get("artifacts", []):
        if art.get("name") == ARTIFACT_NAME:
            return download_artifact(art["id"])
    available = [a.get("name") for a in artifacts.get("artifacts", [])]
    raise BuildError(
        f"Artifact '{ARTIFACT_NAME}' not found. Available: {available}"
    )


def install_binary(zip_bytes):
    """Extract the `luna` binary from the zip and install it to INSTALL_DIR."""
    os.makedirs(INSTALL_DIR, exist_ok=True)
    dest = os.path.join(INSTALL_DIR, "luna")
    # A running `luna` holds the destination inode open, and writing that path fails with
    # ETXTBSY. Write beside it and rename: rename swaps the directory entry atomically, the
    # running process keeps the old inode, and the next launch gets the new binary.
    staging = dest + ".new"
    try:
        with zipfile.ZipFile(io.BytesIO(zip_bytes)) as zf:
            # Find the `luna` file inside the zip (artifact zips preserve path structure).
            candidates = [n for n in zf.namelist() if n.endswith("/luna") or n == "luna"]
            if not candidates:
                raise BuildError(f"`luna` binary not found in artifact: {zf.namelist()}")
            with zf.open(candidates[0]) as src, open(staging, "wb") as out:
                out.write(src.read())
        st = os.stat(staging)
        os.chmod(staging, st.st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        os.replace(staging, dest)
    finally:
        if os.path.exists(staging):
            os.remove(staging)
    print(f"Installed `luna` to {dest}")
    print(f"Run: {dest} --help")


def _is_shiina_musl_sandbox():
    """True on the aarch64 Alpine/musl Shiina phone sandbox (env branch).

    CI artifacts (luna-binary-linux) are x86_64/glibc and cannot execute
    there at all (exit 127 observed 2026-12-22), so downloading one is a
    guaranteed dead end. Refuse early and point at the local native build.
    """
    import platform

    if platform.machine() not in ("aarch64", "arm64"):
        return False
    return os.path.exists("/lib/libc.musl-aarch64.so.1")


def main():
    if _is_shiina_musl_sandbox():
        # On the aarch64 Alpine/musl Shiina sandbox the x86_64 CI artifact
        # cannot run. Use the aarch64 musl CI artifact instead.
        print(
            "Shiina aarch64/Alpine/musl sandbox detected; "
            "using the aarch64 musl CI artifact."
        )
        globals()["ARTIFACT_NAME"] = "luna-binary-aarch64-musl"
    if not GITHUB_TOKEN:
        print("ERROR: GITHUB_TOKEN environment variable is required.", file=sys.stderr)
        sys.exit(2)
    if "--force-release" in sys.argv:
        globals()["FORCE_RELEASE"] = True

    if not FORCE_RELEASE:
        ci_artifact = find_ci_artifact()
        if ci_artifact:
            install_binary(download_artifact(ci_artifact))
            return
        print("No usable CI artifact found; falling back to a release build.")

    workflow_id = resolve_workflow_id()
    run_id = trigger_build(workflow_id)
    wait_for_completion(run_id)
    install_binary(download_run_artifact(run_id))


if __name__ == "__main__":
    main()
