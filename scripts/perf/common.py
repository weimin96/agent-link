"""Shared schemas, artifact measurements and counter math for AgentLink perf runs.

Standard library only. All unmeasured fields stay None (JSON null); this module
never substitutes synthetic/example values for missing measurements.
"""
from __future__ import annotations

import gzip
import hashlib
from html.parser import HTMLParser
import os
import re
import tomllib
import json
import math
import platform
import statistics
import subprocess
import tarfile
import time
from pathlib import Path
from typing import Any, Callable, Iterable, Optional

MIB = 1024.0 * 1024.0

BASE_FIELDS = (
    "scenario",
    "status",
    "reason",
    "duration_seconds",
    "cpu_average",
    "core_cpu_average",
    "memory_private_mib",
    "memory_physical_footprint_mib",
    "memory_physical_footprint_peak_mib",
    "webkit_footprint_mib",
    "state_materializations",
    "ipc_requests",
    "database_reads",
    "daemon_absent_probes_per_min",
    "shared_tauri_ipc_per_min",
    "window_hidden_fraction",
    "unexpected_managed_processes",
)


def now_ms() -> int:
    return time.time_ns() // 1_000_000


def base_result(scenario_id: str, status: str = "not_executed", reason: Optional[str] = None) -> dict[str, Any]:
    out: dict[str, Any] = {key: None for key in BASE_FIELDS}
    out["scenario"] = scenario_id
    out["status"] = status
    out["reason"] = reason
    out["observations"] = {}
    return out


def run_capture(argv: list[str], timeout: float = 30.0, env: Optional[dict[str, str]] = None,
                cwd: Optional[Path] = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, capture_output=True, text=True, timeout=timeout, check=False, env=env, cwd=cwd)


def mean(values: Iterable[Optional[float]]) -> Optional[float]:
    vals = [float(v) for v in values if v is not None and math.isfinite(float(v))]
    return statistics.fmean(vals) if vals else None


def peak(values: Iterable[Optional[float]]) -> Optional[float]:
    vals = [float(v) for v in values if v is not None and math.isfinite(float(v))]
    return max(vals) if vals else None


def round_or_none(value: Optional[float], digits: int = 4) -> Optional[float]:
    return round(value, digits) if value is not None and math.isfinite(value) else None


def read_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    rows: list[dict[str, Any]] = []
    with path.open("rb") as handle:
        for raw in handle:
            try:
                value = json.loads(raw.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError):
                continue
            if isinstance(value, dict) and isinstance(value.get("ts_unix_ms"), int):
                rows.append(value)
    rows.sort(key=lambda item: item["ts_unix_ms"])
    return rows


def nearest_row(rows: list[dict[str, Any]], t_ms: float) -> Optional[dict[str, Any]]:
    if not rows:
        return None
    return min(rows, key=lambda row: abs(row["ts_unix_ms"] - t_ms))


def counter_delta(
    rows: list[dict[str, Any]],
    start_ms: float,
    end_ms: float,
    getter: Callable[[dict[str, Any]], Optional[float]],
) -> tuple[Optional[float], Optional[float]]:
    """Returns (delta, rate_per_minute) between rows bracketing the window."""
    before = [r for r in rows if r["ts_unix_ms"] <= start_ms and getter(r) is not None]
    after = [r for r in rows if r["ts_unix_ms"] <= end_ms and getter(r) is not None]
    s0 = max(before, key=lambda r: r["ts_unix_ms"]) if before else None
    s1 = max(after, key=lambda r: r["ts_unix_ms"]) if after else None
    if s0 is None:
        inside = [r for r in rows if start_ms <= r["ts_unix_ms"] <= end_ms and getter(r) is not None]
        s0 = min(inside, key=lambda r: r["ts_unix_ms"]) if inside else None
    if s0 is None or s1 is None or s1["ts_unix_ms"] <= s0["ts_unix_ms"]:
        return None, None
    v0, v1 = getter(s0), getter(s1)
    if v0 is None or v1 is None:
        return None, None
    span_s = (s1["ts_unix_ms"] - s0["ts_unix_ms"]) / 1000.0
    if span_s < 0.2:
        return None, None
    delta = v1 - v0
    return delta, delta * 60.0 / span_s


