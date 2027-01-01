#!/usr/bin/env python3
"""Prepare signed Tauri v2 artifacts.

No network publishing, no private key persistence, no unverified internal release.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[2]
PLATFORMS = {"darwin-aarch64", "darwin-x86_64", "windows-x86_64"}
VERSION = re.compile(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?")
MAX_BYTES = 128 * 1024 * 1024
# Exact historical standalone release layouts are readable for compatibility.
# New releases contain the desktop updater (which bundles the tools) only.
LEGACY_CLI = {"darwin-aarch64": ["devbridge-cli.zip"],
              "darwin-x86_64": ["devbridge-cli.zip"],
              "windows-x86_64": ["devbridge.exe", "devbridge-mcp.exe"]}
DESKTOP_ARTIFACT = {"darwin-aarch64": "DevBridge.app.tar.gz",
                    "darwin-x86_64": "DevBridge.app.tar.gz",
                    "windows-x86_64": "DevBridge-setup.exe"}


def validate_artifact_layout(platform, artifact, signature, cli):
    if (platform not in PLATFORMS or artifact != DESKTOP_ARTIFACT[platform]
            or signature != artifact + ".sig" or not isinstance(cli, list)
            or cli not in ([], LEGACY_CLI[platform])):
        raise ValueError("invalid or incomplete desktop/legacy CLI artifact layout")
    return bool(cli)


def valid_endpoint(value):
    url = urlsplit(value)
    if (url.scheme != "https" or not url.hostname or url.username or url.password
            or url.fragment or url.query or not url.path.endswith("/latest.json")):
        raise ValueError("update endpoint must be a static HTTPS /latest.json URL")
    return value


def windows_artifact_version(version, env=os.environ, host_os=os.name, head=None):
    """Narrow branch exception for protected, non-publishing Windows artifacts."""
    requested = env.get("DEVBRIDGE_WINDOWS_ARTIFACT_VERSION", "")
    if not requested:
        return False
    commit = env.get("DEVBRIDGE_WINDOWS_ARTIFACT_COMMIT", "")
    if (requested != version or host_os != "nt"
            or env.get("GITHUB_ACTIONS") != "true" or not env.get("RUNNER_TEMP")
            or env.get("GITHUB_EVENT_NAME") != "workflow_dispatch"
            or env.get("GITHUB_REF") != "refs/heads/main" or env.get("GITHUB_REF_TYPE") != "branch"
            or env.get("DEVBRIDGE_UPDATE_CHANNEL") != "internal-update"
            or env.get("DEVBRIDGE_LOCAL_INTERNAL_RELEASE") == "1"
            or not re.fullmatch(r"[0-9a-f]{40}", commit)):
        raise ValueError("Windows artifact-only build requires exact protected main dispatch and version")
    actual = head or subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True, encoding="utf-8").strip()
    if actual != commit:
        raise ValueError("Windows artifact-only build checkout differs from requested commit")
    return True


def validated_version():
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    desktop = json.loads((ROOT / "apps/desktop/tauri.conf.json").read_text(encoding="utf-8"))["version"]
    if not VERSION.fullmatch(version) or version != desktop:
        raise ValueError("workspace and Tauri versions must be matching SemVer")
    if windows_artifact_version(version):
        return version
    if os.environ.get("DEVBRIDGE_LOCAL_INTERNAL_RELEASE") == "1":
        if os.environ.get("DEVBRIDGE_LOCAL_RELEASE_VERSION") != version:
            raise ValueError("local release version must match embedded workspace and Tauri versions")
    elif os.environ.get("GITHUB_REF_NAME") != "v" + version:
        raise ValueError("release tag must match the embedded workspace and Tauri versions")
    return version


def build_settings(platform_signed, env=os.environ):
    endpoint = env.get("DEVBRIDGE_UPDATE_ENDPOINT", "").strip()
    key = env.get("DEVBRIDGE_UPDATE_PUBLIC_KEY", "").strip()
    private = env.get("TAURI_SIGNING_PRIVATE_KEY", "")
    if not any((endpoint, key, private)):
        return None
    if not all((endpoint, key, private)):
        raise ValueError("updater requires complete trust configuration")
    channel = env.get("DEVBRIDGE_UPDATE_CHANNEL", "").strip() or "signed-release"
    if channel not in ("signed-release", "internal-update") or (channel == "signed-release" and not platform_signed):
        raise ValueError("formal updater needs platform signature; internal-update requires explicit opt-in")
    if channel == "internal-update" and platform_signed:
        raise ValueError("do not mix internal and formal updater channels")
    protected_ci = env.get("GITHUB_ACTIONS") == "true" and bool(env.get("RUNNER_TEMP"))
    owner_local_internal = (
        env.get("DEVBRIDGE_LOCAL_INTERNAL_RELEASE") == "1" and channel == "internal-update"
        and not platform_signed and not protected_ci
    )
    if not protected_ci and not owner_local_internal:
        raise ValueError("updater build requires protected CI or explicit local internal release")
    valid_endpoint(endpoint)
    if not base64.b64decode(key, validate=True):
        raise ValueError("invalid Tauri updater public key")
    return endpoint, key


def prepare(config, platform_signed):
    settings = build_settings(platform_signed)
    if settings:
        validated_version()
        endpoint, key = settings
        config.setdefault("bundle", {})["createUpdaterArtifacts"] = True
        config.setdefault("plugins", {})["updater"] = {
            "pubkey": key, "endpoints": [endpoint]
        }
    return config


def digest(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError("expected regular release file")
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def safe_name(name):
    if (not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9._-]+", name)
            or name in (".", "..")):
        raise ValueError("invalid artifact name")
    return name


def check_signature_version(signature, version):
    # Cryptographic verification is performed in native devbridge update verify
    # before fragment creation and in every client before installing/downloading.
    lines = base64.b64decode(signature, validate=True).decode("utf-8").splitlines()
    if len(lines) != 4 or not lines[2].startswith("trusted comment: "):
        raise ValueError("invalid signed release comment")
    fields = [part.removeprefix("version:") for part in lines[2][17:].split("\t") if part.startswith("version:")]
    if fields != [version]:
        raise ValueError("signature does not bind the exact release version")


def fragment(out, platform, artifact, signature, cli, platform_signed):
    settings = build_settings(platform_signed)
    if not settings:
        return
    endpoint, key = settings
    version = validated_version()
    validate_artifact_layout(platform, artifact, signature, cli)
    files = {}
    for name in [artifact, signature, *cli, *(name + ".sig" for name in cli)]:
        name = safe_name(name)
        file = out / name
        files[name] = digest(file)
    if not (0 < (out / artifact).stat().st_size <= MAX_BYTES):
        raise ValueError("invalid updater artifact size")
    sig = (out / signature).read_text(encoding="utf-8").strip()
    check_signature_version(sig, version)
    for name in cli:
        check_signature_version((out / (name + ".sig")).read_text(encoding="utf-8").strip(), version)
    data = {"schema": 1, "channel": "signed-release" if platform_signed else "internal-update", "version": version,
            "platform": platform, "endpoint": endpoint,
            "key_sha256": hashlib.sha256(key.encode()).hexdigest(),
            "artifact": artifact, "signature": signature,
            "cli": cli, "files": files}
    (out / "update-fragment.json").write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    cfg = sub.add_parser("prepare")
    cfg.add_argument("--config", required=True)
    cfg.add_argument("--platform-signed", action="store_true")
    frag = sub.add_parser("fragment")
    frag.add_argument("--out", type=Path, required=True)
    frag.add_argument("--platform", required=True)
    frag.add_argument("--artifact", required=True)
    frag.add_argument("--signature", required=True)
    frag.add_argument("--cli", nargs="+", default=[], help="historical artifact import only; new releases omit standalone CLI")
    frag.add_argument("--platform-signed", action="store_true")
    args = parser.parse_args()
    if args.command == "prepare":
        print(json.dumps(prepare(json.loads(args.config), args.platform_signed)))
    elif args.command == "fragment":
        fragment(args.out, args.platform, args.artifact, args.signature, args.cli, args.platform_signed)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError) as exc:
        sys.exit(f"update feed: {exc}")
