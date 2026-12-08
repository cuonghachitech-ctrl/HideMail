#!/usr/bin/env bash
# Materialize a signing secret on an ephemeral Actions runner: the shared app
# signing key, or the Google Play upload key with HIDEMAIL_ANDROID_SIGNING_KEY=upload.
set -euo pipefail
project_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"

if [[ "${HIDEMAIL_ANDROID_SIGNING_KEY:-app}" == upload ]]; then
  environment=google-play key='Google Play upload key' prefix=hidemail-play-upload
else
  environment=android-release key='original app signing key' prefix=hidemail-app-signing
fi
if [[ -z "${HIDEMAIL_ANDROID_KEYSTORE_BASE64:-}" ]]; then
  printf 'HIDEMAIL_ANDROID_KEYSTORE_BASE64 is required in the %s environment. Restore the %s.\n' "$environment" "$key" >&2
  exit 1
fi
: "${RUNNER_TEMP:?RUNNER_TEMP is required}"
: "${GITHUB_ENV:?GITHUB_ENV is required}"
umask 077
keystore="$(mktemp "$RUNNER_TEMP/$prefix.XXXXXX.keystore")"
trap 'rm -f "$keystore"' EXIT
printf '%s' "$HIDEMAIL_ANDROID_KEYSTORE_BASE64" | base64 --decode > "$keystore"
export HIDEMAIL_ANDROID_KEYSTORE="$keystore"
bash "$project_dir/scripts/verify-android-keystore.sh"
printf 'HIDEMAIL_ANDROID_KEYSTORE=%s\n' "$keystore" >> "$GITHUB_ENV"
trap - EXIT
