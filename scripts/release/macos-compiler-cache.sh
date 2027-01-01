#!/usr/bin/env bash
# Optimization only. A failed/unavailable cache never blocks a native build.
set -euo pipefail
export LC_ALL=C
mode="${1:-}"
[[ "$mode" = Enable || "$mode" = Report ]] || { echo 'Expected Enable or Report' >&2; exit 2; }
if [[ -z "${RUNNER_TEMP:-}" || "${SCCACHE_DIR:-}" != "$RUNNER_TEMP/agentlink-rustc-objects" ||
      ! -d "$SCCACHE_DIR" || -L "$SCCACHE_DIR" || "${SCCACHE_GHA_ENABLED:-}" != off ]]; then
  echo 'Compiler cache directory or disk-only configuration missing; cold build.'
  exit 0
fi
# Do not use a restored tree containing links or special files.
if ! unexpected="$(find "$SCCACHE_DIR" ! -type d ! -type f -print -quit)" || [[ -n "$unexpected" ]]; then
  echo 'Unexpected cache tree entry; skip compiler cache.'
  exit 0
fi
if [[ "$mode" = Enable ]]; then
  exe="${SCCACHE_PATH:-}"
  if [[ ! -x "$exe" ]]; then exe="$(command -v sccache || true)"; fi
  if [[ ! -f "$exe" || ! -x "$exe" || -z "${GITHUB_ENV:-}" || -z "${GITHUB_OUTPUT:-}" ]]; then
    echo 'Compiler cache executable or workflow environment missing; cold build.'
    exit 0
  fi
  exe="$(cd "$(dirname "$exe")" && pwd -P)/$(basename "$exe")"
  # Starting an existing server may fail; only enable after independent
  # stats requests confirm the pinned installed executable is healthy.
  "$exe" --start-server || true
  if ! "$exe" --zero-stats || ! stats="$("$exe" --show-stats)" ||
     ! grep -q '^Compile requests' <<<"$stats" ||
     ! grep -Fq "Local disk: \"$SCCACHE_DIR\"" <<<"$stats" ||
     ! grep -Eq '^Max cache size[[:space:]]+2 GiB[[:space:]]*$' <<<"$stats"; then
    echo 'Compiler cache server not confirmed; cold build.'
    exit 0
  fi
  printf 'RUSTC_WRAPPER=%s\nAGENTLINK_SCCACHE_EXE=%s\n' "$exe" "$exe" >> "$GITHUB_ENV"
  printf 'enabled=true\n' >> "$GITHUB_OUTPUT"
  echo 'Compiler-object cache enabled; final app and tools will still be built and verified.'
else
  exe="${AGENTLINK_SCCACHE_EXE:-}"
  if [[ ! -f "$exe" || ! -x "$exe" || -z "${GITHUB_OUTPUT:-}" ]]; then
    echo 'Compiler cache was not enabled; no cache to save.'
    exit 0
  fi
  if ! stats="$("$exe" --show-stats)" ||
     ! grep -Fq "Local disk: \"$SCCACHE_DIR\"" <<<"$stats" ||
     ! grep -Eq '^Max cache size[[:space:]]+2 GiB[[:space:]]*$' <<<"$stats"; then
    echo 'Compiler cache stats unavailable; skip save.'
    exit 0
  fi
  printf '%s\n' "$stats"
  requests="$(awk '/^Compile requests[[:space:]]+[0-9,]+[[:space:]]*$/ {gsub(/,/,"",$NF); print $NF; exit}' <<<"$stats")"
  if ! object="$(find "$SCCACHE_DIR" -type f -print -quit)" ||
     [[ ! "$requests" =~ ^[0-9]+$ || "$requests" = 0 || -z "$object" ]]; then
    echo 'No actual compiler requests and objects recorded; skip cache save.'
    exit 0
  fi
  printf 'populated=true\n' >> "$GITHUB_OUTPUT"
fi
