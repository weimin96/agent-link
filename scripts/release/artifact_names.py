"""Stable distribution filenames, not internal native candidate names."""
import argparse
import re

VERSION = re.compile(r"(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}")
SLUG = {
    "darwin-aarch64": "macos-arm64",
    "darwin-x86_64": "macos-x64",
    "windows-x86_64": "windows-x64",
}


def versioned_names(version, platform):
    if not isinstance(version, str) or not VERSION.fullmatch(version) or platform not in SLUG:
        raise ValueError("exact stable version and supported native platform required")
    stem = "AgentLink-{}-{}".format(version, SLUG[platform])
    if platform.startswith("darwin-"):
        return stem + ".dmg", stem + ".app.tar.gz"
    exe = stem + "-setup.exe"
    return exe, exe


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("version")
    p.add_argument("platform", choices=SLUG)
    p.add_argument("kind", choices=("installer", "updater"))
    a = p.parse_args()
    print(versioned_names(a.version, a.platform)[a.kind == "updater"])
