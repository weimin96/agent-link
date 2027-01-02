#!/usr/bin/env python3
"""Run AgentLink performance scenarios on a real Release build.

macOS runs P01/P02/P03/P05/P06 and artifact gates against isolated temporary
HOME profiles, external process/footprint sampling and opt-in native JSONL
observation counters. Scenarios requiring a second authorized peer, external
downloads or multi-hour soaks are recorded as `not_executed` with an explicit
reason unless this runner explicitly automates them (never simulated).

Examples:
  python3 scripts/perf/scenarios/run.py --list
  python3 scripts/perf/scenarios/run.py --scenario P01,P02,P03,P05,P06
  python3 scripts/perf/scenarios/run.py --scenario P02,P03 --duration-scale 0.2 --out /tmp/perf-smoke
"""
from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import subprocess
import signal
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Optional

REPO = Path(__file__).resolve().parents[3]
PERF_ROOT = REPO / "scripts" / "perf"
for entry in (str(PERF_ROOT), str(PERF_ROOT / "macos"), str(PERF_ROOT / "compare")):
    if entry not in sys.path:
        sys.path.insert(0, entry)

import common  # noqa: E402
import compare  # noqa: E402
import sampler  # noqa: E402

DEFAULT_EXECUTABLE = "devbridge-desktop" if platform.system() != "Windows" else "devbridge-desktop.exe"


def default_app_path() -> Path:
    proc = common.run_capture(["python3", str(REPO / "scripts" / "worktree-build.py"), "target"], timeout=15)
    candidate = Path(proc.stdout.strip()) / "release" / "bundle" / "macos" / "AgentLink.app"
    if candidate.is_dir():
        return candidate
    return REPO / "target" / "release" / "bundle" / "macos" / "AgentLink.app"


def isolated_env(home: Path, metrics_file: Optional[Path]) -> dict[str, str]:
    env = dict(os.environ)
    for key in list(env):
        if key.startswith("AGENTLINK_") or key in ("RUST_LOG", "DEVBRIDGE_DATA_DIR"):
            env.pop(key, None)
    env["HOME"] = str(home)
    env["RUST_LOG"] = "warn"
    if metrics_file is not None:
        env["AGENTLINK_PERF_METRICS_FILE"] = str(metrics_file)
    return env


def stop_owned_process(proc: Optional[subprocess.Popen[bytes]]) -> None:
    if proc is None:
        return
    if os.name == "nt":
        # Windows has no SIGKILL/killpg; terminate only the exact spawned
        # process handle. This helper is for the Unix scenario runner, but the
        # evidence regression test runs on Windows too.
        if proc.poll() is not None:
            return
        try:
            proc.terminate()
            proc.wait(timeout=5)
        except (ProcessLookupError, PermissionError, subprocess.TimeoutExpired):
            if proc.poll() is None:
                try:
                    proc.kill()
                    proc.wait(timeout=3)
                except (ProcessLookupError, PermissionError, subprocess.TimeoutExpired):
                    pass
        return
    # Every fixture starts a new session; signal only its exact live process
    # group. Never scan and terminate other processes just because they run
    # the same app binary. Launchd-owned WebKit services are left to the OS.
    for sig, timeout in ((signal.SIGTERM, 5), (signal.SIGKILL, 3)):
        if proc.poll() is not None:
            return
        try:
            os.killpg(proc.pid, sig)
        except (ProcessLookupError, PermissionError):
            pass
        try:
            proc.wait(timeout=timeout)
            return
        except subprocess.TimeoutExpired:
            continue


