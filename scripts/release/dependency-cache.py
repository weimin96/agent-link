#!/usr/bin/env python3
"""Stable compiler-object cache namespace for locked external dependencies.

A release version bump changes the workspace package versions in Cargo.lock
but does not invalidate third-party compiler objects. sccache itself verifies
the compiler, source, compiler args, target and other dependency inputs.
"""
import argparse
import hashlib
import json
from pathlib import Path
import tomllib


def dependency_fingerprint(lock: Path) -> str:
    with lock.open("rb") as file:
        packages = tomllib.load(file)["package"]
    external = sorted(
        (package for package in packages if "source" in package),
        key=lambda package: (package["name"], package["version"], package["source"]),
    )
    if not external:
        raise ValueError("Cargo.lock contains no external packages")
    encoded = json.dumps(external, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(encoded).hexdigest()


def release_profile_fingerprint(manifest: Path) -> str:
    """Include compiler-profile inputs, not workspace release version or notes."""
    with manifest.open("rb") as file:
        profile = tomllib.load(file)["profile"]["release"]
    encoded = json.dumps(profile, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(encoded).hexdigest()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("path", type=Path)
    parser.add_argument("--profile", action="store_true")
    args = parser.parse_args()
    print(release_profile_fingerprint(args.path) if args.profile else dependency_fingerprint(args.path))
