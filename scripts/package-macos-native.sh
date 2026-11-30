#!/usr/bin/env bash
set -euo pipefail

# Builds and packages the native SwiftUI + AppKit macOS shell (`apps/macos`)
# linked against `crates/desktop-ffi` into a signed `Remote.rs.app` bundle,
# reusing the persistent local signing identity so macOS TCC permissions
# (Screen Recording / Accessibility) survive across rebuilds.

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

if [ -z "${DEVELOPER_DIR:-}" ]; then
  for candidate in \
    /Applications/Xcode.app/Contents/Developer \
    /Volumes/DataSSD/Developers/Xcode.app/Contents/Developer; do
    if [ -d "${candidate}" ]; then
      export DEVELOPER_DIR="${candidate}"
      break
    fi
  done
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
MACOS_PKG_DIR="${REPO_ROOT}/apps/macos"

APP_BUNDLE="${1:-${REPO_ROOT}/target/release/Remote.rs-Native.app}"
ICON_PATH="${2:-${REPO_ROOT}/packaging/icons/remoters.icns}"
FFI_LIB_DIR="${REMOTERS_FFI_LIB_DIR:-}"

if [ -z "${FFI_LIB_DIR}" ] && [ -f "${REPO_ROOT}/crates/desktop-ffi/Cargo.toml" ]; then
  echo "==> Building remoters-desktop-ffi (release staticlib)"
  export RUSTFLAGS="${RUSTFLAGS:-} -L native=/Library/Developer/CommandLineTools/usr/lib/swift/macosx"
  cargo build --manifest-path "${REPO_ROOT}/Cargo.toml" -p remoters-desktop-ffi --release --locked
  FFI_LIB_DIR="${REPO_ROOT}/target/release"
fi

if [ ! -d "${MACOS_PKG_DIR}/Vendor/ghostty-vt.xcframework" ] && [ -x "${SCRIPT_DIR}/fetch-libghostty-vt.sh" ]; then
  echo "==> Fetching libghostty-vt XCFramework"
  bash "${SCRIPT_DIR}/fetch-libghostty-vt.sh"
fi

echo "==> Building native macOS SwiftPM shell (RemotersApp)"
if [ -n "${FFI_LIB_DIR}" ]; then
  REMOTERS_FFI_LIB_DIR="${FFI_LIB_DIR}" swift build --package-path "${MACOS_PKG_DIR}" -c release
else
  swift build --package-path "${MACOS_PKG_DIR}" -c release
fi

BIN_PATH="$(swift build --package-path "${MACOS_PKG_DIR}" -c release --show-bin-path)/RemotersApp"
if [ ! -x "${BIN_PATH}" ]; then
  echo "Compiled RemotersApp binary not found at: ${BIN_PATH}" >&2
  exit 1
fi

BUNDLE_ID="com.remoters.desktop"
APP_VERSION="$(awk '
  /^\[workspace\.package\]/ { in_pkg = 1; next }
  /^\[/ { in_pkg = 0 }
  in_pkg && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
' "${REPO_ROOT}/Cargo.toml")"
APP_VERSION="${APP_VERSION:-0.5.0}"

STAGING_BUNDLE="${APP_BUNDLE}.tmp.$$"
trap 'rm -rf "${STAGING_BUNDLE}"' EXIT
rm -rf "${STAGING_BUNDLE}"
mkdir -p "${STAGING_BUNDLE}/Contents/MacOS" "${STAGING_BUNDLE}/Contents/Resources" "${STAGING_BUNDLE}/Contents/Frameworks"
cp -f "${BIN_PATH}" "${STAGING_BUNDLE}/Contents/MacOS/remoters"
chmod 755 "${STAGING_BUNDLE}/Contents/MacOS/remoters"

if [ -n "${FFI_LIB_DIR}" ] && [ -f "${FFI_LIB_DIR}/libremoters_desktop_ffi.dylib" ]; then
  cp -f "${FFI_LIB_DIR}/libremoters_desktop_ffi.dylib" "${STAGING_BUNDLE}/Contents/Frameworks/libremoters_desktop_ffi.dylib"
  chmod 755 "${STAGING_BUNDLE}/Contents/Frameworks/libremoters_desktop_ffi.dylib"
  install_name_tool -id "@rpath/libremoters_desktop_ffi.dylib" "${STAGING_BUNDLE}/Contents/Frameworks/libremoters_desktop_ffi.dylib" 2>/dev/null || true
  while IFS= read -r dylib_dep; do
    if [ -n "${dylib_dep}" ] && [ "${dylib_dep}" != "@rpath/libremoters_desktop_ffi.dylib" ]; then
      install_name_tool -change "${dylib_dep}" "@rpath/libremoters_desktop_ffi.dylib" "${STAGING_BUNDLE}/Contents/MacOS/remoters"
    fi
  done < <(otool -L "${STAGING_BUNDLE}/Contents/MacOS/remoters" | awk '/libremoters_desktop_ffi\.dylib/ { print $1 }')
  install_name_tool -add_rpath "@executable_path/../Frameworks" "${STAGING_BUNDLE}/Contents/MacOS/remoters" 2>/dev/null || true
fi

ICON_PLIST=""
if [ -f "${ICON_PATH}" ]; then
  cp -f "${ICON_PATH}" "${STAGING_BUNDLE}/Contents/Resources/remoters.icns"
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

# Sign with persistent local signing identity if present, otherwise ad-hoc sign.
CERT_CN="Remote.rs Local Sign"
KEYCHAIN="$HOME/Library/Keychains/remoters-signing.keychain-db"
PASS_FILE="$HOME/Library/Application Support/remoters/signing/keychain.pass"
set +x
if [ -f "${KEYCHAIN}" ] && [ -s "${PASS_FILE}" ] && security find-identity -p codesigning "${KEYCHAIN}" 2>/dev/null | grep -Fq "\"${CERT_CN}\""; then
  PASS="$(cat "${PASS_FILE}")"
  security unlock-keychain -p "${PASS}" "${KEYCHAIN}" >/dev/null 2>&1 || true
  unset PASS
  codesign --force --deep --keychain "${KEYCHAIN}" --sign "${CERT_CN}" --identifier "${BUNDLE_ID}" "${STAGING_BUNDLE}"
else
  codesign --force --deep --sign - --identifier "${BUNDLE_ID}" "${STAGING_BUNDLE}"
fi

mkdir -p "$(dirname "${APP_BUNDLE}")"
rm -rf "${APP_BUNDLE}"
mv -f "${STAGING_BUNDLE}" "${APP_BUNDLE}"
trap - EXIT

echo "==> Packaged native macOS app: ${APP_BUNDLE}"
codesign --verify --deep --strict "${APP_BUNDLE}"
