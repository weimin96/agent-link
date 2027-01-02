#!/usr/bin/env python3
"""Print the Windows build receipt verification JSON for an executable directory."""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT / "scripts" / "perf") not in sys.path:
    sys.path.insert(0, str(ROOT / "scripts" / "perf"))
import common  # noqa: E402


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, required=True, help="source checkout to verify against")
    parser.add_argument("--directory", type=Path, required=True,
                        help="directory containing the three canonical Windows executables and build-receipt.json")
    args = parser.parse_args()
    result = common.verify_windows_build_receipt(args.repo.resolve(), args.directory.resolve())
    print(json.dumps(result, ensure_ascii=True, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
