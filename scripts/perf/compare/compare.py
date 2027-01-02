#!/usr/bin/env python3
"""Compare two AgentLink perf result sets and evaluate report stage-1 / ideal gates.

Usage:
  python3 scripts/perf/compare/compare.py results.json
  python3 scripts/perf/compare/compare.py baseline_results.json candidate_results.json --json-out cmp.json
"""
from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path
from typing import Any, Optional

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))
import common  # noqa: E402


def load_payload(path: Path) -> dict[str, Any]:
    target = path / "results.json" if path.is_dir() else path
    data = json.loads(target.read_text(encoding="utf-8-sig"))
    if not isinstance(data, dict) or "results" not in data:
        raise ValueError(f"not a perf results file: {target}")
    return data


def load_manifest(path: Optional[Path] = None) -> dict[str, Any]:
    manifest_path = path or (ROOT / "scenarios" / "manifest.json")
    return json.loads(manifest_path.read_text(encoding="utf-8"))


def _number(value: Any) -> Optional[float]:
    return float(value) if isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value) and value >= 0 else None


def _check(scope: str, metric: str, value: Optional[float], limit: Optional[float], ideal: Optional[float],
           note: str = "", *, evidence: str = "measured") -> dict[str, Any]:
    value = _number(value)
    if evidence == "not_executed":
        status = "NOT_EXECUTED"
    elif evidence != "measured" or value is None:
        status = "INCONCLUSIVE"
    elif limit is not None and value > limit:
        status = "FAIL"
    else:
        status = "PASS"
    # Preserve numeric threshold semantics for existing comparative summaries.
    passed = (status == "PASS") if (status in ("PASS", "FAIL") and limit is not None) else None
    ideal_met = (value <= ideal) if (value is not None and ideal is not None and evidence == "measured") else None
    return {
        "scope": scope, "metric": metric, "value": common.round_or_none(value, 4),
        "stage1_limit": limit, "passed": passed, "ideal_value": ideal, "ideal_met": ideal_met,
        "status": status, "note": note,
    }


