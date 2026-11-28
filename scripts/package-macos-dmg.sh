#!/usr/bin/env bash
set -euo pipefail

# Builds a drag-to-Applications disk image for the macOS desktop client:
#
#   dist/Remote.rs-<version>-macos-<arch>.dmg
#     ├── Remote.rs.app   (signed by scripts/package-macos-app.sh)
#     └── Applications -> /Applications
#
# The image is a compressed (UDZO) read-only HFS+ volume named "Remote.rs" and
# is checked with `hdiutil verify` before the script exits.

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

APP_NAME="Remote.rs"
VOLUME_NAME="Remote.rs"

usage() {
  cat <<EOF
Usage: $(basename "$0") [options]

Builds dist/${APP_NAME}-<version>-macos-<arch>.dmg containing a signed
${APP_NAME}.app and an /Applications shortcut.

Options:
  --skip-build        Reuse the existing release binary instead of running cargo
  --binary PATH       Package this binary (default: target/release/remoters)
  --icon PATH         App icon (default: packaging/icons/remoters.icns)
  --output-dir DIR    Where to write the .dmg (default: dist)
  --finder-layout     Arrange the Finder window (icon positions, window size).
                      Needs a logged-in GUI session and Finder automation access.
  -h, --help          Show this help
EOF
}

SKIP_BUILD=0
FINDER_LAYOUT=0
BIN_PATH=""
ICON_PATH="${REPO_ROOT}/packaging/icons/remoters.icns"
OUTPUT_DIR="${REPO_ROOT}/dist"

while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1 ;;
    --finder-layout) FINDER_LAYOUT=1 ;;
    --binary) BIN_PATH="${2:?--binary needs a path}"; shift ;;
    --icon) ICON_PATH="${2:?--icon needs a path}"; shift ;;
    --output-dir) OUTPUT_DIR="${2:?--output-dir needs a path}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

if [ "$(uname -s)" != "Darwin" ]; then
  echo "package-macos-dmg.sh must run on macOS (needs hdiutil and codesign)." >&2
  exit 1
fi

workspace_version() {
  awk '
    /^\[workspace\.package\]/ { in_pkg = 1; next }
    /^\[/ { in_pkg = 0 }
    in_pkg && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
  ' "${REPO_ROOT}/Cargo.toml"
}

VERSION="$(workspace_version)"
if [ -z "${VERSION}" ]; then
  echo "Could not read [workspace.package] version from Cargo.toml" >&2
  exit 1
fi

cd "${REPO_ROOT}"

if [ -z "${BIN_PATH}" ]; then
  BIN_PATH="${REPO_ROOT}/target/release/remoters"
  if [ "${SKIP_BUILD}" -eq 0 ]; then
    echo "==> Building remoters ${VERSION} (release)"
    cargo build --release --locked -p remoters
  fi
fi

if [ ! -x "${BIN_PATH}" ]; then
  echo "Release binary not found: ${BIN_PATH}" >&2
  echo "Build it with 'cargo build --release --locked -p remoters' or drop --skip-build." >&2
  exit 1
fi

case "$(lipo -archs "${BIN_PATH}" 2>/dev/null || uname -m)" in
  "arm64") ARCH_LABEL="arm64" ;;
  "x86_64") ARCH_LABEL="x64" ;;
  *arm64*x86_64*|*x86_64*arm64*) ARCH_LABEL="universal" ;;
  *) ARCH_LABEL="$(uname -m)" ;;
esac

if [ ! -f "${ICON_PATH}" ]; then
  echo "warning: icon not found at ${ICON_PATH}; the app will use the generic icon" >&2
  ICON_PATH=""
fi

mkdir -p "${OUTPUT_DIR}"
OUTPUT_DIR="$(cd "${OUTPUT_DIR}" && pwd)"
DMG_PATH="${OUTPUT_DIR}/${APP_NAME}-${VERSION}-macos-${ARCH_LABEL}.dmg"

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/remoters-dmg.XXXXXX")"
STAGE_DIR="${WORK_DIR}/stage"
RW_DMG="${WORK_DIR}/rw.dmg"
MOUNT_DIR=""
ATTACHED_DEVICE=""

detach_image() {
  local device="$1"
  local attempt
  for attempt in 1 2 3 4 5; do
    if hdiutil detach "${device}" -quiet 2>/dev/null; then
      return 0
    fi
    sleep "${attempt}"
  done
  hdiutil detach "${device}" -force -quiet
}

