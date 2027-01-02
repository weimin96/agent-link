#!/usr/bin/env bash
# Build a native, ad-hoc candidate; a reviewed owner later seals the exact app.
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ "$(uname -s)" = Darwin && "$(uname -m)" = arm64 ]]
[[ "${GITHUB_ACTIONS:-}" = true && "${RUNNER_ENVIRONMENT:-}" = github-hosted && "${GITHUB_EVENT_NAME:-}" = workflow_dispatch && "${GITHUB_REF:-}" = refs/heads/main && "${GITHUB_REPOSITORY:-}" = weimin96/agent-link ]]
[[ "$GITHUB_SHA" = "$AGENTLINK_MACOS_ARTIFACT_COMMIT" && "$(git rev-parse HEAD)" = "$GITHUB_SHA" ]]
[[ "$AGENTLINK_LOCAL_HOST_CERT_SHA1" =~ ^[0-9A-F]{40}$ ]]
[[ -z "${TAURI_SIGNING_PRIVATE_KEY:-}" && -z "${TAURI_SIGNING_PRIVATE_KEY_PATH:-}" && -z "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}" ]]
unset APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID APPLE_SIGNING_IDENTITY APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_API_KEY APPLE_API_KEY_PATH APPLE_API_ISSUER
python3 scripts/release/version.py "$AGENTLINK_MACOS_ARTIFACT_VERSION"
config="$(python3 - <<'PY'
import base64,json,os
key=os.environ["AGENTLINK_UPDATE_PUBLIC_KEY"].strip()
assert base64.b64decode(key,validate=True)
endpoint=os.environ["AGENTLINK_UPDATE_ENDPOINT"]
assert endpoint.startswith("https://") and endpoint.endswith("/updates/latest.json")
print(json.dumps({"bundle":{"active":True,"createUpdaterArtifacts":False,"macOS":{"signingIdentity":"-"}},
                  "plugins":{"updater":{"pubkey":key,"endpoints":[endpoint]}}}))
PY
)"
export CARGO_TARGET_DIR="$(python3 scripts/worktree-build.py target)"
export CARGO_BUILD_TARGET_DIR="$CARGO_TARGET_DIR" CARGO_BUILD_BUILD_DIR="$CARGO_TARGET_DIR"
root="$PWD"
target="$CARGO_TARGET_DIR/release"
tauri="$root/frontend/node_modules/.bin/tauri"
[[ -x "$tauri" ]]
mkdir "$root/release-output"
phase_start=$SECONDS
cargo build --release --locked -p agentlink-cli --bins
python3 scripts/release/bundled-tools.py stage
printf 'AgentLink build timing: sidecar freshness + staging = %ss\n' "$((SECONDS-phase_start))"
phase_start=$SECONDS
export VITE_AGENTLINK_BUNDLED_TOOLS=1
python3 scripts/verify-production-identity.py "$target/agentlink"
python3 scripts/verify-mcp-stdio.py "$target/agentlink-mcp"
printf 'AgentLink build timing: bundled tool verification = %ss\n' "$((SECONDS-phase_start))"
phase_start=$SECONDS
(cd apps/desktop && "$tauri" build --bundles app --config tauri.bundle-tools.conf.json --config "$config" -- --locked)
printf 'AgentLink build timing: Tauri frontend + native compile + bundle = %ss\n' "$((SECONDS-phase_start))"
phase_start=$SECONDS
# New canonical bundle; existing installs are updated at their running bundle path.
app="$target/bundle/macos/AgentLink.app"
[[ -d "$app" ]]
for entry in agentlink:dev.agentlink.cli agentlink-mcp:dev.agentlink.mcp; do
  codesign --force --sign - --timestamp=none --identifier "${entry#*:}" "$app/Contents/MacOS/${entry%%:*}"
done
codesign --force --sign - --preserve-metadata=identifier,entitlements,flags --timestamp=none "$app"
codesign --verify --deep --strict "$app"
for binary in agentlink-desktop agentlink agentlink-mcp; do
  [[ "$(/usr/bin/lipo "$app/Contents/MacOS/$binary" -archs)" = arm64 ]]
done
python3 - "$app" <<'PY'
import os,sys,plistlib
from pathlib import Path
p=Path(sys.argv[1]);i=plistlib.loads((p/"Contents/Info.plist").read_bytes())
assert i["CFBundleIdentifier"]=="dev.agentlink.desktop"
assert i["CFBundleExecutable"]=="agentlink-desktop"
assert i["CFBundleName"]==i["CFBundleDisplayName"]=="AgentLink"
assert i["CFBundleShortVersionString"]==os.environ["AGENTLINK_MACOS_ARTIFACT_VERSION"]
assert os.environ["AGENTLINK_LOCAL_HOST_CERT_SHA1"].encode() in (p/"Contents/MacOS/agentlink-desktop").read_bytes()
PY
python3 scripts/release/bundled-tools.py installed "$app/Contents/MacOS"
COPYFILE_DISABLE=1 /usr/bin/tar --no-mac-metadata -czf "$root/release-output/AgentLink.app.candidate.tar.gz" -C "$(dirname "$app")" "$(basename "$app")"
python3 scripts/release/bundled-tools.py archive "$root/release-output/AgentLink.app.candidate.tar.gz" "$app/Contents/MacOS"

printf 'AgentLink build timing: candidate seal + archive + verification = %ss\n' "$((SECONDS-phase_start))"
