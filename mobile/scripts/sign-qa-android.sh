#!/usr/bin/env bash
# Re-sign the assembled Expo release without exposing the QA keystore to Gradle or npm.
set -euo pipefail
umask 077

input=${1:?Expected an assembled APK}
output=${2:?Expected an output APK}
version=${3:?Expected the marketing version}
build_tools="${ANDROID_HOME:?}/build-tools/36.0.0"
analyzer="$ANDROID_HOME/cmdline-tools/latest/bin/apkanalyzer"

: "${QA_ANDROID_KEYSTORE_PASSWORD:?Missing QA_ANDROID_KEYSTORE_PASSWORD}"
: "${QA_ANDROID_KEY_PASSWORD:?Missing QA_ANDROID_KEY_PASSWORD}"
: "${QA_ANDROID_KEY_ALIAS:?Missing QA_ANDROID_KEY_ALIAS}"
sign_dir=$(mktemp -d "${RUNNER_TEMP:?}/qa-signing.XXXXXXXX")
trap 'rm -rf "$sign_dir"' EXIT
keystore="$sign_dir/qa.keystore"
apk="$sign_dir/signed.apk"
printf '%s' "${QA_ANDROID_KEYSTORE_BASE64:?Missing QA_ANDROID_KEYSTORE_BASE64}" | base64 -d > "$keystore"
unset QA_ANDROID_KEYSTORE_BASE64

"$build_tools/apksigner" sign --ks "$keystore" --ks-key-alias "$QA_ANDROID_KEY_ALIAS" \
  --ks-pass env:QA_ANDROID_KEYSTORE_PASSWORD --key-pass env:QA_ANDROID_KEY_PASSWORD \
  --alignment-preserved true --v4-signing-enabled false --out "$apk" "$input"

expected_digest=$(keytool -exportcert -keystore "$keystore" -alias "$QA_ANDROID_KEY_ALIAS" \
  -storepass:env QA_ANDROID_KEYSTORE_PASSWORD | sha256sum | awk '{print $1}')
signers=$("$build_tools/apksigner" verify --print-certs "$apk" | awk '/^Signer #[0-9]+ certificate SHA-256 digest:/ {print $NF}')
if [[ "$signers" != "$expected_digest" ]]; then
  echo 'APK signature did not match the configured QA signing certificate.' >&2
  exit 1
fi

read -r package build packaged_version < <("$analyzer" apk summary "$apk")
if [[ "$package" != "${DEV_ANDROID_PACKAGE:?}" || "$build" != "${DEV_ANDROID_VERSION_CODE:?}" || "$packaged_version" != "$version" ]]; then
  echo 'APK application ID, version code or version name did not match the requested QA build.' >&2
  exit 1
fi
if [[ $("$analyzer" manifest debuggable "$apk") != false ]]; then
  echo 'The QA APK must be a release build.' >&2
  exit 1
fi
abis=$(unzip -Z1 "$apk" | awk -F/ 'NF == 3 && $1 == "lib" && $3 ~ /\.so$/ {print $2}' | sort -u)
if [[ "$abis" != arm64-v8a ]]; then
  echo 'The QA APK must contain only ARM64 native libraries.' >&2
  exit 1
fi
unzip -tqq "$apk" assets/index.android.bundle
mkdir -p "$(dirname "$output")"
mv "$apk" "$output"