cleanup() {
  if [ -n "${ATTACHED_DEVICE}" ]; then
    detach_image "${ATTACHED_DEVICE}" || true
  fi
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT

echo "==> Staging ${APP_NAME}.app"
mkdir -p "${STAGE_DIR}"
bash "${SCRIPT_DIR}/package-macos-app.sh" "${BIN_PATH}" "${STAGE_DIR}/${APP_NAME}.app" "${ICON_PATH}"
ln -s /Applications "${STAGE_DIR}/Applications"
if [ -n "${ICON_PATH}" ]; then
  cp -f "${ICON_PATH}" "${STAGE_DIR}/.VolumeIcon.icns"
fi

# Leave headroom for HFS+ metadata and Finder's .DS_Store.
STAGE_KB="$(du -sk "${STAGE_DIR}" | awk '{print $1}')"
SIZE_MB=$(( STAGE_KB / 1024 + 32 ))

echo "==> Creating writable image (${SIZE_MB} MB)"
hdiutil create -quiet -ov \
  -srcfolder "${STAGE_DIR}" \
  -volname "${VOLUME_NAME}" \
  -fs HFS+ \
  -format UDRW \
  -size "${SIZE_MB}m" \
  "${RW_DMG}"

if [ "${FINDER_LAYOUT}" -eq 1 ]; then
  if [ -e "/Volumes/${VOLUME_NAME}" ]; then
    echo "/Volumes/${VOLUME_NAME} is already mounted; eject it before using --finder-layout." >&2
    exit 1
  fi
  # Finder can only script volumes that are visible, so skip -nobrowse here.
  ATTACH_OUTPUT="$(hdiutil attach "${RW_DMG}" -readwrite -noverify -noautoopen)"
  MOUNT_DIR="/Volumes/${VOLUME_NAME}"
else
  # Hidden from Finder; mounted under /Volumes with a unique name if needed.
  ATTACH_OUTPUT="$(hdiutil attach "${RW_DMG}" -readwrite -noverify -noautoopen -nobrowse)"
  MOUNT_DIR="$(printf '%s\n' "${ATTACH_OUTPUT}" | awk -F '\t' '/Apple_HFS/ { print $NF; exit }')"
fi
# hdiutil prints "<device>\t<partition type>\t<mount point>" per partition.
ATTACHED_DEVICE="$(printf '%s\n' "${ATTACH_OUTPUT}" | awk '/^\/dev\// { print $1; exit }')"
if [ -z "${ATTACHED_DEVICE}" ] || [ -z "${MOUNT_DIR}" ] || [ ! -d "${MOUNT_DIR}" ]; then
  echo "Could not determine the attached device or mount point for ${RW_DMG}:" >&2
  printf '%s\n' "${ATTACH_OUTPUT}" >&2
  exit 1
fi

# Give the mounted volume the app icon. SetFile ships with the Xcode command
# line tools; without it the volume keeps the default disk icon.
if [ -f "${MOUNT_DIR}/.VolumeIcon.icns" ]; then
  if SETFILE="$(xcrun --find SetFile 2>/dev/null)"; then
    "${SETFILE}" -a C "${MOUNT_DIR}" || echo "warning: could not set the custom volume icon" >&2
  else
    echo "note: SetFile not found; the volume keeps the default disk icon" >&2
  fi
fi

if [ "${FINDER_LAYOUT}" -eq 1 ]; then
  echo "==> Arranging Finder window"
  if ! osascript <<APPLESCRIPT
tell application "Finder"
  tell disk "${VOLUME_NAME}"
    open
    set current view of container window to icon view
    set toolbar visible of container window to false
    set statusbar visible of container window to false
    set the bounds of container window to {200, 120, 760, 480}
    set viewOptions to the icon view options of container window
    set arrangement of viewOptions to not arranged
    set icon size of viewOptions to 128
    set text size of viewOptions to 13
    set position of item "${APP_NAME}.app" of container window to {140, 170}
    set position of item "Applications" of container window to {420, 170}
    update without registering applications
    delay 1
    close
  end tell
end tell
APPLESCRIPT
  then
    echo "warning: Finder layout failed (grant Terminal automation access to Finder); continuing with the default layout" >&2
  fi
fi

sync
detach_image "${ATTACHED_DEVICE}"
ATTACHED_DEVICE=""

echo "==> Compressing to ${DMG_PATH}"
rm -f "${DMG_PATH}"
hdiutil convert -quiet "${RW_DMG}" -format UDZO -imagekey zlib-level=9 -o "${DMG_PATH}"

echo "==> Verifying image"
hdiutil verify "${DMG_PATH}"

(cd "${OUTPUT_DIR}" && shasum -a 256 "$(basename "${DMG_PATH}")" > "$(basename "${DMG_PATH}").sha256")

echo "==> Built ${DMG_PATH}"
echo "    $(du -h "${DMG_PATH}" | awk '{print $1}')  sha256 $(awk '{print $1}' "${DMG_PATH}.sha256")"
