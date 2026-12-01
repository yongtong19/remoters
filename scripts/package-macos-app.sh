#!/usr/bin/env bash
set -euo pipefail

# Packages a compiled `remoters` binary into a signed macOS `.app` bundle
# using a persistent local self-signed code-signing identity so TCC permissions
# (Screen Recording / Accessibility) survive across rebuilds.

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

BIN_PATH="${1:-${REPO_ROOT}/target/release/remoters}"
if [ -n "${2:-}" ]; then
  APP_BUNDLE="$2"
elif [ -w /Applications ]; then
  APP_BUNDLE="/Applications/Remote.rs.app"
else
  APP_BUNDLE="$HOME/Applications/Remote.rs.app"
fi
ICON_PATH="${3:-${REPO_ROOT}/packaging/icons/remoters.icns}"

if [ ! -x "${BIN_PATH}" ]; then
  echo "Executable binary not found: ${BIN_PATH}" >&2
  exit 1
fi

BUNDLE_ID="com.remoters.desktop"
APP_VERSION="$(awk '
  /^\[workspace\.package\]/ { in_pkg = 1; next }
  /^\[/ { in_pkg = 0 }
  in_pkg && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
' "${REPO_ROOT}/Cargo.toml")"
APP_VERSION="${APP_VERSION:-0.4.2}"
CERT_CN="Remote.rs Local Sign"
APP_SUPPORT_DIR="$HOME/Library/Application Support/remoters"
SIGNING_DIR="${APP_SUPPORT_DIR}/signing"
KEYCHAIN="$HOME/Library/Keychains/remoters-signing.keychain-db"
PASS_FILE="${SIGNING_DIR}/keychain.pass"
CERT_FILE="${SIGNING_DIR}/Remote.rs-Local-Sign.cer"

mkdir -p "${APP_SUPPORT_DIR}" "${SIGNING_DIR}" "$(dirname "${APP_BUNDLE}")"
chmod 700 "${APP_SUPPORT_DIR}" "${SIGNING_DIR}"

set +x
if [ -n "${REMOTERS_MACOS_CERT_P12_BASE64:-}" ]; then
  echo "==> Importing CI signing certificate '${CERT_CN}'"
  if [ -z "${REMOTERS_MACOS_CERT_PASSWORD:-}" ]; then
    echo "REMOTERS_MACOS_CERT_P12_BASE64 is set, but REMOTERS_MACOS_CERT_PASSWORD is empty." >&2
    exit 1
  fi
  security delete-keychain "${KEYCHAIN}" >/dev/null 2>&1 || true
  rm -f "${KEYCHAIN}" "${PASS_FILE}" "${CERT_FILE}"
  PASS="$(openssl rand -hex 24)"
  (
    umask 077
    printf '%s' "${PASS}" > "${PASS_FILE}"
  )
  chmod 600 "${PASS_FILE}"
  TMP_SIGN_DIR="$(mktemp -d)"
  chmod 700 "${TMP_SIGN_DIR}"
  trap 'rm -rf "${TMP_SIGN_DIR}"' EXIT
  (
    umask 077
    printf '%s' "${REMOTERS_MACOS_CERT_P12_BASE64}" | tr -d '[:space:]' | base64 --decode > "${TMP_SIGN_DIR}/cert.p12"
  )
  chmod 600 "${TMP_SIGN_DIR}/cert.p12"
  security create-keychain -p "${PASS}" "${KEYCHAIN}"
  security unlock-keychain -p "${PASS}" "${KEYCHAIN}"
  security set-keychain-settings "${KEYCHAIN}"
  security import "${TMP_SIGN_DIR}/cert.p12" -k "${KEYCHAIN}" -P "${REMOTERS_MACOS_CERT_PASSWORD}" -T /usr/bin/codesign >/dev/null
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "${PASS}" "${KEYCHAIN}" >/dev/null
  if ! security find-identity -p codesigning "${KEYCHAIN}" 2>/dev/null | grep -Fq "\"${CERT_CN}\""; then
    echo "Imported .p12 did not contain codesigning identity '${CERT_CN}'." >&2
    exit 1
  fi
  rm -rf "${TMP_SIGN_DIR}"
  trap - EXIT
elif [ ! -f "${KEYCHAIN}" ] || [ ! -s "${PASS_FILE}" ] || ! security find-identity -p codesigning "${KEYCHAIN}" 2>/dev/null | grep -Fq "\"${CERT_CN}\""; then
  echo "==> Creating persistent local signing certificate '${CERT_CN}'"
  rm -f "${KEYCHAIN}" "${PASS_FILE}" "${CERT_FILE}"
  PASS="$(openssl rand -hex 24)"
  (
    umask 077
    printf '%s' "${PASS}" > "${PASS_FILE}"
  )
  chmod 600 "${PASS_FILE}"
  TMP_SIGN_DIR="$(mktemp -d)"
  trap 'rm -rf "${TMP_SIGN_DIR}"' EXIT
  security create-keychain -p "${PASS}" "${KEYCHAIN}"
  security unlock-keychain -p "${PASS}" "${KEYCHAIN}"
  security set-keychain-settings "${KEYCHAIN}"
  openssl req -x509 -newkey rsa:2048 -days 3650 \
    -keyout "${TMP_SIGN_DIR}/cert.key" -out "${TMP_SIGN_DIR}/cert.pem" -nodes \
    -subj "/CN=${CERT_CN}" \
    -addext "basicConstraints=critical,CA:FALSE" \
    -addext "keyUsage=critical,digitalSignature" \
    -addext "extendedKeyUsage=codeSigning"
  openssl x509 -in "${TMP_SIGN_DIR}/cert.pem" -outform DER -out "${CERT_FILE}"
  openssl pkcs12 -export -legacy \
    -in "${TMP_SIGN_DIR}/cert.pem" -inkey "${TMP_SIGN_DIR}/cert.key" \
    -out "${TMP_SIGN_DIR}/cert.p12" -passout "pass:${PASS}"
  security import "${TMP_SIGN_DIR}/cert.p12" -k "${KEYCHAIN}" -P "${PASS}" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "${PASS}" "${KEYCHAIN}"
  rm -rf "${TMP_SIGN_DIR}"
  trap - EXIT
fi

PASS="$(cat "${PASS_FILE}")"
security unlock-keychain -p "${PASS}" "${KEYCHAIN}"
security set-keychain-settings "${KEYCHAIN}"
unset PASS

EXISTING_KEYCHAINS=()
while IFS= read -r kc; do
  kc="$(printf '%s' "${kc}" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' -e 's/^"//' -e 's/"$//')"
  [ -n "${kc}" ] && EXISTING_KEYCHAINS+=("${kc}")
done < <(security list-keychains -d user)
HAS_SIGNING_KC=0
if [ "${#EXISTING_KEYCHAINS[@]}" -gt 0 ]; then
  for kc in "${EXISTING_KEYCHAINS[@]}"; do
    if [ "${kc}" = "${KEYCHAIN}" ]; then
      HAS_SIGNING_KC=1
      break
    fi
  done
fi
if [ "${HAS_SIGNING_KC}" -eq 0 ]; then
  if [ "${#EXISTING_KEYCHAINS[@]}" -gt 0 ]; then
    security list-keychains -d user -s "${EXISTING_KEYCHAINS[@]}" "${KEYCHAIN}"
  else
    security list-keychains -d user -s "${KEYCHAIN}"
  fi
fi
if [ -f "$HOME/Library/Keychains/login.keychain-db" ]; then
  security default-keychain -d user -s "$HOME/Library/Keychains/login.keychain-db"
fi

STAGING_BUNDLE="${APP_BUNDLE}.tmp.$$"
trap 'rm -rf "${STAGING_BUNDLE}"' EXIT
rm -rf "${STAGING_BUNDLE}"
mkdir -p "${STAGING_BUNDLE}/Contents/MacOS"
chmod 755 "${STAGING_BUNDLE}" "${STAGING_BUNDLE}/Contents" "${STAGING_BUNDLE}/Contents/MacOS"
cp -f "${BIN_PATH}" "${STAGING_BUNDLE}/Contents/MacOS/remoters"
chmod 755 "${STAGING_BUNDLE}/Contents/MacOS/remoters"

ICON_PLIST=""
if [ -n "${ICON_PATH}" ] && [ -f "${ICON_PATH}" ]; then
  mkdir -p "${STAGING_BUNDLE}/Contents/Resources"
  chmod 755 "${STAGING_BUNDLE}/Contents/Resources"
  cp -f "${ICON_PATH}" "${STAGING_BUNDLE}/Contents/Resources/remoters.icns"
  chmod 644 "${STAGING_BUNDLE}/Contents/Resources/remoters.icns"
  ICON_PLIST=$'  <key>CFBundleIconFile</key>\n  <string>remoters</string>'
fi

cat > "${STAGING_BUNDLE}/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleName</key>
  <string>Remote.rs</string>
  <key>CFBundleDisplayName</key>
  <string>Remote.rs</string>
  <key>CFBundleExecutable</key>
  <string>remoters</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Remote.rs accesses your microphone only when you enable microphone sharing in an active remote session.</string>
  <key>NSLocalNetworkUsageDescription</key>
  <string>Remote.rs discovers and connects to nearby remote desktop hosts on your local network.</string>
${ICON_PLIST}
</dict>
</plist>
PLIST
chmod 644 "${STAGING_BUNDLE}/Contents/Info.plist"

codesign --force --deep --keychain "${KEYCHAIN}" --sign "${CERT_CN}" --identifier "${BUNDLE_ID}" "${STAGING_BUNDLE}"
rm -rf "${APP_BUNDLE}"
mv -f "${STAGING_BUNDLE}" "${APP_BUNDLE}"
trap - EXIT

echo "==> Packaged and signed ${APP_BUNDLE}"
codesign --verify --deep --strict --verbose=2 "${APP_BUNDLE}"
codesign -dv --verbose=2 "${APP_BUNDLE}" 2>&1
codesign -d -r- "${APP_BUNDLE}" 2>&1
