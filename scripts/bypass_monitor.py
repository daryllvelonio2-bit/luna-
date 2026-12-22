#!/usr/bin/env python3
"""Live monitor for Luna's opencode-free bypass chain.

Watches every link of the auto-recovery path and logs *transitions* with
timestamps, so a failure can be pinpointed to the exact step afterwards:

  Zen 429 (quota hit in ledger)
    -> bypass armed?            (GET /api/opencode-free/bypass)
    -> data toggle off/on       (mobile_data flips, polled fast)
    -> public IP actually moves (ipify + new ip_segments row)
    -> reset_count increments   (successful RetryNow, persisted counter)
    -> agent replies            (watch the TUI; sent count resumes)

Polls: daemon bypass state, reset_count, mobile-data, adb device list,
public IP, and the usage ledger's ip_segments table. Prints changes as they
happen (and a heartbeat every 30s) to stdout and to the log file.

Usage:
  python3 scripts/bypass_monitor.py                 # run until Ctrl+C
  python3 scripts/bypass_monitor.py --duration 120  # stop after 120s
  python3 scripts/bypass_monitor.py --interval 0.5  # faster toggle catching

Stdlib only. Token is read from ~/.luna/web-local-token (same file the
luna web daemon writes). All state is read-only: this script never toggles
data, arms/disarms, or writes to the ledger.
"""

import argparse
import json
import sqlite3
import sys
import time
import urllib.request
import urllib.error
from pathlib import Path

LUNA_DIR = Path.home() / ".luna"
TOKEN_FILE = LUNA_DIR / "web-local-token"
USAGE_DB = LUNA_DIR / "usage.db"
LOG_FILE = LUNA_DIR / "bypass-monitor.log"
IP_ECHO = "https://api.ipify.org"


def now() -> str:
    return time.strftime("%H:%M:%S")


