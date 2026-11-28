#!/usr/bin/env bash
set -euo pipefail

# One-command local install of the macOS desktop client:
#   build (optional) -> sign Remote.rs.app -> install to /Applications
#   -> refresh LaunchServices so Finder, Dock and Spotlight pick up the icon.
#
# Signing goes through scripts/package-macos-app.sh, which keeps a persistent
# local identity so Screen Recording / Accessibility grants survive updates.

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

BUNDLE_ID="com.remoters.desktop"
LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"

usage() {
  cat <<EOF
Usage: $(basename "$0") [options]

Builds and installs a signed Remote.rs.app.

Options:
  --skip-build      Reuse the existing release binary instead of running cargo
  --binary PATH     Install this binary (default: target/release/remoters)
  --dest PATH       App bundle path (default: /Applications/Remote.rs.app, or
                    ~/Applications/Remote.rs.app when /Applications is not writable)
  --open            Open the app after installing
  --restart         Quit a running Remote.rs first, then open the new build
  --refresh-dock    Restart the Dock so it redraws a cached old icon
  -h, --help        Show this help
EOF
}

SKIP_BUILD=0
OPEN_APP=0
RESTART_APP=0
REFRESH_DOCK=0
BIN_PATH=""
DEST=""

while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1 ;;
    --open) OPEN_APP=1 ;;
    --restart) RESTART_APP=1; OPEN_APP=1 ;;
    --refresh-dock) REFRESH_DOCK=1 ;;
    --binary) BIN_PATH="${2:?--binary needs a path}"; shift ;;
    --dest) DEST="${2:?--dest needs a path}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

if [ "$(uname -s)" != "Darwin" ]; then
  echo "install-macos.sh must run on macOS." >&2
  exit 1
fi

if [ -z "${DEST}" ]; then
  if [ -w /Applications ]; then
    DEST="/Applications/Remote.rs.app"
  else
    DEST="$HOME/Applications/Remote.rs.app"
  fi
fi
case "${DEST}" in
  *.app) ;;
  *) echo "--dest must end in .app: ${DEST}" >&2; exit 2 ;;
esac

cd "${REPO_ROOT}"

if [ -z "${BIN_PATH}" ]; then
  BIN_PATH="${REPO_ROOT}/target/release/remoters"
  if [ "${SKIP_BUILD}" -eq 0 ]; then
    echo "==> Building remoters (release)"
    cargo build --release --locked -p remoters
  fi
fi
if [ ! -x "${BIN_PATH}" ]; then
  echo "Release binary not found: ${BIN_PATH}" >&2
  exit 1
fi

if [ "${RESTART_APP}" -eq 1 ] && pgrep -qx remoters; then
  echo "==> Quitting running Remote.rs"
  osascript -e "tell application id \"${BUNDLE_ID}\" to quit" >/dev/null 2>&1 || true
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    pgrep -qx remoters || break
    sleep 0.5
  done
  if pgrep -qx remoters; then
    echo "warning: Remote.rs is still running; the new build applies on next launch" >&2
  fi
fi

echo "==> Installing ${DEST}"
bash "${SCRIPT_DIR}/package-macos-app.sh" "${BIN_PATH}" "${DEST}" "${REPO_ROOT}/packaging/icons/remoters.icns"

# Bump modification times and re-register the bundle so LaunchServices drops
# its cached icon and metadata for this path.
touch "${DEST}" "${DEST}/Contents/Info.plist"
if [ -x "${LSREGISTER}" ]; then
  "${LSREGISTER}" -f "${DEST}"
fi
if [ "${REFRESH_DOCK}" -eq 1 ]; then
  killall Dock 2>/dev/null || true
fi

echo "==> Installed $(defaults read "${DEST}/Contents/Info.plist" CFBundleShortVersionString 2>/dev/null || echo '') at ${DEST}"

if [ "${OPEN_APP}" -eq 1 ]; then
  if [ "${RESTART_APP}" -eq 0 ] && pgrep -qx remoters; then
    echo "note: Remote.rs is already running; use --restart to relaunch the new build" >&2
  fi
  open "${DEST}"
fi
