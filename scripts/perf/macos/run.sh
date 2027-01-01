#!/usr/bin/env bash
# macOS entry point for the AgentLink performance scenario runner.
set -euo pipefail
cd "$(dirname "$0")/../../.."
exec python3 scripts/perf/scenarios/run.py "$@"
