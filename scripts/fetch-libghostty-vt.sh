#!/usr/bin/env bash
set -euo pipefail

# Fetches and SHA-256 verifies the official prebuilt libghostty-vt Apple XCFramework
# from https://release.files.ghostty.org/libghostty-vt/ (no local Zig toolchain required).
#
# Usage:
#   ./scripts/fetch-libghostty-vt.sh [--force]

LIBGHOSTTY_VT_VERSION="${LIBGHOSTTY_VT_VERSION:-1.0.2}"
LIBGHOSTTY_VT_ARCHIVE="ghostty-vt-${LIBGHOSTTY_VT_VERSION}.xcframework.zip"
LIBGHOSTTY_VT_URL="https://release.files.ghostty.org/libghostty-vt/${LIBGHOSTTY_VT_VERSION}/${LIBGHOSTTY_VT_ARCHIVE}"
# Official SHA-256 from https://release.files.ghostty.org/libghostty-vt/1.0.2/SHA256SUMS
LIBGHOSTTY_VT_SHA256="${LIBGHOSTTY_VT_SHA256:-15477209ce86ad1c944f217e925c84acf796ecc51aba7a935aaa1a7769890bd6}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
VENDOR_DIR="${REPO_ROOT}/apps/macos/Vendor"
DEST_XCFRAMEWORK="${VENDOR_DIR}/ghostty-vt.xcframework"
STAMP_FILE="${DEST_XCFRAMEWORK}/.libghostty-vt-stamp"

FORCE=0
if [ "${1:-}" = "--force" ]; then
  FORCE=1
fi

EXPECTED_STAMP="${LIBGHOSTTY_VT_VERSION}:${LIBGHOSTTY_VT_SHA256}"
if [ "${FORCE}" -eq 0 ] && [ -d "${DEST_XCFRAMEWORK}" ] && [ -f "${STAMP_FILE}" ]; then
  if [ "$(cat "${STAMP_FILE}")" = "${EXPECTED_STAMP}" ]; then
    echo "==> libghostty-vt ${LIBGHOSTTY_VT_VERSION} already present at ${DEST_XCFRAMEWORK}"
    exit 0
  fi
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/fetch-libghostty-vt.XXXXXX")"
trap 'rm -rf "${TMP_DIR}"' EXIT

ARCHIVE_PATH="${TMP_DIR}/${LIBGHOSTTY_VT_ARCHIVE}"
EXTRACT_DIR="${TMP_DIR}/extract"
mkdir -p "${EXTRACT_DIR}"

echo "==> Downloading ${LIBGHOSTTY_VT_URL}"
curl -fL --retry 3 --retry-delay 2 -o "${ARCHIVE_PATH}" "${LIBGHOSTTY_VT_URL}"

echo "==> Verifying SHA-256 checksum"
ACTUAL_SHA256="$(shasum -a 256 "${ARCHIVE_PATH}" | awk '{ print $1 }')"
if [ "${ACTUAL_SHA256}" != "${LIBGHOSTTY_VT_SHA256}" ]; then
  echo "ERROR: SHA-256 mismatch for ${LIBGHOSTTY_VT_ARCHIVE}" >&2
  echo "  expected: ${LIBGHOSTTY_VT_SHA256}" >&2
  echo "  actual:   ${ACTUAL_SHA256}" >&2
  exit 1
fi
echo "    SHA-256 OK: ${ACTUAL_SHA256}"

echo "==> Extracting ${LIBGHOSTTY_VT_ARCHIVE}"
ditto -x -k "${ARCHIVE_PATH}" "${EXTRACT_DIR}"

EXTRACTED_XCFW="$(find "${EXTRACT_DIR}" -maxdepth 2 -type d -name '*.xcframework' | head -n 1)"
if [ -z "${EXTRACTED_XCFW}" ] || [ ! -d "${EXTRACTED_XCFW}" ]; then
  echo "ERROR: No .xcframework directory found in ${LIBGHOSTTY_VT_ARCHIVE}" >&2
  exit 1
fi

mkdir -p "${VENDOR_DIR}"
STAGING_DEST="${VENDOR_DIR}/ghostty-vt.xcframework.tmp.$$"
rm -rf "${STAGING_DEST}"
mv "${EXTRACTED_XCFW}" "${STAGING_DEST}"
printf '%s\n' "${EXPECTED_STAMP}" > "${STAGING_DEST}/.libghostty-vt-stamp"

rm -rf "${DEST_XCFRAMEWORK}"
mv "${STAGING_DEST}" "${DEST_XCFRAMEWORK}"

echo "==> Installed libghostty-vt ${LIBGHOSTTY_VT_VERSION} to ${DEST_XCFRAMEWORK}"
