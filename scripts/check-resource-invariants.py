#!/usr/bin/env python3
"""Fast local resource invariants and async I/O checks.

Run after installing the normal Rust and frontend development dependencies.
The regular CI workspace and frontend tests already run these same cases.
No package builds, real external services, or hardware are required.
"""
import argparse
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true", help="Require cached Cargo dependencies")
    options = parser.parse_args()
    cargo = ["cargo", "test", "--locked"] + (["--offline"] if options.offline else [])
    commands = [
        cargo + ["-p", "agentlink-files", "--test", "resource_properties"],
        *[
            cargo + ["-p", "agentlink-application", "--lib", name]
            for name in (
                "resource_lifecycle::properties",
                "transfer_control",
                "host_files::lifecycle_tests",
                "file_io::tests",
            )
        ],
        [
            "pnpm", "--dir", "frontend", "exec", "vitest", "run",
            "src/features/desktop/receivingStatus.property.test.ts",
            "src/features/desktop/snapshotOrder.property.test.ts",
            "src/features/tasks/transferRate.property.test.ts",
            "src/lib/bridge.property.test.ts",
        ],
    ]
    for command in commands:
        print("+", " ".join(command), flush=True)
        subprocess.run(command, cwd=ROOT, check=True)


if __name__ == "__main__":
    main()