def evaluate_gates(payload: dict[str, Any], manifest: dict[str, Any]) -> list[dict[str, Any]]:
    targets = manifest["targets"]
    checks: list[dict[str, Any]] = []
    metadata = payload.get("metadata") or {}
    artifacts = metadata.get("artifacts") or {}
    if metadata.get("platform") == "Darwin":
        evidence = "measured" if (metadata.get("build_identity") or {}).get("status") == "verified" else "partial"
        checks.append(_check("artifacts", "app_file_total_mib", artifacts.get("app_file_total_mib"), targets["macos_app_mib_max_stage1"], targets["macos_app_mib_ideal"], evidence=evidence))
        checks.append(_check("artifacts", "app_official_format_targz_mib", artifacts.get("app_official_format_targz_mib"), targets["macos_update_package_mib_max_stage1"], targets["macos_update_package_mib_ideal"], "unsigned local payload in official tar format", evidence=evidence))
        checks.append(_check("artifacts", "entry_js_vite_kb", artifacts.get("entry_js_vite_kb"), targets["entry_js_kb_max_stage1"], targets["entry_js_kb_ideal"], "bundled Vite production entry", evidence=evidence))

    for result in payload.get("results", []):
        sid = result.get("scenario")
        if sid == "artifacts":
            continue
        status = result.get("status")
        if status == "not_executed":
            checks.append(_check(sid, "scenario_evidence", None, None, None, result.get("reason") or "scenario not executed", evidence=status))
            continue
        def add(metric, value, limit=None, ideal=None, note="", *, evidence=status):
            checks.append(_check(sid, metric, value, limit, ideal, note, evidence=evidence))
        obs = result.get("observations") or {}
        if sid == "P01":
            add("webview_first_state_ipc_ms", obs.get("cold_start_ms_mean"), note="measurement, not DOM interactive readiness")
            if metadata.get("platform") == "Windows":
                runs = obs.get("cold_start_ms_values")
                valid = isinstance(runs, list) and len(runs) >= 3 and all(_number(v) is not None for v in runs)
                add("windows_cold_start_worst_ms", max(runs) if valid else None,
                    targets["windows_cold_start_ms_max_stage1"], note="at least three complete native first-state IPC observations")
        elif sid == "P02":
            evidence = status
            if metadata.get("platform") == "Windows":
                fraction = _number(result.get("window_visible_fraction"))
                evidence = "measured" if status == "measured" and obs.get("app_ready") is True and fraction is not None and fraction >= 0.8 else "partial"
            add("core_cpu_average", result.get("core_cpu_average"), targets["core_idle_cpu_pct_max_stage1"], targets["core_idle_cpu_pct_ideal"], evidence=evidence)
            add("unexpected_managed_processes", result.get("unexpected_managed_processes"), 0, 0, evidence=evidence)
        elif sid in ("P03", "P04"):
            fraction = _number(result.get("window_hidden_fraction"))
            verified = status == "measured" and fraction is not None and fraction >= 0.8
            if metadata.get("platform") == "Windows":
                total = _number(result.get("sampled_intervals")) or 0
                native = _number(result.get("native_visibility_samples")) or 0
                verified = verified and obs.get("hide_request_posted") is True and total > 0 and native / total >= 0.8
            elif metadata.get("platform") == "Darwin":
                verified = verified and (obs.get("hide") or {}).get("native_hidden_confirmed") is True
            note = "" if verified else "hidden window not verified (window_hidden_fraction < 0.8 or incomplete evidence)"
            evidence = "measured" if verified else "partial"
            add("core_cpu_average", result.get("core_cpu_average"), targets["core_idle_cpu_pct_max_stage1"], targets["core_idle_cpu_pct_ideal"], note, evidence=evidence)
            add("client_cpu_average", result.get("cpu_average"), targets["client_background_idle_cpu_pct_max_stage1"], targets["client_background_idle_cpu_pct_ideal"], note, evidence=evidence)
            ipc_rate = obs.get("state_ipc_per_min", (obs.get("background") or {}).get("state_ipc_per_min"))
            add("background_state_ipc_per_min", ipc_rate, None, targets["background_display_updates_ideal"], note + " stage-1 target is qualitative", evidence=evidence)
        elif sid == "P05":
            rates = [_number(r) for r in (result.get("daemon_absent_probes_per_min"), obs.get("background_discovery_probes_per_min"), obs.get("foreground_shared_tauri_ipc_per_min"))]
            max_rate = max(rates) if all(r is not None for r in rates) else None
            bg_fraction = _number((obs.get("background") or {}).get("window_hidden_fraction")) or 0
            verified = status == "measured" and bg_fraction >= 0.8
            if metadata.get("platform") == "Windows":
                verified = (verified and obs.get("daemon_absence_verified") is True
                            and obs.get("app_ready") is True
                            and (_number((obs.get("foreground") or {}).get("window_visible_fraction")) or 0) >= 0.8)
            elif metadata.get("platform") == "Darwin":
                verified = verified and (obs.get("hide") or {}).get("native_hidden_confirmed") is True
            evidence = "measured" if verified else "partial"
            add("max_daemon_absent_probe_or_ipc_rate_per_min", max_rate, targets["daemon_absent_probes_per_min_max_stage1"], 0, "all three counters and verified hidden phase required", evidence=evidence)
            add("unexpected_managed_processes", result.get("unexpected_managed_processes"), 0, 0, evidence=evidence)
        elif sid == "P06":
            phase = obs.get("background") or {}
            evidence = "measured" if status == "measured" and (_number(phase.get("window_hidden_fraction")) or 0) >= 0.8 else "partial"
            add("unexpected_managed_processes", result.get("unexpected_managed_processes"), 0, 0, evidence=evidence)
            add("background_state_ipc_per_min", phase.get("state_ipc_per_min"), None, targets["background_display_updates_ideal"], "ideal-only target", evidence=evidence)
        elif sid == "P07":
            add("terminal_idle_reads_per_sec", obs.get("terminal_idle_reads_per_sec"), targets["terminal_idle_reads_per_sec_max_stage1"])
        else:
            # Until a scenario has an explicit evidence contract, a bare
            # "measured" label must not satisfy a required release gate.
            add("scenario_evidence", None, note="no validated metric contract for this scenario")
    return checks