def sha256_file(path: Path) -> Optional[str]:
    if not path.is_file() or path.is_symlink():
        return None
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def wiui_build_input(repo: Path) -> Optional[dict[str, Any]]:
    # Published npm packages are pinned by pnpm.lock; additionally fingerprint
    # the installed package bytes instead of attributing the consumer Git HEAD.
    package = repo / "frontend/node_modules/@weimin96/wiui"
    if not package.is_dir():
        return None
    root = package.resolve()
    linked = not root.is_relative_to((repo / "frontend/node_modules").resolve())
    manifest = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True, check=False) if linked else None
    dirty = subprocess.run(["git", "-C", str(root), "status", "--porcelain"], capture_output=True, check=False) if linked else None
    paths = [root / "package.json", root / "styles.css"]
    for directory in (root / "dist", root / "styles"):
        paths.extend(p for p in directory.rglob("*") if p.is_file())
    inputs = {str(path.relative_to(root)): sha256_file(path) for path in sorted(set(paths))}
    return {"git_head": manifest.stdout.strip() if manifest is not None and manifest.returncode == 0 else None,
            "git_dirty": bool(dirty.stdout) if dirty is not None and dirty.returncode == 0 else None,
            "package_files_sha256": hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest(),
            "files_complete": bool(inputs) and all(inputs.values()) and (root / "dist/index.js").is_file()}


def git_info(repo: Path) -> dict[str, Any]:
    def git(*args: str) -> Optional[bytes]:
        proc = subprocess.run(["git", *args], cwd=repo, capture_output=True, check=False)
        return proc.stdout if proc.returncode == 0 else None
    head = git("rev-parse", "HEAD")
    tree = git("rev-parse", "HEAD^{tree}")
    status = git("status", "--porcelain=v1", "-z", "--untracked-files=all")
    diff = git("diff", "--binary", "HEAD", "--")
    return {
        "head": head.decode().strip() if head else None,
        "tree": tree.decode().strip() if tree else None,
        "dirty_files": len([entry for entry in status.split(b"\0") if entry]) if status is not None else None,
        "status_sha256": hashlib.sha256(status).hexdigest() if status is not None else None,
        "tracked_diff_sha256": hashlib.sha256(diff).hexdigest() if diff is not None else None,
        "locks_sha256": {name: sha256_file(repo / name) for name in ("Cargo.lock", "frontend/pnpm-lock.yaml", "Cargo.toml")},
        "wiui_build_input": wiui_build_input(repo),
    }


def build_profile(repo: Path, env: dict[str, str]) -> dict[str, Any]:
    profile = tomllib.loads((repo / "Cargo.toml").read_text(encoding="utf-8")).get("profile", {}).get("release", {})
    keys = ("OPT_LEVEL", "LTO", "CODEGEN_UNITS", "STRIP", "DEBUG", "INCREMENTAL", "PANIC")
    overrides = {key: env[f"CARGO_PROFILE_RELEASE_{key}"] for key in keys if f"CARGO_PROFILE_RELEASE_{key}" in env}
    return {
        "cargo_profile_release": profile,
        "profile_overrides": overrides,
        # Never include raw arbitrary command-line flags or environment secrets.
        "rustflags_sha256": hashlib.sha256(env.get("RUSTFLAGS", "").encode()).hexdigest(),
        "encoded_rustflags_sha256": hashlib.sha256(env.get("CARGO_ENCODED_RUSTFLAGS", "").encode()).hexdigest(),
        "rustc": run_capture(["rustc", "--version"], env=env).stdout.strip(),
        "cargo": run_capture(["cargo", "--version"], env=env).stdout.strip(),
    }


def app_binary_identity(app: Path) -> dict[str, Optional[str]]:
    return {name: sha256_file(app / "Contents" / "MacOS" / name)
            for name in ("agentlink-desktop", "agentlink", "agentlink-mcp")}


