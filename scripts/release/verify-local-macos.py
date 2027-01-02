#!/usr/bin/env python3
"""Verify real owner-local macOS package bytes, never an asserted signer label.

Requires a macOS ARM64 host. Does not import, export or modify any keychain key.
The caller explicitly pins the existing self-signed certificate fingerprint.
Neither this verifier nor the resulting receipt implies Apple notarization.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import stat
import subprocess as sp
import sys
import tarfile
import tempfile
from artifact_names import versioned_names

MAC = "darwin-aarch64"
WIN = "windows-x86_64"
LIMIT = 512 * 1024 * 1024
# New package name; stable executable and bundle ID keep in-place updates compatible.
APP = "AgentLink.app"
DESKTOP_EXE = "agentlink-desktop"
DESKTOP_ID = "dev.agentlink.desktop"
BINARIES = {"agentlink": "dev.agentlink.cli", "agentlink-mcp": "dev.agentlink.mcp"}
SKILL_SOURCE = Path(__file__).resolve().parents[2] / "apps/desktop/resources/skills/agentlink/SKILL.md"


def pin(value):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{40}", value):
        raise ValueError("exact existing local certificate SHA1 required")
    return value.upper()


def require(fingerprint, identifier=None):
    cert = pin(fingerprint)
    terms = f'certificate root = H"{cert}" and certificate leaf = H"{cert}"'
    return f'identifier "{identifier}" and {terms}' if identifier else terms


def regular(folder, name):
    if Path(name).name != name:
        raise ValueError("invalid native artifact basename")
    path = folder / name
    if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size <= LIMIT:
        raise ValueError("missing, linked or oversized native artifact")
    return path


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def run(argv, title, env=None):
    try:
        r = sp.run([str(x) for x in argv], stdout=sp.PIPE, stderr=sp.PIPE, check=False, timeout=90, env=env)
    except sp.TimeoutExpired as exc:
        raise ValueError(f"{title} timed out") from exc
    if r.returncode:
        # Do not print untrusted tool output (or environment variables).
        raise ValueError(f"{title} failed")
    return r.stdout + r.stderr


def exact_code(path, fingerprint, identifier=None, deep=False):
    if deep:
        # Check the entire sealed bundle first. Apply the explicit identity
        # requirement only to this executable; nested CLI/MCP has its own ID.
        run(["/usr/bin/codesign", "--verify", "--strict", "--deep", path], "sealed native application verification")
    run(["/usr/bin/codesign", "--verify", "--strict", "-R=" + require(fingerprint, identifier), path],
        "native exact root and leaf signature verification")
    if identifier:
        requirement = run(["/usr/bin/codesign", "-d", "-r-", path], "designated requirement inspection")
        if b'designated => identifier "' + identifier.encode() + b'"' not in requirement:
            raise ValueError("missing stable designated identifier")


def app_identity(app, fingerprint, version):
    if app.name != APP or app.is_symlink() or not app.is_dir():
        raise ValueError("invalid or noncanonical macOS application bundle")
    info = plistlib.loads(regular(app / "Contents", "Info.plist").read_bytes())
    if (info["CFBundleIdentifier"] != DESKTOP_ID
            or info["CFBundleShortVersionString"] != version
            or info["CFBundleExecutable"] != DESKTOP_EXE
            or info["CFBundleName"] != "AgentLink"
            or info["CFBundleDisplayName"] != "AgentLink"):
        raise ValueError("macOS package version or bundle identity mismatch")
    exact_code(app, fingerprint, DESKTOP_ID, deep=True)
    binary_dir = app / "Contents/MacOS"
    if {p.name for p in binary_dir.iterdir()} != {DESKTOP_EXE, *BINARIES}:
        raise ValueError("incorrect canonical macOS executable set")
    desktop = regular(binary_dir, DESKTOP_EXE)
    # The compile-time host pin must be present in the signed native payload.
    # This complements, not replaces, the real signature requirement check.
    if pin(fingerprint).encode() not in desktop.read_bytes():
        raise ValueError("signed application has no selected compile-time host certificate pin")
    for name, identifier in BINARIES.items():
        exact_code(regular(app / "Contents/MacOS", name), fingerprint, identifier)
    if regular(app / "Contents/Resources/skills/agentlink", "SKILL.md").read_bytes() != SKILL_SOURCE.read_bytes():
        raise ValueError("signed AgentLink skill differs from source")
    for name in (DESKTOP_EXE, *BINARIES):
        if run(["/usr/bin/lipo", "-archs", app / "Contents/MacOS" / name], "native ARM64 verification").strip() != b"arm64":
            raise ValueError("macOS package must contain exact ARM64 binaries")
    return tree_digest(app)


def tree_digest(app):
    rows = []
    total = 0
    for p in sorted(app.rglob("*")):
        name = p.relative_to(app).as_posix()
        if p.name == ".DS_Store" or p.name.startswith("._"):
            raise ValueError("unexpected macOS metadata inside application")
        st = p.lstat()
        if stat.S_ISLNK(st.st_mode):
            target = os.readlink(p)
            if Path(target).is_absolute() or not (p.parent / target).resolve().is_relative_to(app.resolve()):
                raise ValueError("linked resource escapes application bundle")
            rows.append([name, "link", target])
        elif stat.S_ISREG(st.st_mode):
            total += st.st_size
            if total > LIMIT:
                raise ValueError("application exceeds verification budget")
            rows.append([name, "file", bool(st.st_mode & 0o111), digest(p)])
        elif stat.S_ISDIR(st.st_mode):
            rows.append([name, "directory"])
        else:
            raise ValueError("unexpected special file inside application")
    return hashlib.sha256(json.dumps(rows, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()


def extract_app(archive, dest):
    with tarfile.open(archive, "r:gz") as t:
        members = t.getmembers()
        seen = set()
        total = 0
        for m in members:
            parts = Path(m.name).parts
            canonical = Path(m.name).as_posix()
            if (not parts or parts[0] != APP or ".." in parts or Path(m.name).is_absolute()
                    or m.name.rstrip("/") != canonical or canonical in seen):
                raise ValueError("invalid updater application archive member")
            seen.add(canonical)
            total += m.size
            if total > LIMIT or not (m.isdir() or m.isfile() or m.issym()):
                raise ValueError("invalid updater archive content")
        if not members:
            raise ValueError("empty updater archive")
        # Python 3.12+ data filter rejects link targets outside the extraction.
        t.extractall(dest, members, filter="data")
    return dest / APP


def verify_updater_pairs(cli, folder, platform_name, version, env):
    name = versioned_names(version, platform_name)[1]
    artifact = regular(folder, name)
    signature = regular(folder, name + ".sig")
    run([cli, "update", "verify", "--artifact", artifact, "--signature", signature,
         "--version", version], "pinned updater artifact verification", env=env)


def verify_package(folder, fingerprint, version, reference=None, windows=None):
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise ValueError("exact macOS package signature verification requires native macOS ARM64")
    fingerprint = pin(fingerprint)
    if not re.fullmatch(r"(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}", version):
        raise ValueError("stable release version required")
    folder = folder.resolve(strict=True)
    dmg_name, updater_name = versioned_names(version, MAC)
    updater = regular(folder, updater_name)
    dmg = regular(folder, dmg_name)
    with tempfile.TemporaryDirectory(prefix="agentlink-verify-mac-") as tmp:
        root = Path(tmp)
        app = extract_app(updater, root)
        tree = app_identity(app, fingerprint, version)
        if reference is not None and app_identity(reference.resolve(strict=True), fingerprint, version) != tree:
            raise ValueError("updater is not the final signed application")
        exact_code(dmg, fingerprint)
        run(["/usr/bin/hdiutil", "verify", dmg], "DMG integrity verification")
        mount = Path(tempfile.mkdtemp(prefix="agentlink-dmg-readonly-"))
        # No auto-open, no writable image. Verify exactly the app in this
        # owned image, never an application under /Applications.
        attached = False
        try:
            run(["/usr/bin/hdiutil", "attach", "-readonly", "-nobrowse", "-noautoopen",
                 "-mountpoint", mount, dmg], "read-only DMG verification mount")
            attached = True
            # Reject duplicate competing bundles and require the drag-install link.
            if ({p.name for p in mount.iterdir() if p.suffix == ".app"} != {APP}
                    or not (mount / "Applications").is_symlink()
                    or os.readlink(mount / "Applications") != "/Applications"):
                raise ValueError("DMG must contain only the canonical app and the Applications link")
            if app_identity(mount / APP, fingerprint, version) != tree:
                raise ValueError("DMG and updater are not byte-identical signed applications")
        finally:
            # Never recursively remove a mount point if hdiutil cannot detach.
            # The image was mounted read-only; an independent failure blocks
            # publishing and leaves this unique mount for manual cleanup.
            if attached:
                run(["/usr/bin/hdiutil", "detach", mount], "owned DMG verification unmount")
            mount.rmdir()
        # The independently inspected, exact signed bundled CLI has the
        # compiled-in updater public key. Verify both native packages with
        # that verifier; never accept just a .sig filename or a JSON claim.
        cli = app / "Contents/MacOS/agentlink"
        home = root / "verify-home"
        home.mkdir(mode=0o700)
        env = dict(os.environ, HOME=str(home), CFFIXED_USER_HOME=str(home))
        verify_updater_pairs(cli, folder, MAC, version, env)
        if windows is not None:
            verify_updater_pairs(cli, windows, WIN, version, env)
    return {"schema": 1, "channel": "internal-update", "certificate_sha1": fingerprint,
            "version": version, "app_tree_sha256": tree, "notarized": False,
            "sha256": {name: digest(regular(folder, name)) for name in (dmg_name, updater_name, updater_name + ".sig")}}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--package", type=Path, required=True)
    p.add_argument("--signer", required=True)
    p.add_argument("--version", required=True)
    p.add_argument("--reference", type=Path)
    p.add_argument("--windows", type=Path)
    p.add_argument("--write-proof", action="store_true")
    a = p.parse_args()
    proof = verify_package(a.package, a.signer, a.version, a.reference, a.windows)
    if a.write_proof:
        with (a.package / "macos-signer-proof.json").open("x", encoding="utf-8") as f:
            json.dump(proof, f, sort_keys=True, indent=2)
            f.write("\n")
    print("PASS exact owner-local root+leaf, host pin, signed app/DMG/updater and two canonical bundled tools; not notarized")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError) as e:
        sys.exit("macOS internal package gate: " + str(e))
