#!/usr/bin/env python3
"""Compare two AgentLink perf result sets and evaluate report stage-1 / ideal gates.

Usage:
  python3 scripts/perf/compare/compare.py results.json
  python3 scripts/perf/compare/compare.py baseline_results.json candidate_results.json --json-out cmp.json
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any, Optional

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))
import common  # noqa: E402


def load_payload(path: Path) -> dict[str, Any]:
    target = path / "results.json" if path.is_dir() else path
    data = json.loads(target.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or "results" not in data:
        raise ValueError(f"not a perf results file: {target}")
    return data


def load_manifest(path: Optional[Path] = None) -> dict[str, Any]:
    manifest_path = path or (ROOT / "scenarios" / "manifest.json")
    return json.loads(manifest_path.read_text(encoding="utf-8"))


def _check(scope: str, metric: str, value: Optional[float], limit: Optional[float], ideal: Optional[float], note: str = "") -> dict[str, Any]:
    passed = (value <= limit) if (value is not None and limit is not None) else None
    ideal_met = (value <= ideal) if (value is not None and ideal is not None) else None
    return {
        "scope": scope,
        "metric": metric,
        "value": common.round_or_none(value, 4) if value is not None else None,
        "stage1_limit": limit,
        "passed": passed,
        "ideal_value": ideal,
        "ideal_met": ideal_met,
        "note": note,
    }


def evaluate_gates(payload: dict[str, Any], manifest: dict[str, Any]) -> list[dict[str, Any]]:
    targets = manifest["targets"]
    checks: list[dict[str, Any]] = []
    artifacts = (payload.get("metadata") or {}).get("artifacts") or {}
    checks.append(_check("artifacts", "app_file_total_mib", artifacts.get("app_file_total_mib"), targets["macos_app_mib_max_stage1"], targets["macos_app_mib_ideal"]))
    checks.append(_check("artifacts", "app_official_format_targz_mib", artifacts.get("app_official_format_targz_mib"), targets["macos_update_package_mib_max_stage1"], targets["macos_update_package_mib_ideal"], "official updater tar command on unsigned local app payload"))
    checks.append(_check("artifacts", "entry_js_vite_kb", artifacts.get("entry_js_vite_kb"), targets["entry_js_kb_max_stage1"], targets["entry_js_kb_ideal"], "Vite production build printed entry JS size"))

    for result in payload.get("results", []):
        sid = result.get("scenario")
        status = result.get("status")
        if status not in ("measured", "partial"):
            continue
        if sid == "P01":
            value = (result.get("observations") or {}).get("cold_start_ms_mean")
            checks.append(_check(sid, "webview_first_state_ipc_ms", value, None, None, "report specifies measurement, no numeric stage-1 ceiling"))
        elif sid == "P02":
            checks.append(_check(sid, "core_cpu_average", result.get("core_cpu_average"), targets["core_idle_cpu_pct_max_stage1"], targets["core_idle_cpu_pct_ideal"]))
            checks.append(_check(sid, "unexpected_managed_processes", result.get("unexpected_managed_processes"), 0, 0))
        elif sid == "P03":
            verified = status == "measured" and (result.get("window_hidden_fraction") or 0) >= 0.8
            note = "" if verified else "hidden window not verified (window_hidden_fraction < 0.8 or partial)"
            checks.append(_check(sid, "core_cpu_average", result.get("core_cpu_average"), targets["core_idle_cpu_pct_max_stage1"] if verified else None, targets["core_idle_cpu_pct_ideal"] if verified else None, note))
            checks.append(_check(sid, "client_cpu_average", result.get("cpu_average"), targets["client_background_idle_cpu_pct_max_stage1"] if verified else None, targets["client_background_idle_cpu_pct_ideal"] if verified else None, note))
            ipc_rate = (result.get("observations") or {}).get("state_ipc_per_min", ((result.get("observations") or {}).get("background") or {}).get("state_ipc_per_min"))
            item = _check(sid, "background_state_ipc_per_min", ipc_rate, None, targets["background_display_updates_ideal"], note + " stage-1 text target is qualitative ('极少')")
            checks.append(item)
        elif sid == "P05":
            obs = result.get("observations") or {}
            rates = [r for r in (result.get("daemon_absent_probes_per_min"), obs.get("background_discovery_probes_per_min"), obs.get("foreground_shared_tauri_ipc_per_min")) if r is not None]
            max_rate = max(rates) if rates else None
            checks.append(_check(sid, "max_daemon_absent_probe_or_ipc_rate_per_min", max_rate, targets["daemon_absent_probes_per_min_max_stage1"], 0, "max of foreground/background native discovery and foreground shared Tauri IPC per minute"))
            checks.append(_check(sid, "unexpected_managed_processes", result.get("unexpected_managed_processes"), 0, 0))
        elif sid == "P06":
            checks.append(_check(sid, "unexpected_managed_processes", result.get("unexpected_managed_processes"), 0, 0))
            ipc_rate = (result.get("observations") or {}).get("background", {}).get("state_ipc_per_min")
            checks.append(_check(sid, "background_state_ipc_per_min", ipc_rate, None, targets["background_display_updates_ideal"], "ideal-only target"))
    return checks


COMPARE_FIELDS = (
    "cpu_average",
    "core_cpu_average",
    "memory_physical_footprint_mib",
    "state_materializations",
    "ipc_requests",
    "daemon_absent_probes_per_min",
    "shared_tauri_ipc_per_min",
)


def compare_payloads(baseline: dict[str, Any], candidate: dict[str, Any], manifest: dict[str, Any]) -> dict[str, Any]:
    b_plat = (baseline.get("metadata") or {}).get("platform")
    c_plat = (candidate.get("metadata") or {}).get("platform")
    compatible = bool(b_plat and b_plat == c_plat)
    b_results = {r["scenario"]: r for r in baseline.get("results", [])}
    c_results = {r["scenario"]: r for r in candidate.get("results", [])}
    comparisons: list[dict[str, Any]] = []
    for sid in sorted(set(b_results) | set(c_results)):
        b, c = b_results.get(sid), c_results.get(sid)
        entry: dict[str, Any] = {
            "scenario": sid,
            "baseline_status": b.get("status") if b else None,
            "candidate_status": c.get("status") if c else None,
            "deltas": {},
        }
        if b and c and compatible:
            for field in COMPARE_FIELDS:
                bv, cv = b.get(field), c.get(field)
                if isinstance(bv, (int, float)) and isinstance(cv, (int, float)):
                    delta = cv - bv
                    pct = (delta / bv * 100.0) if bv else None
                    entry["deltas"][field] = {"before": round(bv, 4), "after": round(cv, 4), "delta": round(delta, 4), "pct": round(pct, 2) if pct is not None else None}
            b_cold = (b.get("observations") or {}).get("cold_start_ms_mean")
            c_cold = (c.get("observations") or {}).get("cold_start_ms_mean")
            if isinstance(b_cold, (int, float)) and isinstance(c_cold, (int, float)):
                entry["deltas"]["webview_first_state_ipc_ms"] = {"before": round(b_cold, 1), "after": round(c_cold, 1), "delta": round(c_cold - b_cold, 1), "pct": round((c_cold - b_cold) / b_cold * 100.0, 2) if b_cold else None}
        comparisons.append(entry)

    b_artifacts = (baseline.get("metadata") or {}).get("artifacts") or {}
    c_artifacts = (candidate.get("metadata") or {}).get("artifacts") or {}
    artifact_deltas = {}
    for field in ("app_file_total_mib", "app_official_format_targz_mib", "entry_js_vite_kb", "entry_js_vite_gzip_kb"):
        bv, cv = b_artifacts.get(field), c_artifacts.get(field)
        if isinstance(bv, (int, float)) and isinstance(cv, (int, float)):
            artifact_deltas[field] = {"before": bv, "after": cv, "delta": round(cv - bv, 3), "pct": round((cv - bv) / bv * 100.0, 2) if bv else None}

    b_gates = evaluate_gates(baseline, manifest)
    c_gates = evaluate_gates(candidate, manifest)
    b_gate_map = {(g["scope"], g["metric"]): g for g in b_gates}
    regressions = []
    for gate in c_gates:
        prior = b_gate_map.get((gate["scope"], gate["metric"]))
        if prior and prior["passed"] is True and gate["passed"] is False:
            regressions.append({"scope": gate["scope"], "metric": gate["metric"], "before": prior["value"], "after": gate["value"], "stage1_limit": gate["stage1_limit"]})

    summary = {
        "gates": {
            "baseline_passed": sum(1 for g in b_gates if g["passed"] is True),
            "baseline_failed": sum(1 for g in b_gates if g["passed"] is False),
            "candidate_passed": sum(1 for g in c_gates if g["passed"] is True),
            "candidate_failed": sum(1 for g in c_gates if g["passed"] is False),
            "candidate_ungraded": sum(1 for g in c_gates if g["passed"] is None),
            "candidate_ideal_met": sum(1 for g in c_gates if g["ideal_met"] is True),
        },
        "regressions": regressions,
        "scenarios_measured": sum(1 for r in candidate.get("results", []) if r["status"] == "measured"),
        "scenarios_partial": sum(1 for r in candidate.get("results", []) if r["status"] == "partial"),
        "scenarios_not_executed": sum(1 for r in candidate.get("results", []) if r["status"] == "not_executed"),
    }
    return {
        "compatible_platform": compatible,
        "platform": c_plat,
        "baseline_generated_at_unix_ms": baseline.get("generated_at_unix_ms"),
        "candidate_generated_at_unix_ms": candidate.get("generated_at_unix_ms"),
        "artifact_deltas": artifact_deltas,
        "scenario_deltas": comparisons,
        "candidate_gates": c_gates,
        "summary": summary,
    }


def print_comparison(report: dict[str, Any]) -> None:
    print("Gate summary:", json.dumps(report["summary"], ensure_ascii=False))
    if report.get("artifact_deltas"):
        print("Artifact deltas:")
        for key, item in report["artifact_deltas"].items():
            print(f"  {key}: {item['before']} -> {item['after']} (delta {item['delta']:+}, {item['pct']}%)")
    for item in report.get("candidate_gates", []):
        state = {True: "PASS", False: "FAIL", None: "INFO/UNGRADED"}[item["passed"]]
        ideal = "" if item["ideal_met"] is None else f" ideal={'yes' if item['ideal_met'] else 'no'}"
        print(f"  [{state}] {item['scope']}.{item['metric']} = {item['value']} (limit {item['stage1_limit']}){ideal}" + (f" -- {item['note']}" if item.get("note") else ""))
    for item in report.get("scenario_deltas", []):
        if not item["deltas"]:
            continue
        print(f"  delta {item['scenario']} ({item['baseline_status']} -> {item['candidate_status']}):")
        for field, d in item["deltas"].items():
            pct = f", {d['pct']}%" if d.get("pct") is not None else ""
            print(f"      {field}: {d['before']} -> {d['after']} ({d['delta']:+}{pct})")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", nargs="+", type=Path, help="results.json or run dir (1 arg = gate eval, 2 args = compare)")
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--json-out", type=Path)
    parser.add_argument("--fail-on-regression", action="store_true")
    parser.add_argument("--fail-on-target-miss", action="store_true")
    args = parser.parse_args()
    if len(args.paths) > 2:
        parser.error("expected 1 or 2 result paths")

    manifest = load_manifest(args.manifest)
    first = load_payload(args.paths[0])
    if len(args.paths) == 1:
        gates = evaluate_gates(first, manifest)
        summary = {
            "passed": sum(1 for g in gates if g["passed"] is True),
            "failed": sum(1 for g in gates if g["passed"] is False),
            "ungraded": sum(1 for g in gates if g["passed"] is None),
            "ideal_met": sum(1 for g in gates if g["ideal_met"] is True),
        }
        report = {"platform": (first.get("metadata") or {}).get("platform"), "summary": summary, "gates": gates}
        print(json.dumps(report, ensure_ascii=False, indent=2))
        failed = summary["failed"]
        out = args.json_out
    else:
        second = load_payload(args.paths[1])
        report = compare_payloads(first, second, manifest)
        print_comparison(report)
        failed = report["summary"]["candidate_failed"]
        regressions = len(report["summary"]["regressions"])
        out = args.json_out
        if args.fail_on_regression and (regressions or not report["compatible_platform"]):
            return 1

    if out:
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"wrote {out}")
    if args.fail_on_target_miss and failed:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