class Monitor:
    def __init__(self, base: str, interval: float, log_path: Path):
        self.base = base.rstrip("/")
        self.interval = interval
        self.log_path = log_path
        self.token = TOKEN_FILE.read_text().strip() if TOKEN_FILE.exists() else ""
        self.prev: dict = {}
        self.last_heartbeat = 0.0
        self.last_ip_poll = 0.0
        self.cached_ip: str | None = None
        self.last_quota_hit_at: float | None = None

    # -- sources ----------------------------------------------------------
    def api(self, path: str):
        # Re-read the token every call: the daemon rotates it on restart.
        if TOKEN_FILE.exists():
            self.token = TOKEN_FILE.read_text().strip()
        req = urllib.request.Request(
            self.base + path,
            headers={"x-luna-local-token": self.token, "Accept": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            return json.loads(resp.read().decode("utf-8", "replace"))

    def snapshot(self) -> dict:
        snap: dict = {"ts": time.time()}
        try:
            snap["bypass"] = self.api("/api/opencode-free/bypass")
        except Exception as e:  # daemon down / restarting
            snap["bypass_error"] = f"{type(e).__name__}: {e}"
        try:
            snap["mobile_data"] = self.api("/api/opencode-free/bypass/mobile-data")
        except Exception as e:
            snap["mobile_data_error"] = f"{type(e).__name__}: {e}"
        try:
            snap["devices"] = self.api("/api/opencode-free/bypass/devices")
        except Exception as e:
            snap["devices_error"] = f"{type(e).__name__}: {e}"
        # Public IP every iteration is an HTTPS call; throttle to ~2s — still
        # fast enough to timestamp the lease change vs the quota hit.
        if snap["ts"] - self.last_ip_poll >= 2.0:
            self.last_ip_poll = snap["ts"]
            try:
                with urllib.request.urlopen(IP_ECHO, timeout=3) as resp:
                    self.cached_ip = resp.read().decode().strip()
            except Exception:
                pass  # keep last known; a failed lookup during the toggle is expected
        snap["public_ip"] = self.cached_ip
        # Ledger segments (read-only).
        try:
            conn = sqlite3.connect(f"file:{USAGE_DB}?mode=ro", uri=True, timeout=2)
            try:
                rows = conn.execute(
                    "SELECT segment_key, sent, quota_hits, failed, last_seen "
                    "FROM ip_segments ORDER BY last_seen DESC LIMIT 4"
                ).fetchall()
                snap["segments"] = [
                    {
                        "key": r[0][:8],
                        "sent": r[1],
                        "quota_hits": r[2],
                        "failed": r[3],
                        "last_seen": r[4],
                    }
                    for r in rows
                ]
            finally:
                conn.close()
        except Exception as e:
            snap["segments_error"] = f"{type(e).__name__}: {e}"
        return snap

    # -- event diffing ------------------------------------------------------
    def emit(self, msg: str):
        line = f"[{now()}] {msg}"
        print(line, flush=True)
        try:
            with self.log_path.open("a", encoding="utf-8") as f:
                f.write(line + "\n")
        except OSError:
            pass

    def diff(self, snap: dict):
        p = self.prev
        b = snap.get("bypass") or {}
        pb = p.get("bypass") or {}

        if snap.get("bypass_error") and not p.get("bypass_error"):
            self.emit(f"DAEMON UNREACHABLE: {snap['bypass_error']}")
        if b and pb:
            if b.get("armed") != pb.get("armed"):
                self.emit(f"BYPASS {'ARMED' if b.get('armed') else 'DISARMED'}")
            rc, prc = b.get("reset_count"), pb.get("reset_count")
            if rc != prc:
                lag = (
                    f" ({time.time() - self.last_quota_hit_at:.1f}s after quota hit)"
                    if self.last_quota_hit_at
                    else ""
                )
                self.emit(f"RESET_COUNT {prc} -> {rc}{lag}")

        md = (snap.get("mobile_data") or {}).get("mobile_data_on")
        pmd = (p.get("mobile_data") or {}).get("mobile_data_on")
        if p and md != pmd:
            self.emit(f"MOBILE_DATA {pmd} -> {md}")

        ip, pip = snap.get("public_ip"), p.get("public_ip")
        if p and ip and pip and ip != pip:
            self.emit(f"PUBLIC_IP {pip} -> {ip}")

        devs = {
            d.get("serial"): d.get("state")
            for d in (snap.get("devices") or {}).get("devices", [])
        }
        pdevs = {
            d.get("serial"): d.get("state")
            for d in (p.get("devices") or {}).get("devices", [])
        }
        if p and devs != pdevs:
            self.emit(f"ADB_DEVICES {pdevs} -> {devs}")

        segs = {s["key"]: s for s in snap.get("segments", [])}
        psegs = {s["key"]: s for s in p.get("segments", [])}
        for key, s in segs.items():
            old = psegs.get(key)
            if old is None:
                if p:
                    self.emit(
                        f"NEW_SEGMENT {key} sent={s['sent']} quota_hits={s['quota_hits']}"
                    )
                continue
            if s["quota_hits"] != old["quota_hits"]:
                self.last_quota_hit_at = snap["ts"]
                self.emit(
                    f"QUOTA_HIT segment={key} quota_hits {old['quota_hits']} -> {s['quota_hits']}"
                    "  (watch for MOBILE_DATA flip + RESET_COUNT next)"
                )
            if s["sent"] != old["sent"] and s["quota_hits"] == old["quota_hits"]:
                # too/chatty to log every send; recovery resumes are visible
                # as RESET_COUNT + IP change already. Track silently.
                pass
        self.prev = snap

    def heartbeat(self, snap: dict):
        if time.time() - self.last_heartbeat < 30:
            return
        self.last_heartbeat = time.time()
        b = snap.get("bypass") or {}
        segs = snap.get("segments") or []
        top = segs[0] if segs else {}
        self.emit(
            "HEARTBEAT "
            f"armed={b.get('armed')} resets={b.get('reset_count')} "
            f"mobile_data={(snap.get('mobile_data') or {}).get('mobile_data_on')} "
            f"ip={snap.get('public_ip')} "
            f"segment={top.get('key')} sent={top.get('sent')} quota_hits={top.get('quota_hits')}"
        )

    def run(self, duration: float):
        self.emit(
            f"monitor start base={self.base} interval={self.interval}s log={self.log_path}"
        )
        deadline = time.time() + duration if duration > 0 else float("inf")
        first = True
        while time.time() < deadline:
            try:
                snap = self.snapshot()
            except Exception as e:
                snap = {"ts": time.time(), "snapshot_error": str(e)}
            if first:
                b = snap.get("bypass") or {}
                self.emit(
                    f"INITIAL armed={b.get('armed')} reset_count={b.get('reset_count')} "
                    f"device={b.get('device_serial')} ip={snap.get('public_ip')} "
                    f"mobile_data={(snap.get('mobile_data') or {}).get('mobile_data_on')}"
                )
                first = False
            self.diff(snap)
            self.heartbeat(snap)
            time.sleep(self.interval)
        self.emit("monitor stop")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--base", default="http://127.0.0.1:3080")
    ap.add_argument("--interval", type=float, default=0.5)
    ap.add_argument("--duration", type=float, default=0.0, help="seconds; 0 = forever")
    ap.add_argument("--log", default=str(LOG_FILE))
    args = ap.parse_args()
    Monitor(args.base, args.interval, Path(args.log)).run(args.duration)
    return 0


if __name__ == "__main__":
    sys.exit(main())