def strict_evidence(payload: dict[str, Any], manifest: dict[str, Any], required: Optional[list[str]] = None) -> dict[str, Any]:
    metadata = payload.get("metadata") or {}
    platform = metadata.get("platform")
    if required is None:
        required = ([s["id"] for s in manifest["scenarios"] if s["auto_macos"]] if platform == "Darwin"
                    else ["P01", "P02", "P03", "P05"] if platform == "Windows" else [])
    known = {s["id"] for s in manifest["scenarios"]}
    if set(required) - known:
        raise ValueError("unknown required scenarios: " + ", ".join(sorted(set(required) - known)))
    by_scope: dict[str, list[dict[str, Any]]] = {}
    for check in evaluate_gates(payload, manifest):
        by_scope.setdefault(check["scope"], []).append(check)
    rows = []
    identity = metadata.get("build_identity") or {}
    hashes = identity.get("binary_sha256") or {}
    expected_names = {"agentlink-desktop", "agentlink", "agentlink-mcp"} if platform == "Darwin" else {"agentlink-desktop.exe", "agentlink.exe", "agentlink-mcp.exe"}
    exact = identity.get("status") == "verified" and set(hashes) == expected_names and all(isinstance(h, str) and len(h) == 64 and all(c in "0123456789abcdef" for c in h) for h in hashes.values())
    if platform == "Darwin":
        exact = exact and metadata.get("codesign_valid") is True
    if platform == "Windows":
        receipt_sha = identity.get("receipt_sha256")
        exact = (exact
                 and identity.get("verified_before_run") is True
                 and identity.get("verified_after_run") is True
                 and isinstance(receipt_sha, str) and len(receipt_sha) == 64
                 and all(c in "0123456789abcdef" for c in receipt_sha))
    rows.append({"scope": "build_identity", "status": "PASS" if exact else "INCONCLUSIVE"})
    for scope in (["artifacts"] if platform == "Darwin" else []) + required:
        checks = by_scope.get(scope, [])
        statuses = {c["status"] for c in checks}
        status = ("FAIL" if "FAIL" in statuses else "NOT_EXECUTED" if not checks or "NOT_EXECUTED" in statuses
                  else "INCONCLUSIVE" if "INCONCLUSIVE" in statuses else "PASS")
        rows.append({"scope": scope, "status": status})
    # No required platform scope is itself an incomplete release evaluation.
    overall = ("FAIL" if any(r["status"] == "FAIL" for r in rows) else
               "INCONCLUSIVE" if not required or any(r["status"] != "PASS" for r in rows) else "PASS")
    return {"status": overall, "required_scenarios": required, "scopes": rows}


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
        state = item["status"]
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
    parser.add_argument("--require-scenarios", help="comma-separated scenario IDs required for a strict gate (default platform's baseline set)")
    args = parser.parse_args()
    if len(args.paths) > 2:
        parser.error("expected 1 or 2 result paths")

    manifest = load_manifest(args.manifest)
    first = load_payload(args.paths[0])
    required = [s.strip() for s in args.require_scenarios.split(",") if s.strip()] if args.require_scenarios else None
    if len(args.paths) == 1:
        strict = strict_evidence(first, manifest, required)
        gates = evaluate_gates(first, manifest)
        summary = {
            "passed": sum(1 for g in gates if g["passed"] is True),
            "failed": sum(1 for g in gates if g["passed"] is False),
            "ungraded": sum(1 for g in gates if g["passed"] is None),
            "ideal_met": sum(1 for g in gates if g["ideal_met"] is True),
        }
        report = {"platform": (first.get("metadata") or {}).get("platform"), "summary": summary, "gates": gates, "strict_evidence": strict}
        print(json.dumps(report, ensure_ascii=False, indent=2))
        failed = summary["failed"]
        out = args.json_out
    else:
        second = load_payload(args.paths[1])
        strict = strict_evidence(second, manifest, required)
        report = compare_payloads(first, second, manifest)
        report["strict_evidence"] = strict
        print_comparison(report)
        print("Strict evidence:", json.dumps(strict, ensure_ascii=False))
        failed = report["summary"]["candidate_failed"]
        regressions = len(report["summary"]["regressions"])
        out = args.json_out
        if args.fail_on_regression and (regressions or not report["compatible_platform"]):
            return 1

    if out:
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"wrote {out}")
    if args.fail_on_target_miss and (failed or strict["status"] != "PASS"):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