def frontend_dist_evidence(repo: Path) -> dict[str, Any]:
    dist = repo / "frontend" / "dist"
    index = dist / "index.html"
    if not index.is_file():
        return {}
    class ModuleEntries(HTMLParser):
        def __init__(self):
            super().__init__()
            self.entries: list[str] = []

        def handle_starttag(self, tag, attrs):
            fields = dict(attrs)
            src = fields.get("src")
            if tag == "script" and fields.get("type") == "module" and src and src.endswith(".js"):
                self.entries.append(src)

    parser = ModuleEntries()
    parser.feed(index.read_text(encoding="utf-8"))
    if len(parser.entries) != 1:
        return {}
    entry = (dist / parser.entries[0].lstrip("/")).resolve()
    if not entry.is_relative_to(dist.resolve()) or not entry.is_file():
        return {}
    files = {str(path.relative_to(dist)): sha256_file(path) for path in sorted(dist.rglob("*")) if path.is_file()}
    digest = hashlib.sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()
    return {"entry_js_vite_kb": round(entry.stat().st_size / 1000, 3),
            "entry_js_sha256": sha256_file(entry), "dist_sha256": digest}


def build_receipt_path(app: Path) -> Path:
    # Outside the signed bundle: writing the receipt must not alter its signature.
    return app.with_name(app.name + ".perf-build.json")


def write_build_receipt(repo: Path, app: Path, before: dict[str, Any], profile: dict[str, Any]) -> dict[str, Any]:
    after = git_info(repo)
    binaries = app_binary_identity(app)
    wiui = before.get("wiui_build_input")
    linked_clean = wiui is None or (wiui.get("files_complete") is True and wiui.get("git_dirty") is not True)
    exact = bool(before.get("head") and before.get("tree") and before == after and before.get("dirty_files") == 0
                 and all(before.get("locks_sha256", {}).values()) and all(binaries.values()) and linked_clean)
    result = {"schema_version": 1, "source": before, "source_after": after, "exact_clean_source": exact,
              "profile": profile, "app_path": str(app.resolve()), "binary_sha256": binaries,
              "frontend": frontend_dist_evidence(repo)}
    file = build_receipt_path(app)
    temp = file.with_suffix(file.suffix + ".tmp")
    temp.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    temp.replace(file)
    return result


