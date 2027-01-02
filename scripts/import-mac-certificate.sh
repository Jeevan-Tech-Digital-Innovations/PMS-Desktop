#!/bin/bash
# CI only: put the signing certificate (MACOS_SIGNING_CERTIFICATE, base64 .p12, and MACOS_SIGNING_PASSWORD) in a
# temporary keychain that codesign can use. The login keychain stays the default one.
set -euo pipefail
: "${MACOS_SIGNING_CERTIFICATE:?secret is missing}" "${MACOS_SIGNING_PASSWORD:?secret is missing}"
keychain="$RUNNER_TEMP/signing.keychain-db"
p12="$RUNNER_TEMP/signing.p12"
password=$(uuidgen)
echo "$MACOS_SIGNING_CERTIFICATE" | base64 --decode > "$p12"
security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 7200 "$keychain"
security unlock-keychain -p "$password" "$keychain"
security import "$p12" -k "$keychain" -P "$MACOS_SIGNING_PASSWORD" -T /usr/bin/codesign
rm "$p12"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" > /dev/null
security list-keychains -d user -s "$keychain" "$(security default-keychain -d user | tr -d ' "')"
security find-identity -p codesigning "$keychain"