class AppProcess:
    def __init__(self, exe: Path, work_dir: Path, bundle_id: str, home: Optional[Path] = None,
                 extra_args: Optional[list[str]] = None, metrics_name: Optional[str] = None):
        self.exe = exe
        self.work_dir = work_dir
        self.bundle_id = bundle_id
        self.home = home or Path(tempfile.mkdtemp(prefix="alp-home-", dir="/tmp"))
        self.home.mkdir(parents=True, exist_ok=True)
        os.chmod(self.home, 0o700)
        self.owns_home = home is None
        self.metrics_file = work_dir / (metrics_name or f"metrics-{os.getpid()}-{time.monotonic_ns()}.jsonl")
        self.metrics_file.unlink(missing_ok=True)
        self.log_path = work_dir / (self.metrics_file.stem + ".log")
        self.log_handle = open(self.log_path, "wb")
        self.env = isolated_env(self.home, self.metrics_file)
        self.extra_args = extra_args or []
        self.proc: Optional[subprocess.Popen[bytes]] = None
        self.spawn_ms: int = 0
        self.preexisting_xpcs: set[int] = set()
        self.bundle_cache: dict[int, Optional[str]] = {}
        self.coalition_name: Optional[str] = None

    def start(self) -> "AppProcess":
        table = sampler.ps_snapshot()
        self.preexisting_xpcs = {pid for pid, info in table.items() if sampler.is_webkit_process(info["comm"])}
        self.spawn_ms = common.now_ms()
        self.proc = subprocess.Popen(
            [str(self.exe)] + self.extra_args,
            env=self.env,
            stdout=self.log_handle,
            stderr=self.log_handle,
            start_new_session=True,
        )
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            self.coalition_name = sampler.resource_coalition_of(self.proc.pid)
            if self.coalition_name:
                break
            time.sleep(0.1)
        return self

    def rows(self) -> list[dict[str, Any]]:
        return common.read_jsonl(self.metrics_file)

    def wait_ready(self, timeout_s: float = 40.0) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            if self.proc and self.proc.poll() is not None:
                tail = self.log_path.read_text(encoding="utf-8", errors="replace")[-1500:]
                raise RuntimeError(f"app exited early code={self.proc.returncode}: {tail}")
            rows = self.rows()
            ready_rows = [r for r in rows if (r.get("desktop") or {}).get("webview_ready") is True]
            if ready_rows:
                row = max(ready_rows, key=lambda r: r["ts_unix_ms"])
                return row
            time.sleep(0.1)
        raise TimeoutError("webview_ready not observed within timeout")

    def wait_hidden(self, timeout_s: float = 10.0) -> bool:
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            rows = self.rows()
            tail = [r for r in rows if r["ts_unix_ms"] >= common.now_ms() - 4000]
            hidden_tail = [r for r in tail if (r.get("desktop") or {}).get("window_visible") is False]
            if len(hidden_tail) >= 2:
                return True
            time.sleep(0.2)
        return False

    def cleanup(self) -> None:
        stop_owned_process(self.proc)
        self.log_handle.close()
        if self.owns_home:
            shutil.rmtree(self.home, ignore_errors=True)

def fixture_managed_process_count(app: AppProcess) -> Optional[int]:
    if app.proc is None or app.proc.poll() is not None:
        return None
    table = sampler.ps_snapshot()
    owned = sampler.descendants({app.proc.pid}, table)
    return sum(item["pid"] in owned for item in sampler.managed_runtime_processes())


def take_snapshot(app: AppProcess, extra_root_pids: Optional[set[int]] = None, watch_pids: Optional[set[int]] = None) -> dict[str, Any]:
    t_ms = common.now_ms()
    mono = time.monotonic()
    table = sampler.ps_snapshot()
    roots = ({app.proc.pid} if app.proc and app.proc.poll() is None else set()) | (extra_root_pids or set())
    tree = sampler.descendants(roots, table) if roots else set()
    wk = sampler.webkit_pids_for_bundle(table, app.coalition_name, app.preexisting_xpcs, app.bundle_cache)
    pids = tree | wk
    fp = sampler.footprint_mib(pids | set(watch_pids or set()), app.work_dir)
    return {
        "t_ms": t_ms,
        "mono": mono,
        "cpu_map": {pid: info["cpu_s"] for pid, info in table.items() if pid in pids},
        "core_cpu_s": table[app.proc.pid]["cpu_s"] if app.proc and app.proc.pid in table else None,
        "watch_cpu": {pid: table[pid]["cpu_s"] for pid in (watch_pids or set()) if pid in table},
        "watch_fp": {pid: fp.get(pid) for pid in (watch_pids or set()) if pid in fp},
        "pids": pids,
        "wk_pids": wk,
        "fp_map": fp,
        "fp_sum": sum(v for pid, v in fp.items() if pid in pids) if len(pids) > 0 else 0.0,
        "wk_fp": sum(fp.get(pid, 0.0) for pid in wk) if wk else 0.0,
        "rss_sum": sum(table[pid]["rss_mib"] for pid in pids if pid in table),
    }


