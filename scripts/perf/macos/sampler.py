"""macOS native process-tree and WebKit XPC sampler.

- Single-core CPU % = delta(process CPU seconds) / delta(wall seconds) * 100.
- WKWebView XPC services (WebContent/GPU/Networking) are launched by launchd
  (ppid=1), so they are attributed by exact `launchctl print` bundle ID and a
  pre-launch PID exclusion snapshot, never by summing all system WebContents.
- Physical footprint comes from `/usr/bin/footprint -j` per process.
"""
from __future__ import annotations

import json
import os
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any, Optional

WEBKIT_NAMES = {
    "com.apple.WebKit.WebContent",
    "com.apple.WebKit.GPU",
    "com.apple.WebKit.Networking",
}


def parse_cpu_time(text: str) -> float:
    days = 0
    if "-" in text:
        day_part, text = text.split("-", 1)
        days = int(day_part)
    parts = text.split(":")
    if len(parts) == 3:
        h, m, sec = int(parts[0]), int(parts[1]), float(parts[2])
    elif len(parts) == 2:
        h, m, sec = 0, int(parts[0]), float(parts[1])
    else:
        h, m, sec = 0, 0, float(parts[0])
    return days * 86400.0 + h * 3600.0 + m * 60.0 + sec


def ps_snapshot() -> dict[int, dict[str, Any]]:
    raw = subprocess.check_output(
        ["ps", "-axo", "pid=,ppid=,time=,rss=,comm="], text=True, timeout=8, errors="replace"
    )
    table: dict[int, dict[str, Any]] = {}
    for line in raw.splitlines():
        parts = line.split(None, 4)
        if len(parts) < 5:
            continue
        try:
            pid, ppid = int(parts[0]), int(parts[1])
            cpu_s = parse_cpu_time(parts[2])
            rss_mib = int(parts[3]) / 1024.0
        except ValueError:
            continue
        table[pid] = {"ppid": ppid, "cpu_s": cpu_s, "rss_mib": rss_mib, "comm": parts[4].strip()}
    return table


def descendants(root_pids: set[int], table: dict[int, dict[str, Any]]) -> set[int]:
    children: dict[int, list[int]] = {}
    for pid, info in table.items():
        children.setdefault(info["ppid"], []).append(pid)
    seen: set[int] = set()
    stack = list(root_pids)
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        stack.extend(children.get(pid, []))
    return seen


def resource_coalition_of(pid: int) -> Optional[str]:
    """Exact `name` inside `resource coalition = { ... }` of launchctl pid output.

    All processes of one app instance (including launchd-spawned WebKit XPCs)
    share this exact coalition instance name; other nested domain blocks may
    contain unrelated bundle IDs so indentation-aware block parsing is required.
    """
    try:
        proc = subprocess.run(
            ["launchctl", "print", f"pid/{pid}"],
            capture_output=True, text=True, timeout=3, check=False,
        )
    except (subprocess.TimeoutExpired, OSError):
        return None
    if proc.returncode != 0:
        return None
    in_resource = False
    for line in proc.stdout.splitlines():
        stripped = line.strip()
        if stripped == "resource coalition = {":
            in_resource = True
            continue
        if in_resource:
            if stripped == "}":
                in_resource = False
                continue
            if stripped.startswith("name = "):
                value = stripped[len("name = "):].strip()
                return value or None
    return None


def is_webkit_process(comm: str) -> bool:
    base = Path(comm).name
    return base in WEBKIT_NAMES or base.startswith("com.apple.WebKit.")


def webkit_pids_for_bundle(
    table: dict[int, dict[str, Any]],
    coalition_name: Optional[str],
    preexisting: set[int],
    bundle_cache: dict[int, Optional[str]],
) -> set[int]:
    if not coalition_name:
        return set()
    found: set[int] = set()
    for pid, info in table.items():
        if pid in preexisting or not is_webkit_process(info["comm"]):
            continue
        if pid not in bundle_cache:
            bundle_cache[pid] = resource_coalition_of(pid)
        if bundle_cache[pid] == coalition_name:
            found.add(pid)
    return found


