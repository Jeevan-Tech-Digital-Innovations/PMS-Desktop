#!/bin/bash
# CI only: run the keychain tests as two builds of the app that macOS sees as different, once without a certificate and
# once with ours (SHA-1 in $1). A step that waits for a password popup is killed after 30 s and fails.
set -euo pipefail
cd "$(dirname "$0")/../src-tauri"
program=$(cargo test --lib --no-run --message-format=json | jq -r 'select(.profile.test == true and .executable != null).executable' | tail -1)
dir=$(mktemp -d)

run() {
  echo "-- $1 build: $2"
  perl -e 'alarm 30; exec @ARGV' "$dir/$1" --ignored --exact "auth::mac_keychain_tests::$2" > "$dir/log" 2>&1 \
    && grep -q "1 passed" "$dir/log" || { cat "$dir/log"; echo "FAILED"; exit 1; }
}

for identity in - "$1"; do
  echo "== signed with: $identity"
  cp "$program" "$dir/old"
  cp "$program" "$dir/new"
  # Same app identifier; the extra option gives the second copy another code hash, as a new version has.
  codesign --force -s "$identity" -i com.jeevantech.pms.desktop "$dir/old"
  codesign --force -s "$identity" -i com.jeevantech.pms.desktop --options runtime "$dir/new"
  for build in old new; do
    codesign -dvvv "$dir/$build" 2>&1 | grep '^CDHash='
    codesign -d -r- "$dir/$build" 2>&1 | grep designated
  done
  run old old_build_saves
  run old old_build_reads_after_restart
  run new new_build_starts_signed_out_and_saves
  run new new_build_reads_after_restart
  run old old_build_replaces_without_reading_first
  run old old_build_signs_out
done
echo "Keychain tests passed"