def phase_summary(app: AppProcess, duration_s: float, visibility: Optional[str], extra_root_pids: Optional[set[int]] = None, watch_pids: Optional[set[int]] = None) -> dict[str, Any]:
    interval_s = 1.0
    first = take_snapshot(app, extra_root_pids, watch_pids)
    samples = [first]
    deadline = first["mono"] + duration_s
    while time.monotonic() < deadline - 0.05:
        next_tick = samples[-1]["mono"] + interval_s
        sleep_for = min(next_tick, deadline) - time.monotonic()
        if sleep_for > 0:
            time.sleep(sleep_for)
        samples.append(take_snapshot(app, extra_root_pids, watch_pids))

    rows = app.rows()
    intervals = []
    hidden_wall = 0.0
    total_wall = 0.0
    for a, b in zip(samples, samples[1:]):
        wall = b["mono"] - a["mono"]
        if wall <= 0:
            continue
        mid_ms = (a["t_ms"] + b["t_ms"]) / 2.0
        mrow = common.nearest_row(rows, mid_ms)
        # A stopped metrics writer cannot prove its last visibility forever.
        if mrow is not None and abs(mrow["ts_unix_ms"] - mid_ms) > 1500:
            mrow = None
        win_vis = (mrow.get("desktop") or {}).get("window_visible") if mrow else None
        total_wall += wall
        if win_vis is False:
            hidden_wall += wall
        match = visibility is None or (visibility == "hidden" and win_vis is False) or (visibility == "visible" and win_vis is True)
        if not match:
            continue
        common_pids = set(a["cpu_map"]) & set(b["cpu_map"])
        cpu_s = sum(max(0.0, b["cpu_map"][pid] - a["cpu_map"][pid]) for pid in common_pids)
        core_s = None
        if a.get("core_cpu_s") is not None and b.get("core_cpu_s") is not None:
            core_s = max(0.0, b["core_cpu_s"] - a["core_cpu_s"])
        w_delta = 0.0
        w_found = False
        for pid, c0 in a.get("watch_cpu", {}).items():
            if pid in b.get("watch_cpu", {}):
                w_delta += max(0.0, b["watch_cpu"][pid] - c0)
                w_found = True
        intervals.append({"a": a, "b": b, "wall": wall, "cpu_s": cpu_s, "core_s": core_s, "watch_cpu_s": w_delta if w_found else None})

    wall_sum = sum(i["wall"] for i in intervals)
    cpu_average = (sum(i["cpu_s"] for i in intervals) / wall_sum * 100.0) if wall_sum > 0 else None
    core_vals = [i["core_s"] for i in intervals if i["core_s"] is not None]
    core_cpu_average = (sum(core_vals) / sum(i["wall"] for i in intervals if i["core_s"] is not None) * 100.0) if core_vals and sum(i["wall"] for i in intervals if i["core_s"] is not None) > 0 else None

    start_ms = intervals[0]["a"]["t_ms"] if intervals else samples[0]["t_ms"]
    end_ms = intervals[-1]["b"]["t_ms"] if intervals else samples[-1]["t_ms"]

    def desk(key: str):
        return lambda row: (row.get("desktop") or {}).get(key)

    pass_delta, _ = common.counter_delta(rows, start_ms, end_ms, desk("state_materialization_passes"))
    ipc_delta, _ = common.counter_delta(rows, start_ms, end_ms, desk("state_ipc_requests"))
    _, probe_rate = common.counter_delta(rows, start_ms, end_ms, desk("shared_discovery_probes"))
    _, shared_ipc_rate = common.counter_delta(rows, start_ms, end_ms, desk("shared_tauri_ipc_requests"))
    probe_ols = common.counter_rate_per_min(rows, start_ms, end_ms, desk("shared_discovery_probes"))
    shared_ipc_ols = common.counter_rate_per_min(rows, start_ms, end_ms, desk("shared_tauri_ipc_requests"))
    watch_ols = common.counter_rate_per_min(rows, start_ms, end_ms, desk("shared_watch_calls"))
    events_ols = common.counter_rate_per_min(rows, start_ms, end_ms, desk("shared_events_emitted"))
    ipc_ols = common.counter_rate_per_min(rows, start_ms, end_ms, desk("state_ipc_requests"))
    mat_ols = common.counter_rate_per_min(rows, start_ms, end_ms, desk("state_materialization_passes"))

    span_s = (end_ms - start_ms) / 1000.0 if end_ms > start_ms else duration_s
    native_probe_rate = common.probe_rate_from_interval_sums(rows, start_ms, end_ms)
    reasons = set()
    for row in rows:
        reasons.update(((row.get("desktop") or {}).get("shared_probe_reasons") or {}).keys())
    probe_reason_deltas = {
        key: common.counter_delta(rows, start_ms, end_ms,
            lambda row, k=key: ((row.get("desktop") or {}).get("shared_probe_reasons") or {}).get(k))[0]
        for key in sorted(reasons)
    }
    return {
        "requested_duration_s": round(duration_s, 3),
        "measured_span_s": round(span_s, 3),
        "visibility_filter": visibility or "all",
        "resource_coalition": app.coalition_name,
        "window_hidden_fraction": common.round_or_none(hidden_wall / total_wall if total_wall > 0 else None, 4),
        "intervals_used": len(intervals),
        "cpu_average": common.round_or_none(cpu_average),
        "core_cpu_average": common.round_or_none(core_cpu_average),
        "memory_physical_footprint_mib": common.round_or_none(common.mean(i["b"]["fp_sum"] for i in intervals)),
        "memory_physical_footprint_peak_mib": common.round_or_none(peak_val(i["b"]["fp_sum"] for i in intervals)),
        "webkit_footprint_mib": common.round_or_none(common.mean(i["b"]["wk_fp"] for i in intervals)),
        "state_materializations": pass_delta,
        "state_materializations_per_min": common.round_or_none(mat_ols, 3),
        "ipc_requests": ipc_delta,
        "state_ipc_per_min": common.round_or_none(ipc_ols, 3),
        "shared_probe_reason_deltas": probe_reason_deltas,
        "shared_discovery_probes_delta": common.round_or_none(probe_ols * span_s / 60.0, 3) if probe_ols is not None else None,
        "daemon_absent_probes_per_min": common.round_or_none(native_probe_rate, 3) if native_probe_rate is not None else common.round_or_none(probe_ols, 3),
        "daemon_absent_probes_rate_method": "native_inter_probe_interval_sums" if native_probe_rate is not None else "fallback_counter",
        "shared_tauri_ipc_per_min": common.round_or_none(shared_ipc_ols, 3),
        "shared_tauri_ipc_delta": common.round_or_none(shared_ipc_rate * span_s / 60.0, 3) if shared_ipc_rate is not None else None,
        "shared_watch_calls_per_min": common.round_or_none(watch_ols, 3),
        "shared_events_per_min": common.round_or_none(events_ols, 3),
        "watched_pids_cpu_average": (lambda vals, ws: common.round_or_none(sum(vals) / sum(ws) * 100.0) if vals and sum(ws) > 0 else None)([i["watch_cpu_s"] for i in intervals if i["watch_cpu_s"] is not None], [i["wall"] for i in intervals if i["watch_cpu_s"] is not None]),
        "watched_pids_footprint_mib": common.round_or_none(common.mean(next(iter(i["b"]["watch_fp"].values()), None) for i in intervals)),
        "note": "counter deltas/rates computed between native metric rows bracketing selected intervals; rates per min: exact 0.0 when unchanged; OLS slope over window when >=3 increments; inter-transition spacing for 1-2 increments; null if insufficient observations",
    }


