#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
CARGO_TARGET_DIR="$(python3 scripts/worktree-build.py target)"
export CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR="$CARGO_TARGET_DIR" CARGO_BUILD_BUILD_DIR="$CARGO_TARGET_DIR"
ROOT="$PWD"
OUT="$ROOT/release-output"
# Derive every public filename from the exact embedded release version.
version="$(python3 -c 'import json; print(json.load(open("apps/desktop/tauri.conf.json", encoding="utf-8"))["version"])')"
python3 scripts/release/version.py "$version" >/dev/null
arch="$(uname -m)"; [[ "$arch" != arm64 ]] || arch=aarch64
platform="darwin-$arch"
dmg="$(python3 scripts/release/artifact_names.py "$version" "$platform" installer)"
updater="$(python3 scripts/release/artifact_names.py "$version" "$platform" updater)"
TAURI="$ROOT/frontend/node_modules/.bin/tauri"
[[ -x "$TAURI" ]] || { echo "Install locked frontend dependencies first" >&2; exit 1; }
channel=internal-dev
# A compile-time pin must come only from this explicit owner-local internal
# package workflow, never ambient credentials or protected CI.
unset AGENTLINK_LOCAL_HOST_CERT_SHA1
local_signer=""
if [[ "${AGENTLINK_LOCAL_INTERNAL_RELEASE:-}" == 1 ]]; then
  [[ "${GITHUB_ACTIONS:-}" != true && "${AGENTLINK_UPDATE_CHANNEL:-}" = internal-update && -n "${AGENTLINK_UPDATE_ENDPOINT:-}" ]] || { echo "Owner-local internal build required" >&2; exit 1; }
  local_signer="${AGENTLINK_LOCAL_MAC_CERT_SHA1:-}"
  [[ "$local_signer" =~ ^[0-9A-F]{40}$ && "$(uname -m)" = arm64 ]] || { echo "Explicit ARM64 local certificate pin required" >&2; exit 1; }
  security find-identity -v -p codesigning | grep -F " $local_signer " >/dev/null || { echo "Selected local identity unavailable" >&2; exit 1; }
  export AGENTLINK_LOCAL_HOST_CERT_SHA1="$local_signer"
