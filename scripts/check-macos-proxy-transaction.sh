#!/bin/sh
# Compile native SystemConfiguration API usage, then exercise the transaction
# policy strictly against memory fixtures. Never requests owner authorization,
# opens system preferences, or commits/applies real network settings.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
case "$(uname -s)" in
    Darwin) ;;
    *) printf '%s\n' 'This check requires the macOS SDK.' >&2; exit 2 ;;
esac
work=$(mktemp -d "${TMPDIR:-/tmp}/agentlink-mac-proxy.XXXXXX")
trap 'rm -rf -- "$work"' EXIT HUP INT TERM
swiftc -swift-version 6 -warnings-as-errors \
    "$root/apps/desktop/macos/system-proxy-settings.swift" \
    "$root/apps/desktop/macos/tests/system-proxy-settings-tests.swift" \
    -o "$work/check"
"$work/check"
