#!/usr/bin/env python3
"""Stage this worktree's CLI/MCP once; gate installed and updater payloads, not just separate CLI downloads."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import struct
import sys
import tarfile
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
DESKTOP = ROOT / "apps" / "desktop"
CANONICAL = ("agentlink", "agentlink-mcp")
# Canonical new macOS package; the updater replaces the running bundle in place.
APP_BUNDLE = "AgentLink.app"
LEGACY_DESKTOP_EXE = "devbridge-desktop"
# Tauri packages four ordinary files. Old scripts and shortcuts retain exact
# aliases; do not build a second binary or retain an unverified stale copy.
ALIASES = {"devbridge": "agentlink", "devbridge-mcp": "agentlink-mcp"}
NAMES = (*CANONICAL, *ALIASES)
SKILL_PATH = Path("skills/agentlink/SKILL.md")
SKILL_SOURCE = DESKTOP / "resources" / SKILL_PATH


def check_version(name, output, version):
    # Versions follow the invoked public name. The old MCP clap string was
    # devbridge-cli; retain it for historical launch scripts.
    expected = {"devbridge":"devbridge","devbridge-mcp":"devbridge-cli",
                "agentlink":"agentlink","agentlink-mcp":"agentlink-mcp"}.get(name)
    if expected is None:
        raise ValueError("unknown bundled binary")
    if output.strip() != f"{expected} {version}":
        raise ValueError(f"{name}: expected {expected} {version}, found {output.strip()!r}")


def check_pair(directory, version, names=NAMES):
    suffix = ".exe" if os.name == "nt" else ""
    for name in names:
        binary = directory / (name + suffix)
        if binary.is_symlink() or not binary.is_file():
            raise ValueError(f"expected regular binary: {binary}")
        result = subprocess.run([str(binary), "--version"], capture_output=True, check=True,
                                timeout=15, text=True, encoding="utf-8")
        check_version(name, result.stdout, version)


def check_arch(binary, triple):
    if triple.endswith("-apple-darwin"):
        arch = "arm64" if triple.startswith("aarch64-") else "x86_64"
        subprocess.run(["/usr/bin/lipo", str(binary), "-verify_arch", arch], check=True)
        return
    with binary.open("rb") as f:
        if f.read(2) != b"MZ":
            raise ValueError(f"not PE: {binary}")
        f.seek(0x3C)
        ptr = f.read(4)
        if len(ptr) != 4:
            raise ValueError(f"truncated PE header: {binary}")
        f.seek(struct.unpack("<I", ptr)[0])
        if f.read(6) != b"PE\0\0\x64\x86":  # IMAGE_FILE_MACHINE_AMD64
            raise ValueError(f"not a Windows x64 PE: {binary}")


def stage():
    # No PATH lookup for CLI/MCP or cross-worktree target overrides. Locked Cargo
    # just built both bins; validate versions before staging either one.
    target = Path(subprocess.check_output(
        [sys.executable, str(ROOT / "scripts/worktree-build.py"), "target"],
        text=True, encoding="utf-8", env=dict(os.environ, PYTHONIOENCODING="utf-8")).strip())
    release = target / "release"
    version = json.loads((DESKTOP / "tauri.conf.json").read_text(encoding="utf-8"))["version"]
    compiler = subprocess.check_output(["rustc", "-vV"], text=True, encoding="utf-8")
    triple = next(line[6:] for line in compiler.splitlines() if line.startswith("host: "))
    if triple not in ("aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc"):
        raise ValueError(f"unsupported native desktop target: {triple}")
    staged = DESKTOP / "sidecars"
    if staged.resolve() != staged:
        raise ValueError("refusing linked sidecar directory")
    suffix = ".exe" if os.name == "nt" else ""
    for name in CANONICAL:
        check_arch(release / (name + suffix), triple)
    check_pair(release, version, CANONICAL)
    staged.mkdir(exist_ok=True)
    for name in NAMES:
        src = release / (ALIASES.get(name, name) + suffix)
        dest = staged / f"{name}-{triple}{suffix}"
        # Never truncate a previous build's executable or follow a name planted
        # at the destination. A failed stage aborts the calling packaging step.
        with tempfile.NamedTemporaryFile(dir=staged, delete=False) as f:
            tmp = Path(f.name)
        try:
            shutil.copy2(src, tmp)
            if sha_file(src) != sha_file(tmp):
                raise ValueError("staged tool differs from checked Cargo executable")
            os.replace(tmp, dest)
        finally:
            tmp.unlink(missing_ok=True)
    print(f"Bundling {', '.join(NAMES)} {version} for {triple}")


def sha(stream):
    digest = hashlib.sha256()
    for part in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(part)
    return digest.digest()


def sha_file(path):
    with path.open("rb") as fp:
        return sha(fp)


def check_skill(directory, mac=None):
    if mac is None:
        mac = sys.platform == "darwin"
    root = directory.parent / "Resources" if mac else directory
    item = root / SKILL_PATH
    if any(p.is_symlink() for p in [root, root / "skills", item.parent, item]):
        raise ValueError("linked bundled skill payload")
    if not item.is_file() or item.read_bytes() != SKILL_SOURCE.read_bytes():
        raise ValueError("missing or mismatched bundled AgentLink skill")
    return item


def verify_archive(archive, app_binaries):
    paths = {APP_BUNDLE + "/Contents/MacOS/" + name: app_binaries / name for name in NAMES}
    skill = check_skill(app_binaries, mac=True)
    skill_key = APP_BUNDLE + "/Contents/Resources/" + SKILL_PATH.as_posix()
    paths[skill_key] = skill
    seen = set()
    with tarfile.open(archive, "r|gz") as tf:
        for item in tf:
            key = item.name.removeprefix("./")
            if key.split("/", 1)[0] != APP_BUNDLE:
                raise ValueError("noncanonical updater bundle root")
            if key not in paths:
                continue
            if key in seen or not item.isfile() or (key != skill_key and not (item.mode & stat.S_IXUSR)):
                raise ValueError(f"invalid or duplicate updater binary: {key}")
            name = paths[key]
            with name.open("rb") as installed:
                if sha(tf.extractfile(item)) != sha(installed):
                    raise ValueError(f"updater has different {name}")
            seen.add(key)
    if seen != paths.keys():
        raise ValueError("updater does not contain canonical tools, compatibility aliases and skill")


def check_mac_desktop_core(directory):
    # The packaged desktop's headless shared-core entry point uses HOME to locate
    # its socket/database on macOS. Select an empty, private, short AF_UNIX path.
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="db-tools-") as tmp:
        ipc = Path(tmp) / ".agentlink-ipc"
        sock = ipc / "core.sock"
        env = dict(os.environ, HOME=tmp, CFFIXED_USER_HOME=tmp)
        env.pop("AGENTLINK_TEST_IDENTITY", None)
        daemon = subprocess.Popen([str(directory / LEGACY_DESKTOP_EXE), "--shared-core-daemon"],
                                  env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 8
            while not sock.is_socket() and daemon.poll() is None and time.monotonic() < deadline:
                time.sleep(.05)
            if not sock.is_socket():
                raise ValueError("isolated desktop core did not open its private socket")
            query = subprocess.run([str(directory / "agentlink"), "--json", "session", "list",
                                    "--socket", str(sock)], env=env, capture_output=True,
                                   timeout=8, check=True, text=True, encoding="utf-8")
            result = json.loads(query.stdout)
            if result.get("ok") is not True or result.get("data") not in ([], {"sessions": []}):
                raise ValueError("expected an empty list from the isolated desktop core")
        finally:
            daemon.terminate()
            try:
                daemon.wait(timeout=3)
            except subprocess.TimeoutExpired:
                daemon.kill()
                daemon.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="operation", required=True)
    sub.add_parser("stage")
    installed = sub.add_parser("installed")
    installed.add_argument("directory", type=Path)
    archive = sub.add_parser("archive")
    archive.add_argument("archive", type=Path)
    archive.add_argument("directory", type=Path)
    args = parser.parse_args()
    if args.operation == "stage":
        stage()
    elif args.operation == "archive":
        verify_archive(args.archive, args.directory)
    else:
        directory = args.directory.resolve(strict=True)
        check_pair(directory, json.loads((DESKTOP / "tauri.conf.json").read_text(encoding="utf-8"))["version"])
        check_skill(directory)
        # Only a local in/out pipe and an explicitly absent daemon socket.
        suffix = ".exe" if os.name == "nt" else ""
        for name in ("agentlink-mcp", "devbridge-mcp"):
            subprocess.run([sys.executable, str(ROOT / "scripts/verify-mcp-stdio.py"),
                            str(directory / (name + suffix))], check=True)
        for name in ("agentlink", "devbridge"):
            subprocess.run([str(directory / (name + suffix)), "session", "list", "--help"],
                           check=True, stdout=subprocess.DEVNULL, timeout=15)
        if sys.platform == "darwin":
            check_mac_desktop_core(directory)


if __name__ == "__main__":
    main()