fi
unset AGENTLINK_LOCAL_MAC_CERT_SHA1
keys=(APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_SIGNING_IDENTITY APPLE_API_ISSUER APPLE_API_KEY APPLE_API_KEY_P8)
count=0
for key in "${keys[@]}"; do [[ -z "${!key:-}" ]] || count=$((count+1)); done
if (( count != 0 && count != ${#keys[@]} )); then
  echo "Incomplete protected macOS signing configuration" >&2; exit 1
fi
config='{"bundle":{"active":true,"macOS":{"signingIdentity":"-"}}}'
if [[ -n "$local_signer" && "$count" != 0 ]]; then
  echo "Do not mix local signer with formal platform credentials" >&2; exit 1
fi
if (( count == 0 )) && [[ -z "$local_signer" && -n "${AGENTLINK_UPDATE_ENDPOINT:-}" ]]; then
  echo "Refusing ad-hoc macOS updater: build on owner Mac with an explicitly pinned local certificate (or protected Developer ID)" >&2
  exit 1
fi
if (( count > 0 )); then
  [[ "$APPLE_SIGNING_IDENTITY" == "Developer ID Application:"* ]] || { echo "Developer ID Application required" >&2; exit 1; }
  [[ "$APPLE_SIGNING_IDENTITY" =~ \(([A-Z0-9]{10})\)$ ]] || { echo "Developer ID team identity required" >&2; exit 1; }
  export APPLE_TEAM_ID="${BASH_REMATCH[1]}"
  umask 077
  [[ -n "${RUNNER_TEMP:-}" && -n "${GITHUB_ACTIONS:-}" ]] || { echo "Signed workflow requires protected CI runner" >&2; exit 1; }
  scratch="$(mktemp -d "$RUNNER_TEMP/agentlink-sign.XXXXXX")"
  keychain="$scratch/release.keychain-db"
  previous=()
  while IFS= read -r item; do
    item="${item#*\"}"; item="${item%\"*}"
    [[ -z "$item" ]] || previous+=("$item")
  done < <(security list-keychains -d user)
  cleanup() {
    security list-keychains -d user -s "${previous[@]}" || true
    security delete-keychain "$keychain" || true
    rm -rf "$scratch"
  }
  trap cleanup EXIT
  APPLE_API_KEY_PATH="$scratch/notary.p8"
  export APPLE_API_KEY_PATH
  printf '%s' "$APPLE_API_KEY_P8" > "$APPLE_API_KEY_PATH"
  printf '%s' "$APPLE_CERTIFICATE" | base64 -D > "$scratch/sign.p12"
  password="$(openssl rand -hex 32)"
  security create-keychain -p "$password" "$keychain"
  security set-keychain-settings -lut 21600 "$keychain"
  security unlock-keychain -p "$password" "$keychain"
  security import "$scratch/sign.p12" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
  security list-keychains -d user -s "$keychain" "${previous[@]}"
  rm "$scratch/sign.p12"
  unset APPLE_API_KEY_P8 APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD password
  config='{"bundle":{"active":true}}'
else
  # Never allow ambient local account credentials to turn an internal build into a notarization request.
  unset APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID APPLE_API_KEY_PATH APPLE_API_KEY APPLE_API_ISSUER APPLE_SIGNING_IDENTITY APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD
fi
if (( count > 0 )); then
  config="$(python3 scripts/release/update-feed.py prepare --platform-signed --config "$config")"
else
  config="$(python3 scripts/release/update-feed.py prepare --config "$config")"
fi
# Seal the final app and all compatibility aliases before any archive/image
# is produced. This avoids shipping Tauri's earlier pre-alias signatures.
signer="-"
if [[ -n "$local_signer" ]]; then signer="$local_signer"
elif (( count > 0 )); then signer="$APPLE_SIGNING_IDENTITY"; fi
config="$(python3 - "$config" "$signer" <<'CONFIG'
import json,sys
c=json.loads(sys.argv[1])
c["bundle"].setdefault("macOS", {})["signingIdentity"]=sys.argv[2]
c["bundle"]["createUpdaterArtifacts"]=False
print(json.dumps(c))
CONFIG
)"
mkdir "$OUT"
cargo build --release --locked -p agentlink-cli --bins
python3 scripts/release/bundled-tools.py stage
export VITE_AGENTLINK_BUNDLED_TOOLS=1
target="${CARGO_TARGET_DIR:-$ROOT/target}/release"
python3 scripts/verify-production-identity.py "$target/agentlink"
python3 scripts/verify-mcp-stdio.py "$target/agentlink-mcp"
# Notarize the final, explicitly sealed app once, not the intermediate Tauri
# app. Keep platform identity and updater settings but hide notary credentials
# only inside the builder subshell.
(cd apps/desktop && unset APPLE_API_KEY_PATH APPLE_API_KEY APPLE_API_ISSUER APPLE_ID APPLE_PASSWORD && "$TAURI" build --bundles app --config tauri.bundle-tools.conf.json --config "$config" -- --locked)
# New canonical bundle; existing installs are updated at their running bundle path.
app="$target/bundle/macos/AgentLink.app"
[[ -d "$app" ]]
sign_options=(--timestamp=none)
if (( count > 0 )); then sign_options=(--timestamp --options runtime); fi
for entry in agentlink:dev.devbridge.cli agentlink-mcp:dev.devbridge.mcp devbridge:dev.devbridge.cli devbridge-mcp:dev.devbridge.mcp; do
  codesign --force --sign "$signer" --identifier "${entry#*:}" "${sign_options[@]}" "$app/Contents/MacOS/${entry%%:*}"
  codesign --verify --strict "$app/Contents/MacOS/${entry%%:*}"
  if [[ "$signer" != "-" ]]; then
    codesign -d -r- "$app/Contents/MacOS/${entry%%:*}" 2>&1 | grep -F "identifier \"${entry#*:}\"" >/dev/null
  else
    codesign -dv "$app/Contents/MacOS/${entry%%:*}" 2>&1 | grep -Fx "Identifier=${entry#*:}" >/dev/null
  fi
done
app_stamp=--timestamp=none
if (( count > 0 )); then app_stamp=--timestamp; fi
app_metadata=identifier,requirements,entitlements,flags
if [[ "$signer" == "-" ]]; then app_metadata=identifier,entitlements,flags; fi
codesign --force --sign "$signer" --preserve-metadata="$app_metadata" "$app_stamp" "$app"
codesign --verify --deep --strict "$app"
if [[ -n "$local_signer" ]]; then
  requirement="$(printf 'identifier "dev.devbridge.desktop" and certificate root = H"%s" and certificate leaf = H"%s"' "$local_signer" "$local_signer")"
  codesign --verify --strict "-R=$requirement" "$app"
fi
python3 scripts/release/bundled-tools.py installed "$app/Contents/MacOS"
if (( count == 0 )); then
  scratch="$(mktemp -d)"
  trap 'rm -rf "$scratch"' EXIT
fi
notarize() {
  xcrun notarytool submit "$1" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER" --wait --output-format json > "$scratch/notary-result.json"
  python3 -c 'import json, sys; assert json.load(open(sys.argv[1]))["status"] == "Accepted"' "$scratch/notary-result.json"
}
if (( count > 0 )); then
  # Temporary notary submission; not a downloadable standalone tool package.
  ditto -c -k --keepParent "$app" "$scratch/app-notary.zip"
  notarize "$scratch/app-notary.zip"
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
  spctl --assess --type execute "$app"
  codesign -dv --verbose=4 "$app" 2>&1 | grep -F "Authority=$APPLE_SIGNING_IDENTITY" >/dev/null
  channel=signed-release
fi
mkdir "$scratch/image"
ditto "$app" "$scratch/image/AgentLink.app"
ln -s /Applications "$scratch/image/Applications"
hdiutil create -volname AgentLink -srcfolder "$scratch/image" -format UDZO "$OUT/$dmg" >/dev/null
if [[ "$signer" != "-" ]]; then
  stamp=--timestamp=none
  if (( count > 0 )); then stamp=--timestamp; fi
  codesign --force --sign "$signer" "$stamp" "$OUT/$dmg"
  codesign --verify --strict "$OUT/$dmg"
fi
if [[ -n "$local_signer" ]]; then
  certificate_requirement="$(printf 'certificate root = H"%s" and certificate leaf = H"%s"' "$local_signer" "$local_signer")"
  codesign --verify --strict "-R=$certificate_requirement" "$OUT/$dmg"
elif (( count > 0 )); then
  notarize "$OUT/$dmg"
  xcrun stapler staple "$OUT/$dmg"
  xcrun stapler validate "$OUT/$dmg"
fi
hdiutil verify "$OUT/$dmg" >/dev/null
(cd "$OUT" && shasum -a 256 "$dmg" > SHA256SUMS.txt)
if [[ -n "${AGENTLINK_UPDATE_ENDPOINT:-}" ]]; then
  fragment_args=(--out "$OUT")
  if [[ "$channel" = signed-release ]]; then fragment_args+=(--platform-signed); else channel=internal-update; fi
  # The signed desktop updater is internal; the four tools ride inside it.
  COPYFILE_DISABLE=1 /usr/bin/tar --no-mac-metadata -czf "$OUT/$updater" -C "$(dirname "$app")" "$(basename "$app")"
  "$TAURI" signer sign --app-version "$version" "$OUT/$updater"
  verify_home="$scratch/verify-home"
  mkdir "$verify_home"
  HOME="$verify_home" CFFIXED_USER_HOME="$verify_home" "$app/Contents/MacOS/agentlink" update verify --artifact "$OUT/$updater" --signature "$OUT/$updater.sig" --version "$version"
  python3 scripts/release/bundled-tools.py archive "$OUT/$updater" "$app/Contents/MacOS"
  if [[ -n "$local_signer" ]]; then
    python3 scripts/release/verify-local-macos.py --package "$OUT" --signer "$local_signer" --version "$version" --reference "$app" --write-proof
    (cd "$OUT" && shasum -a 256 macos-signer-proof.json >> SHA256SUMS.txt)
  fi
  python3 scripts/release/update-feed.py fragment "${fragment_args[@]}" --platform "$platform" --artifact "$updater" --signature "$updater.sig"
  (cd "$OUT" && shasum -a 256 "$updater" "$updater.sig" update-fragment.json >> SHA256SUMS.txt)
fi
printf 'artifact_channel=%s\n' "$channel" >> "${GITHUB_ENV:?}"
