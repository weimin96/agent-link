#!/usr/bin/env python3
"""Build a real locked macOS release AgentLink.app for performance baselines.

Reuses official sidecar staging, production identity checks and bundling config.
Without formal signing credentials it performs the same ad-hoc signing path as
scripts/release/macos.sh (never notarized, never touches /Applications).

For profile experiments use --target-dir (separate cache) and Cargo profile env
overrides via --cargo-env KEY=VALUE, e.g.:
  CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_STRIP=none
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "perf"))
import common  # noqa: E402


def run(argv: list[str], cwd: Path = ROOT, env: dict[str, str] | None = None) -> None:
    print("+", " ".join(argv), flush=True)
    subprocess.run([str(x) for x in argv], cwd=str(cwd), env=env, check=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, help="explicit Cargo target dir (default: worktree-build target)")
    parser.add_argument("--bins-only", action="store_true", help="build CLI bins and/or desktop executable without bundling")
    parser.add_argument("--desktop-only", action="store_true", help="with --bins-only also build desktop executable")
    parser.add_argument("--cargo-env", action="append", default=[], help="KEY=VALUE Cargo profile env override")
    parser.add_argument("--skip-stage", action="store_true", help="do not run bundled-tools stage")
    args = parser.parse_args()

    env = dict(os.environ)
    target_dir = args.target_dir.resolve() if args.target_dir else Path(subprocess.check_output(
        [sys.executable, str(ROOT / "scripts/worktree-build.py"), "target"], text=True, cwd=str(ROOT)
    ).strip()).resolve()
    target_dir.mkdir(parents=True, exist_ok=True)
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env["CARGO_BUILD_TARGET_DIR"] = str(target_dir)
    env["CARGO_BUILD_BUILD_DIR"] = str(target_dir)
    for item in args.cargo_env:
        if "=" not in item:
            raise SystemExit(f"--cargo-env expects KEY=VALUE: {item}")
        key, value = item.split("=", 1)
        env[key] = value

    before = common.git_info(ROOT)
    profile = common.build_profile(ROOT, env)
    run(["cargo", "build", "--release", "--locked", "-p", "agentlink-cli", "--bins"], env=env)
    if args.bins_only:
        if args.desktop_only:
            run(["cargo", "build", "--release", "--locked", "-p", "agentlink-desktop", "--bin", "agentlink-desktop"], env=env)
        for name in ("agentlink", "agentlink-mcp", "agentlink-desktop"):
            binary = target_dir / "release" / name
            if binary.is_file():
                print(f"{name}: {binary.stat().st_size / (1024*1024):.3f} MiB ({binary.stat().st_size} bytes)")
        return 0

    if not args.skip_stage:
        run([sys.executable, str(ROOT / "scripts/release/bundled-tools.py"), "stage"], env=env)
    env["VITE_AGENTLINK_BUNDLED_TOOLS"] = "1"
    run([sys.executable, str(ROOT / "scripts/verify-production-identity.py"), str(target_dir / "release" / "agentlink")], env=env)
    run([sys.executable, str(ROOT / "scripts/verify-mcp-stdio.py"), str(target_dir / "release" / "agentlink-mcp")], env=env)

    config = json.dumps({"bundle": {"active": True, "macOS": {"signingIdentity": "-"}, "createUpdaterArtifacts": False}})
    prepared = subprocess.check_output(
        [sys.executable, str(ROOT / "scripts/release/update-feed.py"), "prepare", "--config", config],
        text=True, cwd=str(ROOT), env=env,
    ).strip()
    tauri = ROOT / "frontend" / "node_modules" / ".bin" / "tauri"
    desktop_env = dict(env)
    for key in ("APPLE_API_KEY_PATH", "APPLE_API_KEY", "APPLE_API_ISSUER", "APPLE_ID", "APPLE_PASSWORD",
                "APPLE_SIGNING_IDENTITY", "AGENTLINK_UPDATE_ENDPOINT", "AGENTLINK_UPDATE_CHANNEL"):
        desktop_env.pop(key, None)
    run([str(tauri), "build", "--bundles", "app", "--config", "tauri.bundle-tools.conf.json",
         "--config", prepared, "--", "--locked"], cwd=ROOT / "apps" / "desktop", env=desktop_env)

    app = target_dir / "release" / "bundle" / "macos" / "AgentLink.app"
    for name, ident in (("agentlink", "dev.agentlink.cli"), ("agentlink-mcp", "dev.agentlink.mcp")):
        run(["codesign", "--force", "--sign", "-", "--identifier", ident, "--timestamp=none", str(app / "Contents" / "MacOS" / name)], env=env)
        run(["codesign", "--verify", "--strict", str(app / "Contents" / "MacOS" / name)], env=env)
    run(["codesign", "--force", "--sign", "-", "--preserve-metadata=identifier,entitlements,flags",
         "--timestamp=none", str(app)], env=env)
    run(["codesign", "--verify", "--deep", "--strict", str(app)], env=env)
    run([sys.executable, str(ROOT / "scripts/release/bundled-tools.py"), "installed", str(app / "Contents" / "MacOS")], env=env)
    receipt = common.write_build_receipt(ROOT, app, before, profile)
    print(f"Build receipt: {common.build_receipt_path(app)} (clean exact source={receipt['exact_clean_source']})")
    print(f"AgentLink.app built at {app}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