def footprint_mib(pids: set[int], work_dir: Path) -> dict[int, float]:
    if not pids:
        return {}
    result: dict[int, float] = {}
    ordered = sorted(pids)
    work_dir.mkdir(parents=True, exist_ok=True)
    for offset in range(0, len(ordered), 100):
        chunk = ordered[offset:offset + 100]
        fd, tmp_name = tempfile.mkstemp(prefix="fp-", suffix=".json", dir=str(work_dir))
        os.close(fd)
        tmp = Path(tmp_name)
        tmp.unlink(missing_ok=True)
        argv = ["/usr/bin/footprint"]
        for pid in chunk:
            argv += ["-p", str(pid)]
        argv += ["--noCategories", "-j", str(tmp)]
        try:
            subprocess.run(argv, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15, check=False)
            if tmp.is_file():
                data = json.loads(tmp.read_text(encoding="utf-8"))
                for proc in data.get("processes", []):
                    if isinstance(proc, dict) and isinstance(proc.get("pid"), int) and proc.get("footprint") is not None:
                        result[int(proc["pid"])] = float(proc["footprint"]) / (1024.0 * 1024.0)
        except (subprocess.TimeoutExpired, OSError, ValueError, json.JSONDecodeError):
            pass
        finally:
            tmp.unlink(missing_ok=True)
    return result


def managed_runtime_processes() -> list[dict[str, Any]]:
    """External check for private AgentLink browser runtime leftovers (`db-web-`)."""
    raw = subprocess.check_output(["ps", "-axo", "pid=,rss=,args="], text=True, timeout=8, errors="replace")
    found: list[dict[str, Any]] = []
    me = os.getpid()
    for line in raw.splitlines():
        parts = line.strip().split(None, 2)
        if len(parts) < 3:
            continue
        pid = int(parts[0])
        if pid == me:
            continue
        args = parts[2]
        if "/db-web-" in args and "args=" not in args:
            found.append({"pid": pid, "rss_mib": round(int(parts[1]) / 1024.0, 2), "marker": "private-browser-root"})
    return found


def find_unix_sockets(home: Path) -> list[Path]:
    sockets: list[Path] = []
    for root, _dirs, files in os.walk(home):
        for name in files:
            path = Path(root) / name
            try:
                import stat
                if stat.S_ISSOCK(path.stat().st_mode):
                    sockets.append(path)
            except OSError:
                continue
    return sockets


def set_app_visibility(pid: int, visible: bool) -> tuple[bool, str]:
    value = "true" if visible else "false"
    script = f'tell application "System Events" to tell (first process whose unix id is {pid}) to set visible to {value}'
    try:
        proc = subprocess.run(["osascript", "-e", script], capture_output=True, text=True, timeout=10, check=False)
    except (subprocess.TimeoutExpired, OSError) as exc:
        return False, f"{type(exc).__name__}: {exc}"
    if proc.returncode != 0:
        return False, (proc.stderr or proc.stdout).strip().splitlines()[0][:200]
    return True, "osascript visible=" + value


def signal_processes(pids: set[int], sig: int, expected_substrings: list[str]) -> list[int]:
    """Signal only PIDs whose current command line matches an expected token."""
    if not pids:
        return []
    raw = subprocess.run(["ps", "-axo", "pid=,args="], capture_output=True, text=True, timeout=8, check=False).stdout
    verified: list[int] = []
    for line in raw.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) < 1 or not parts[0].isdigit():
            continue
        pid = int(parts[0])
        cmd = parts[1] if len(parts) > 1 else ""
        if pid in pids and any(token in cmd for token in expected_substrings):
            try:
                os.kill(pid, sig)
                verified.append(pid)
            except (ProcessLookupError, PermissionError):
                pass
    return verified
