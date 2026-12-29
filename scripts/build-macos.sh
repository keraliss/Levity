#!/usr/bin/env bash
# Keep the original target, bundle list and signing configuration on retry.
set -euo pipefail
log=$(mktemp)
trap 'rm -f "$log"' EXIT

if npx tauri build "$@" 2>&1 | tee "$log"; then
  exit 0
else
  status=$?
fi

# A busy mounted image can outlive the DMG helper's own eject attempts.
if ! grep -q 'bundle_dmg.sh' "$log" ||
   ! grep -Eq "hdiutil: couldn't eject .*Resource busy" "$log"; then
  exit "$status"
fi

echo "DMG volume still busy. Retrying packaging once in 15 seconds."
sleep 15
npx tauri bundle "$@"