def peak_val(values) -> Optional[float]:
    vals = [float(v) for v in values if v is not None]
    return max(vals) if vals else None


def apply_phase_to_result(result: dict[str, Any], phase: dict[str, Any]) -> None:
    for key in ("duration_seconds", "cpu_average", "core_cpu_average", "memory_physical_footprint_mib",
                "memory_physical_footprint_peak_mib", "webkit_footprint_mib", "state_materializations",
                "ipc_requests", "daemon_absent_probes_per_min", "shared_tauri_ipc_per_min", "window_hidden_fraction"):
        if key == "duration_seconds":
            result[key] = phase["measured_span_s"]
        else:
            result[key] = phase[key]


def run_p01(app_exe: Path, bundle_id: str, work_dir: Path, repetitions: int) -> dict[str, Any]:
    result = common.base_result("P01", "measured")
    times_ms: list[int] = []
    setup_to_ready_ms: list[float] = []
    per_run: list[dict[str, Any]] = []
    for idx in range(repetitions):
        app = AppProcess(app_exe, work_dir, bundle_id, metrics_name=f"p01-r{idx}.jsonl")
        try:
            app.start()
            ready_row = app.wait_ready(timeout_s=45.0)
            ready_ms = (ready_row.get("desktop") or {}).get("webview_ready_unix_ms")
            first_ts = rows_first_ts(app.rows())
            cold_ms = (ready_ms - app.spawn_ms) if ready_ms else None
            if cold_ms is not None and cold_ms >= 0:
                times_ms.append(cold_ms)
            if ready_ms and first_ts:
                setup_to_ready_ms.append(ready_ms - first_ts)
            per_run.append({"run": idx, "cold_start_ms": cold_ms, "setup_to_ready_ms": round(ready_ms - first_ts, 1) if ready_ms and first_ts else None})
        finally:
            app.cleanup()
    if len(times_ms) != repetitions:
        result["status"] = "partial"
        result["reason"] = "first-state IPC timestamp not verified for every repetition"
    result["observations"] = {
        "cold_start_ms_values": times_ms,
        "cold_start_ms_mean": common.mean(times_ms),
        "cold_start_ms_median": sorted(times_ms)[len(times_ms) // 2] if times_ms else None,
        "setup_to_ready_ms_mean": common.mean(setup_to_ready_ms),
        "definition": "native mark_webview_ready wall timestamp minus external Popen launch wall timestamp (isolated fresh HOME per repetition); operational_time_ms not separately instrumented",
        "operational_time_ms": None,
        "runs": per_run,
    }
    result["duration_seconds"] = sum(r.get("cold_start_ms") or 0 for r in per_run) / 1000.0 if per_run else None
    return result


def rows_first_ts(rows: list[dict[str, Any]]) -> Optional[int]:
    return min((r["ts_unix_ms"] for r in rows), default=None)


def run_idle_pair(app_exe: Path, bundle_id: str, work_dir: Path, scenario_id: str, duration_s: float, background: bool) -> dict[str, Any]:
    result = common.base_result(scenario_id)
    app = AppProcess(app_exe, work_dir, bundle_id)
    try:
        app.start()
        ready = app.wait_ready()
        time.sleep(5.0)  # warmup after webview_ready so initial subscriptions settle
        foreground_phase = None
        hidden_phase = None
        hide_info: dict[str, Any] = {}
        if background:
            foreground_phase = phase_summary(app, min(20.0, duration_s), "visible")
            ok, detail = sampler.set_app_visibility(app.proc.pid, False) if app.proc else (False, "no process")
            hide_info = {"attempted_hide": True, "osascript_ok": ok, "detail": detail}
            if ok:
                hidden_confirmed = app.wait_hidden(timeout_s=10.0)
            else:
                hidden_confirmed = False
            hidden_phase = phase_summary(app, duration_s, "hidden" if hidden_confirmed else None)
            hide_info["native_hidden_confirmed"] = hidden_confirmed
            # Restore and measure one bounded foreground resume window.
            sampler.set_app_visibility(app.proc.pid, True)
            time.sleep(0.5)
            resume_phase = phase_summary(app, 4.0, "visible")
            hide_info["resume_4s_state_ipc_delta"] = resume_phase["ipc_requests"]
            hide_info["resume_4s_materializations_delta"] = resume_phase["state_materializations"]
            result["window_hidden_fraction"] = hidden_phase["window_hidden_fraction"]
            verified = hidden_confirmed and (hidden_phase["window_hidden_fraction"] or 0) >= 0.8
            result["status"] = "measured" if verified else "partial"
            if not verified:
                result["reason"] = "hidden window state not verified via native window_visible samples (Accessibility permission or focus policy)"
            apply_phase_to_result(result, hidden_phase)
            result["window_hidden_fraction"] = hidden_phase["window_hidden_fraction"]
        else:
            foreground_phase = phase_summary(app, duration_s, "visible")
            result["status"] = "measured"
            apply_phase_to_result(result, foreground_phase)

        leftovers = fixture_managed_process_count(app)
        result["unexpected_managed_processes"] = leftovers
        result["observations"] = {
            "foreground": foreground_phase,
            "background": hidden_phase,
            "hide": hide_info,
            "metric_definitions": {
                "cpu_average": "all client PIDs (root + descendants + attributed WebKit XPCs), single-core %",
                "core_cpu_average": "native desktop main process only, single-core %",
                "ipc_requests": "native get_app_state / get_app_state_delta / get_cached_task_log Tauri calls",
                "state_materializations": "native journal materialization passes (includes native 15s journal repair, not WebView reads)",
            },
        }
        return result
    finally:
        app.cleanup()


def run_daemon_absent(app_exe: Path, bundle_id: str, work_dir: Path, duration_s: float) -> dict[str, Any]:
    result = common.base_result("P05", "measured")
    app = AppProcess(app_exe, work_dir, bundle_id)
    sockets_before = sampler.find_unix_sockets(app.home)
    try:
        app.start()
        app.wait_ready()
        time.sleep(5.0)
        sockets_after_start = sampler.find_unix_sockets(app.home)
        fg = phase_summary(app, duration_s, "visible")
        ok, detail = sampler.set_app_visibility(app.proc.pid, False)
        hidden_ok = app.wait_hidden(timeout_s=10.0) if ok else False
        bg = phase_summary(app, max(duration_s, 90.0), "hidden" if hidden_ok else None)
        sampler.set_app_visibility(app.proc.pid, True)
        bg_hidden_fraction = bg["window_hidden_fraction"] or 0.0
        result["status"] = "measured" if (ok and hidden_ok and bg_hidden_fraction >= 0.8 and not sockets_before and not sockets_after_start) else "partial"
        if result["status"] != "measured":
            result["reason"] = f"verification incomplete: bg_hidden_ok={hidden_ok}, sockets_before={len(sockets_before)}, sockets_after_start={len(sockets_after_start)}, hide_detail={detail}"
        apply_phase_to_result(result, fg)
        result["observations"] = {
            "foreground": fg,
            "background": bg,
            "background_discovery_probes_per_min": bg["daemon_absent_probes_per_min"],
            "foreground_shared_tauri_ipc_per_min": fg["shared_tauri_ipc_per_min"],
            "socket_files_observed": [str(p) for p in sockets_after_start],
            "hide": {"osascript_ok": ok, "native_hidden_confirmed": hidden_ok, "detail": detail},
        }
        result["unexpected_managed_processes"] = fixture_managed_process_count(app)
        return result
    finally:
        app.cleanup()


def run_daemon_running(app_exe: Path, bundle_id: str, work_dir: Path, duration_s: float) -> dict[str, Any]:
    result = common.base_result("P06")
    home = Path(tempfile.mkdtemp(prefix="alp-home-p06-", dir="/tmp"))
    os.chmod(home, 0o700)
    daemon_metrics = work_dir / f"daemon-metrics-{time.monotonic_ns()}.jsonl"
    daemon_log = open(work_dir / f"daemon-{time.monotonic_ns()}.log", "wb")
    daemon_env = isolated_env(home, daemon_metrics)
    daemon_proc: Optional[subprocess.Popen[bytes]] = None
    app = AppProcess(app_exe, work_dir, bundle_id, home=home, metrics_name=f"desktop-p06-{time.monotonic_ns()}.jsonl")
    try:
        # Match production order: desktop initializes profile first, then shared daemon starts.
        app.start()
        app.wait_ready(timeout_s=40.0)
        daemon_proc = subprocess.Popen([str(app_exe), "--shared-core-daemon"], env=daemon_env, stdout=daemon_log, stderr=daemon_log, start_new_session=True)
        deadline = time.monotonic() + 20.0
        sockets = []
        while time.monotonic() < deadline:
            sockets = sampler.find_unix_sockets(home)
            if sockets and daemon_proc.poll() is None:
                break
            if daemon_proc.poll() is not None:
                tail = daemon_log.name
                raise RuntimeError(f"shared daemon exited during startup code={daemon_proc.returncode} (log {tail})")
            time.sleep(0.1)
        if not sockets:
            raise RuntimeError("shared daemon socket did not appear within 20s")
        socket_seen_ms = common.now_ms()

        # Wait for the desktop's native observer to auto-discover daemon and issue its first watch.
        discover_deadline = time.monotonic() + 25.0
        discovered_row = None
        while time.monotonic() < discover_deadline:
            rows = app.rows()
            watched = [r for r in rows if ((r.get("desktop") or {}).get("shared_watch_calls") or 0) >= 1]
            if watched:
                discovered_row = watched[-1]
                break
            time.sleep(0.1)
        if discovered_row is None:
            raise RuntimeError("desktop native observer did not start shared watch within 25s of external daemon start")
        discovery_latency_ms = (discovered_row.get("desktop", {}).get("shared_watch_calls") and common.now_ms() - socket_seen_ms) or None
        # Use native row timestamp instead of loop exit wall time for tighter bound.
        discovery_latency_ms = discovered_row["ts_unix_ms"] - socket_seen_ms
        time.sleep(6.0)  # settle after initial snapshot subscription

        fg = phase_summary(app, duration_s, "visible", watch_pids={daemon_proc.pid})
        ok, detail = sampler.set_app_visibility(app.proc.pid, False)
        hidden_ok = app.wait_hidden(timeout_s=10.0) if ok else False
        bg = phase_summary(app, duration_s, "hidden" if hidden_ok else None, watch_pids={daemon_proc.pid})
        sampler.set_app_visibility(app.proc.pid, True)
        daemon_cpu_pct = bg.get("watched_pids_cpu_average")
        daemon_fp_mib = bg.get("watched_pids_footprint_mib")

        result["status"] = "measured" if (hidden_ok and (bg["window_hidden_fraction"] or 0) >= 0.8) else "partial"
        apply_phase_to_result(result, bg)
        result["observations"] = {
            "foreground": fg,
            "background": bg,
            "daemon_socket_path": str(sockets[0]),
            "external_daemon_auto_discovery_latency_ms": discovery_latency_ms,
            "daemon_background_cpu_average": common.round_or_none(daemon_cpu_pct),
            "daemon_background_footprint_mib": common.round_or_none(daemon_fp_mib),
            "shared_tauri_ipc_per_min_note": "WebView->native shared Tauri IPC rate (native long-poll runs in Rust and is counted separately in shared_watch_calls_per_min)",
        }
        result["shared_tauri_ipc_per_min"] = bg["shared_tauri_ipc_per_min"]
        result["unexpected_managed_processes"] = fixture_managed_process_count(app)
        return result
    finally:
        app.cleanup()
        stop_owned_process(daemon_proc)
        daemon_log.close()
        shutil.rmtree(home, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path)
    parser.add_argument("--scenario", default="P01,P02,P03,P05,P06", help="comma-separated ids (or 'all')")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--duration-scale", type=float, default=1.0)
    parser.add_argument("--duration-seconds", type=float, help="override per-scenario base duration (seconds)")
    parser.add_argument("--repetitions", type=int, default=3)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--skip-frontend-build", action="store_true")
    parser.add_argument("--compare-with", type=Path, help="baseline results.json to compare against after running")
    parser.add_argument("--fail-on-target-miss", action="store_true")
    args = parser.parse_args()

    manifest = compare.load_manifest()
    scenario_defs = {s["id"]: s for s in manifest["scenarios"]}
    if args.list:
        for s in manifest["scenarios"]:
            print(f"{s['id']}\t{s['name']}\tauto_macos={s['auto_macos']}\tduration={s['duration_seconds']}s\trequires={','.join(s['requires'])}")
        return 0

    if platform.system() != "Darwin":
        print("This Python runner executes macOS scenarios only; on Windows run scripts/perf/windows/run.ps1", file=sys.stderr)
        return 2

    app = (args.app or default_app_path()).resolve()
    exe = app / "Contents" / "MacOS" / DEFAULT_EXECUTABLE
    if not exe.is_file():
        print(f"Release executable missing: {exe} (pass --app /path/AgentLink.app after building release)", file=sys.stderr)
        return 2

    build_identity = common.verify_build_receipt(REPO, app)
    if build_identity["status"] != "verified":
        print(f"WARNING: unverified build identity: {build_identity.get('reason')}. Results are diagnostic only.", file=sys.stderr)

    requested = [s["id"] for s in manifest["scenarios"]] if args.scenario == "all" else [part.strip() for part in args.scenario.split(",") if part.strip()]
    unknown = [s for s in requested if s not in scenario_defs]
    if unknown:
        print(f"Unknown scenario ids: {unknown}", file=sys.stderr)
        return 2

    run_id = time.strftime("%Y%m%d-%H%M%S")
    out_dir = (args.out or (REPO / "target" / "perf-results" / f"run-{run_id}")).resolve()
    work_dir = out_dir / "work"
    work_dir.mkdir(parents=True, exist_ok=True)

    exe_mtime = exe.stat().st_mtime
    critical_sources = [
        REPO / "apps/desktop/src/ui.rs",
        REPO / "apps/desktop/src/shared_observer.rs",
        REPO / "crates/application/src/transfer_memory_metrics.rs",
        REPO / "crates/session-core/src/terminal_workspace.rs",
        REPO / "crates/session-core/src/daemon_start.rs",
    ]
    stale_sources = [str(p) for p in critical_sources if p.is_file() and p.stat().st_mtime > exe_mtime]
    if stale_sources:
        print(f"Release binary {exe} is older than modified sources: {stale_sources}. Rebuild release first (python3 scripts/perf/macos/build_release.py).", file=sys.stderr)
        return 2

    codesign = common.run_capture(["codesign", "--verify", "--deep", "--strict", str(app)], timeout=30)
    scale = args.duration_scale
    duration_for = lambda sid: max(2.0, (args.duration_seconds or float(scenario_defs[sid]["duration_seconds"])) * scale)

    results: list[dict[str, Any]] = []
    for sid in requested:
        definition = scenario_defs[sid]
        print(f"=== running {sid} {definition['name']} ===", flush=True)
        if not definition["auto_macos"]:
            result = common.base_result(sid, "not_executed", "requires external/unrun fixture: " + ", ".join(definition["requires"]))
            results.append(result)
            continue
        try:
            if sid == "P01":
                result = run_p01(exe, "dev.devbridge.desktop", work_dir, args.repetitions)
            elif sid == "P02":
                result = run_idle_pair(exe, "dev.devbridge.desktop", work_dir, sid, duration_for(sid), background=False)
            elif sid == "P03":
                result = run_idle_pair(exe, "dev.devbridge.desktop", work_dir, sid, duration_for(sid), background=True)
            elif sid == "P05":
                result = run_daemon_absent(exe, "dev.devbridge.desktop", work_dir, duration_for(sid))
            elif sid == "P06":
                result = run_daemon_running(exe, "dev.devbridge.desktop", work_dir, duration_for(sid))
            else:
                result = common.base_result(sid, "not_executed", "not implemented by this runner")
        except Exception as exc:
            result = common.base_result(sid, "not_executed", f"scenario failed with {type(exc).__name__}: {exc}")
        results.append(result)
        (work_dir / f"{sid}-last-result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"    status={result['status']} reason={result.get('reason')}", flush=True)

    # Build frontend for exact Vite entry JS measurement and measure release .app bytes.
    # A verified receipt records the exact frontend output that was bundled.
    # Do not rebuild another frontend and attribute its bytes to that app.
    if build_identity["status"] == "verified":
        fe_info = build_identity["receipt"].get("frontend", {})
    else:
        fe_info = common.build_frontend_and_parse(REPO, skip=args.skip_frontend_build)
    artifacts = common.measure_artifacts(REPO, app)
    artifacts.update(fe_info)
    final_identity = common.verify_build_receipt(REPO, app)
    if final_identity["status"] != "verified" or final_identity["binary_sha256"] != build_identity["binary_sha256"]:
        build_identity = final_identity
        build_identity["status"] = "unverified"
        build_identity["reason"] = "source or executable identity was not verified throughout sampling"

    # Add an explicit artifact result entry so status counts are uniform.
    results.append({
        **common.base_result("artifacts", "measured"),
        "app_file_total_mib": artifacts.get("app_file_total_mib"),
        "entry_js_kb": artifacts.get("entry_js_vite_kb"),
    })

    # Clean temporary work files with metrics/logs retained for auditability, but remove bulky lock leftovers.
    metadata = {
        "platform": platform.system(),
        "host": common.host_info(),
        "git": common.git_info(REPO),
        "build_identity": build_identity,
        "app_path": str(app),
        "codesign_valid": codesign.returncode == 0,
        "duration_scale": scale,
        "artifacts": artifacts,
        "metric_notes": {
            "memory_private_mib": None,
            "memory_private_mib_reason": "macOS native metric is Physical Footprint (report section 9); Windows Private Bytes not reported here",
            "memory_physical_footprint_mib": "sum of per-process /usr/bin/footprint JSON footprint (physical bytes) over client tree + attributed WebKit XPCs",
        },
    }
    results_path = common.write_results(out_dir, results, metadata)
    print(f"wrote {results_path}")

    payload = compare.load_payload(results_path)
    gates = compare.evaluate_gates(payload, manifest)
    summary = {
        "passed": sum(1 for g in gates if g["passed"] is True),
        "failed": sum(1 for g in gates if g["passed"] is False),
        "ungraded": sum(1 for g in gates if g["passed"] is None),
        "ideal_met": sum(1 for g in gates if g["ideal_met"] is True),
    }
    print("Gate summary:", json.dumps(summary))
    for gate in gates:
        state = gate["status"]
        print(f"  [{state}] {gate['scope']}.{gate['metric']} = {gate['value']} (stage1 limit {gate['stage1_limit']})")

    if args.compare_with:
        baseline = compare.load_payload(args.compare_with)
        comparison = compare.compare_payloads(baseline, payload, manifest)
        cmp_path = out_dir / "comparison.json"
        cmp_path.write_text(json.dumps(comparison, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"wrote {cmp_path}")
        print("comparison gate summary:", json.dumps(comparison["summary"]))

    strict = compare.strict_evidence(payload, manifest, requested)
    print("Strict evidence:", json.dumps(strict, ensure_ascii=False))
    (out_dir / "strict-evidence.json").write_text(json.dumps(strict, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return 1 if (args.fail_on_target_miss and (summary["failed"] or strict["status"] != "PASS")) else 0


if __name__ == "__main__":
    raise SystemExit(main())