def verify_build_receipt(repo: Path, app: Path) -> dict[str, Any]:
    actual = app_binary_identity(app)
    observed = git_info(repo)
    result: dict[str, Any] = {"status": "unverified", "app_path": str(app.resolve()), "binary_sha256": actual,
                              "checkout": observed}
    try:
        receipt = json.loads(build_receipt_path(app).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        result["reason"] = "no readable build receipt"
        return result
    if not isinstance(receipt, dict):
        result["reason"] = "invalid build receipt"
        return result
    result["receipt"] = receipt
    source = receipt.get("source")
    if (receipt.get("schema_version") == 1 and receipt.get("exact_clean_source") is True
        and source == receipt.get("source_after") == observed and observed.get("dirty_files") == 0
        and all(actual.values()) and actual == receipt.get("binary_sha256")):
        result["status"] = "verified"
    else:
        result["reason"] = "dirty or mismatched source, lockfiles, or executed binaries"
    return result


def host_info() -> dict[str, Any]:
    sysctl_model = run_capture(["sysctl", "-n", "machdep.cpu.brand_string"]).stdout.strip()
    return {
        "platform": platform.system(),
        "release": platform.release(),
        "arch": platform.machine(),
        "cpu_model": sysctl_model or None,
        "logical_cores": __import__("os").cpu_count(),
    }


WINDOWS_BINARIES = ("agentlink-desktop.exe", "agentlink.exe", "agentlink-mcp.exe")
WINDOWS_RECEIPT_SCHEMA = 2
WINDOWS_CANDIDATE_KINDS = ("raw-release-unsigned",)


def windows_binary_identity(directory: Path) -> dict[str, Optional[str]]:
    return {name: sha256_file(directory / name) for name in WINDOWS_BINARIES}


def windows_build_receipt_path(directory: Path) -> Path:
    # Kept beside the three executables so the receipt travels with the
    # exact bytes that were actually launched, never inside an installer.
    return directory / "build-receipt.json"


def _windows_msvc_evidence() -> dict[str, Any]:
    import shutil
    info: dict[str, Any] = {
        "vswhere_installation_paths": [],
        "vc_tools_versions": [],
        "windows_sdk_versions": [],
        "cl_on_path": shutil.which("cl.exe"),
    }
    if os.name != "nt":
        return info
    vswhere = (Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"))
               / "Microsoft Visual Studio" / "Installer" / "vswhere.exe")
    if vswhere.is_file():
        proc = run_capture(
            [str(vswhere), "-all", "-products", "*", "-property", "installationPath"], timeout=15)
        paths = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
        info["vswhere_installation_paths"] = paths
        tools: list[str] = []
        for base in paths:
            msvc = Path(base) / "VC" / "Tools" / "MSVC"
            if msvc.is_dir():
                tools.extend(sorted(p.name for p in msvc.iterdir() if p.is_dir()))
        info["vc_tools_versions"] = tools
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows Kits\Installed Roots") as key:
            kits_root, _ = winreg.QueryValueEx(key, "KitsRoot10")
        include = Path(kits_root) / "Include"
        if include.is_dir():
            info["windows_sdk_versions"] = sorted(
                p.name for p in include.iterdir() if p.is_dir() and p.name[:1].isdigit())
    except (ImportError, OSError):
        pass
    return info


def _windows_pnpm_version(env: dict[str, str], cwd: Path) -> Optional[str]:
    import shutil
    executable = shutil.which("pnpm", path=env.get("PATH"))
    if not executable:
        return None
    argv = [executable, "--version"]
    if os.name == "nt" and Path(executable).suffix.lower() in (".cmd", ".bat"):
        # CreateProcess cannot start a batch shim directly; run it through the
        # command interpreter with the resolved absolute script path.
        argv = [env.get("COMSPEC", "cmd.exe"), "/D", "/S", "/C", executable, "--version"]
    # Resolve packageManager from the frontend directory, where the local
    # pnpm shim may switch to a different pinned release than the global one.
    return run_capture(argv, env=env, cwd=cwd).stdout.strip() or None


def windows_build_profile(repo: Path, env: dict[str, str]) -> dict[str, Any]:
    """Rust/Node/pnpm/MSVC/SDK and Release profile provenance for Windows."""
    profile = build_profile(repo, env)
    verbose = run_capture(["rustc", "-vV"], env=env).stdout
    fields = dict(line.split(": ", 1) for line in verbose.splitlines() if ": " in line)
    profile.update({
        "rustc_verbose": verbose.strip() or None,
        "rust_target": fields.get("host"),
        "rust_release": fields.get("release"),
        "rust_commit_hash": fields.get("commit-hash"),
        "node": run_capture(["node", "--version"], env=env).stdout.strip() or None,
        "pnpm": _windows_pnpm_version(env, repo / "frontend"),
        "msvc": _windows_msvc_evidence(),
        # Never record arbitrary environment values or credentials.
        "build_env": {key: env[key] for key in (
            "RUSTUP_TOOLCHAIN", "CARGO_BUILD_TARGET", "VITE_AGENTLINK_BUNDLED_TOOLS") if key in env},
    })
    return profile


def write_windows_build_receipt(
    repo: Path,
    directory: Path,
    before: dict[str, Any],
    profile: dict[str, Any],
    *,
    candidate_kind: str = "raw-release-unsigned",
) -> dict[str, Any]:
    if candidate_kind not in WINDOWS_CANDIDATE_KINDS:
        raise ValueError(f"unsupported Windows candidate kind: {candidate_kind}")
    after = git_info(repo)
    binaries = windows_binary_identity(directory)
    wiui = before.get("wiui_build_input")
    linked_clean = wiui is None or (wiui.get("files_complete") is True and wiui.get("git_dirty") is not True)
    exact = bool(before.get("head") and before.get("tree") and before == after
                 and before.get("dirty_files") == 0
                 and all(before.get("locks_sha256", {}).values()) and all(binaries.values())
                 and linked_clean)
    result = {
        "schema_version": WINDOWS_RECEIPT_SCHEMA,
        "platform": "Windows",
        "candidate_kind": candidate_kind,
        "official_release": False,
        "signature_verified": False,
        "note": "Unsigned local raw Release executables built for performance verification; not an installer, online update artifact or official signed release.",
        "source": before,
        "source_after": after,
        "exact_clean_source": exact,
        "profile": profile,
        "executed_directory": str(directory.resolve()),
        "binary_sha256": binaries,
        "frontend": frontend_dist_evidence(repo),
    }
    file = windows_build_receipt_path(directory)
    temp = file.with_suffix(file.suffix + ".tmp")
    temp.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    temp.replace(file)
    return result


def verify_windows_build_receipt(repo: Path, directory: Path) -> dict[str, Any]:
    directory = directory.resolve()
    actual = windows_binary_identity(directory)
    observed = git_info(repo)
    current_frontend = frontend_dist_evidence(repo)
    result: dict[str, Any] = {
        "status": "unverified",
        "platform": "Windows",
        "executed_directory": str(directory),
        "binary_sha256": actual,
        "checkout": observed,
        "receipt_sha256": sha256_file(windows_build_receipt_path(directory)),
    }
    try:
        receipt = json.loads(windows_build_receipt_path(directory).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        result["reason"] = "no readable Windows build receipt"
        return result
    if not isinstance(receipt, dict):
        result["reason"] = "invalid Windows build receipt"
        return result
    result["receipt"] = receipt
    profile = receipt.get("profile")
    source = receipt.get("source")
    checks = {
        "schema": (receipt.get("schema_version") == WINDOWS_RECEIPT_SCHEMA
                   and receipt.get("platform") == "Windows"
                   and receipt.get("candidate_kind") in WINDOWS_CANDIDATE_KINDS
                   and receipt.get("official_release") is False
                   and receipt.get("signature_verified") is False),
        "exact_clean_source": receipt.get("exact_clean_source") is True,
        "source_stable": (isinstance(source, dict) and source == receipt.get("source_after") == observed
                          and observed.get("dirty_files") == 0),
        "locks_present": bool(observed.get("locks_sha256")) and all(observed["locks_sha256"].values()),
        "profile_recorded": (isinstance(profile, dict) and bool(profile.get("rustc"))
                             and bool(profile.get("cargo")) and bool(profile.get("rust_target"))
                             and bool(profile.get("node")) and bool(profile.get("pnpm"))
                             and isinstance(profile.get("cargo_profile_release"), dict)
                             and isinstance(profile.get("msvc"), dict)),
        "binaries_exact": bool(actual) and all(actual.values()) and actual == receipt.get("binary_sha256"),
        "executed_directory": receipt.get("executed_directory") == str(directory),
        "frontend_exact": bool(receipt.get("frontend")) and receipt.get("frontend") == current_frontend,
    }
    result["checks"] = checks
    if all(checks.values()):
        result["status"] = "verified"
    else:
        result["reason"] = "Windows build receipt checks failed: " + ", ".join(
            name for name, ok in checks.items() if not ok)
    return result


def official_style_updater_targz_bytes(app_path: Path, scratch_dir: Path) -> int:
    """Uses the exact archive command from scripts/release/macos.sh (unsigned payload)."""
    import os
    scratch_dir.mkdir(parents=True, exist_ok=True)
    out = scratch_dir / "updater-experiment.tar.gz"
    out.unlink(missing_ok=True)
    env = dict(os.environ, COPYFILE_DISABLE="1")
    proc = subprocess.run(
        ["/usr/bin/tar", "--no-mac-metadata", "-czf", str(out), "-C", str(app_path.parent), app_path.name],
        capture_output=True, text=True, timeout=120, check=False, env=env,
    )
    if proc.returncode != 0 or not out.is_file():
        return None
    size = out.stat().st_size
    out.unlink(missing_ok=True)
    return size


def app_bundle_file_bytes(app_path: Path) -> int:
    return sum(p.stat().st_size for p in app_path.rglob("*") if p.is_file() and not p.is_symlink())


def gzip_stream_files_bytes(app_path: Path) -> int:
    """Sum of per-file gzip(mtime=0, level=9) sizes, comparable across runs."""
    total = 0
    for path in sorted(p for p in app_path.rglob("*") if p.is_file() and not p.is_symlink()):
        total += len(gzip.compress(path.read_bytes(), compresslevel=9, mtime=0))
    return total


def measure_artifacts(repo: Path, app_path: Optional[Path], frontend_dir: Optional[Path] = None) -> dict[str, Any]:
    dist = frontend_dir or (repo / "frontend" / "dist")
    result: dict[str, Any] = {"app_path": str(app_path) if app_path else None}
    if app_path and app_path.is_dir():
        total_bytes = app_bundle_file_bytes(app_path)
        tar_bytes = official_style_updater_targz_bytes(app_path, repo / "target" / "perf-tmp")
        result.update({
            "app_file_total_mib": round(total_bytes / MIB, 3),
            "app_per_file_gzip9_mib": round(gzip_stream_files_bytes(app_path) / MIB, 3),
            "app_official_format_targz_mib": round(tar_bytes / MIB, 3) if tar_bytes is not None else None,
        })
        macos_dir = app_path / "Contents" / "MacOS"
        bins = {}
        for name in ("agentlink-desktop", "agentlink", "agentlink-mcp"):
            entry = macos_dir / name
            bins[name] = round(entry.stat().st_size / MIB, 3) if entry.is_file() else None
        result["app_binary_mib"] = bins
    html = dist / "index.html"
    if html.is_file():
        import re
        match = re.search(r'src="[^"]*/(assets/index-[^"]+\.js)"', html.read_text(encoding="utf-8"))
        css_match = re.search(r'href="[^"]*/(assets/index-[^"]+\.css)"', html.read_text(encoding="utf-8"))
        if match:
            entry = dist / match.group(1)
            data = entry.read_bytes()
            result.update({
                "entry_js_file": entry.name,
                "entry_js_bytes": len(data),
                "entry_js_kib": round(len(data) / 1024.0, 2),
                "entry_js_decimal_kb": round(len(data) / 1000.0, 2),
                "entry_js_gzip9_bytes": len(gzip.compress(data, compresslevel=9, mtime=0)),
                "entry_js_gzip9_decimal_kb": round(len(gzip.compress(data, compresslevel=9, mtime=0)) / 1000.0, 2),
            })
        if css_match:
            css_data = (dist / css_match.group(1)).read_bytes()
            result.update({
                "entry_css_decimal_kb": round(len(css_data) / 1000.0, 2),
                "entry_css_bytes": len(css_data),
            })
    return result


def ols_rate_per_min(rows: list[dict[str, Any]], start_ms: float, end_ms: float, getter: Callable[[dict[str, Any]], Optional[float]]) -> Optional[float]:
    """Least-squares slope (count per minute) of a counter over window samples."""
    pts = [(r["ts_unix_ms"] / 1000.0, getter(r)) for r in rows if start_ms <= r["ts_unix_ms"] <= end_ms and getter(r) is not None]
    if len(pts) < 3:
        return None
    n = len(pts)
    mx = sum(p[0] for p in pts) / n
    my = sum(p[1] for p in pts) / n
    var = sum((p[0] - mx) ** 2 for p in pts)
    if var < 1e-6:
        return None
    cov = sum((p[0] - mx) * (p[1] - my) for p in pts)
    return (cov / var) * 60.0


def event_interval_rate_per_min(rows: list[dict[str, Any]], start_ms: float, end_ms: float, getter: Callable[[dict[str, Any]], Optional[float]]) -> Optional[float]:
    """Mean rate from spacing BETWEEN observed counter transition timestamps.

    - Unchanged counter returns 0.0.
    - Fewer than two observed transition timestamps -> None (never extrapolates
      one event over a short window, nor treats sample width as event spacing).
    - N transition timestamps span N-1 inter-event gaps: rate = 60 * (N-1) / span.
    """
    pts = [(r["ts_unix_ms"] / 1000.0, getter(r)) for r in rows if start_ms <= r["ts_unix_ms"] <= end_ms and getter(r) is not None]
    if len(pts) < 2:
        return None
    if pts[-1][1] - pts[0][1] == 0:
        return 0.0
    event_times: list[float] = []
    for (t0, v0), (t1, v1) in zip(pts, pts[1:]):
        if v1 > v0:
            event_times.append((t0 + t1) / 2.0)
    if len(event_times) < 2:
        return None
    span_s = event_times[-1] - event_times[0]
    if span_s <= 0:
        return None
    return (len(event_times) - 1) * 60.0 / span_s


def counter_rate_per_min(rows: list[dict[str, Any]], start_ms: float, end_ms: float, getter: Callable[[dict[str, Any]], Optional[float]]) -> Optional[float]:
    """Robust periodic counter rate per minute over a phase window.

    - Unchanged counter -> exact 0.0.
    - >= 3 increments observed (>= 4 cycles/points at regular cadence) -> OLS
      slope over all samples in window (averages 1s sampling-grid quantization).
    - 1..2 increments -> spacing between transition midpoints, or window-average
      rate over >=10s span when only a single transition was observed; None only
      for very short windows.
    """
    pts = [(r["ts_unix_ms"] / 1000.0, float(getter(r))) for r in rows if start_ms <= r["ts_unix_ms"] <= end_ms and getter(r) is not None]
    if len(pts) < 3:
        return None
    dv = pts[-1][1] - pts[0][1]
    if dv == 0:
        return 0.0
    if dv >= 3:
        n = len(pts)
        mx = sum(p[0] for p in pts) / n
        my = sum(p[1] for p in pts) / n
        var = sum((p[0] - mx) ** 2 for p in pts)
        if var > 1e-6:
            cov = sum((p[0] - mx) * (p[1] - my) for p in pts)
            return (cov / var) * 60.0
    event_times = [(t0 + t1) / 2.0 for (t0, v0), (t1, v1) in zip(pts, pts[1:]) if v1 > v0]
    if len(event_times) < 2:
        span_s = pts[-1][0] - pts[0][0]
        return dv * 60.0 / span_s if span_s >= 10.0 else None
    span_s = event_times[-1] - event_times[0]
    return (len(event_times) - 1) * 60.0 / span_s if span_s > 0 else None


def probe_rate_from_interval_sums(rows: list[dict[str, Any]], start_ms: float, end_ms: float) -> Optional[float]:
    """Exact mean probe rate (per minute) from native inter-probe interval sums.

    Native sums only complete intervals between consecutive discovery probes, so
    window boundaries only include whole intervals and 1s file cadence adds zero
    timestamp quantization to the mean.
    """
    def desk(row, key):
        return (row.get("desktop") or {}).get(key)
    p_delta, _ = counter_delta(rows, start_ms, end_ms, lambda r: desk(r, "shared_discovery_probes"))
    sum_ms, _ = counter_delta(rows, start_ms, end_ms, lambda r: desk(r, "shared_probe_interval_sum_ms"))
    cnt, _ = counter_delta(rows, start_ms, end_ms, lambda r: desk(r, "shared_probe_interval_count"))
    if p_delta == 0 and (cnt is None or cnt == 0):
        return 0.0
    if sum_ms is None or cnt is None or cnt <= 0:
        return None
    mean_ms = sum_ms / cnt
    return 60000.0 / mean_ms if mean_ms > 0 else None


def build_frontend_and_parse(repo: Path, skip: bool = False) -> dict[str, Any]:
    import re
    if skip:
        return {"frontend_build_executed": False}
    proc = subprocess.run(
        ["pnpm", "--dir", str(repo / "frontend"), "build"],
        cwd=str(repo), capture_output=True, text=True, timeout=180, check=False,
    )
    text = (proc.stdout or "") + "\n" + (proc.stderr or "")
    info: dict[str, Any] = {
        "frontend_build_executed": True,
        "frontend_build_exit_code": proc.returncode,
        "frontend_build_log_tail": text.strip().splitlines()[-5:] if text.strip() else [],
    }
    for line in text.splitlines():
        clean = line.strip()
        m_js = re.search(r"dist/assets/(index-[^\s]+\.js)\s+([0-9.]+)\s+kB\s+│\s+gzip:\s+([0-9.]+)\s+kB", clean)
        m_css = re.search(r"dist/assets/(index-[^\s]+\.css)\s+([0-9.]+)\s+kB\s+│\s+gzip:\s+([0-9.]+)\s+kB", clean)
        if m_js:
            info.update({
                "entry_js_vite_file": m_js.group(1),
                "entry_js_vite_kb": float(m_js.group(2)),
                "entry_js_vite_gzip_kb": float(m_js.group(3)),
            })
        if m_css:
            info["entry_css_vite_kb"] = float(m_css.group(2))
    return info


def write_results(out_dir: Path, results: list[dict[str, Any]], metadata: dict[str, Any]) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    payload = {
        "schema_version": 1,
        "generated_at_unix_ms": now_ms(),
        "metadata": metadata,
        "results": results,
    }
    target = out_dir / "results.json"
    target.write_text(json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=False) + "\n", encoding="utf-8")
    return target
