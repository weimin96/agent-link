"""Check all native client version declarations before signing."""
import json, re, sys, tomllib
from pathlib import Path
ROOT = Path(__file__).resolve().parents[2]
VERSION = re.compile(r"(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}")

def version_tuple(version):
    if not isinstance(version, str) or not VERSION.fullmatch(version):
        raise ValueError("release requires stable X.Y.Z")
    return tuple(map(int, version.split(".")))


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def versions(root=ROOT):
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    current = cargo["workspace"]["package"]["version"]
    version_tuple(current)
    if any(read_json(root / path)["version"] != current for path in
           ("apps/desktop/tauri.conf.json", "frontend/package.json")):
        raise ValueError("Cargo, Tauri and frontend versions differ")
    return current


if __name__ == "__main__":
    if len(sys.argv) != 2 or versions() != sys.argv[1]:
        sys.exit("requested version differs from the client source")
    print(versions())
