#!/usr/bin/env bash
set -euo pipefail

# Builds a Debian/Ubuntu .deb package:
#
#   dist/remoters_<version>_<arch>.deb
#     /usr/bin/remoters
#     /usr/share/applications/remoters.desktop
#     /usr/share/icons/hicolor/scalable/apps/remoters.svg
#     /usr/share/icons/hicolor/<N>x<N>/apps/remoters.png   (for all available sizes)
#     /usr/share/doc/remoters/README.md
#
# Uses `dpkg-deb --build` on Debian/Ubuntu, with an `ar` + `tar` fallback so the
# archive structure can also be assembled and inspected on macOS.

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

PKG_NAME="remoters"
MAINTAINER="Remote.rs Maintainers <maintainers@remoters.local>"
HOMEPAGE="https://github.com/yongtong19/remoters"
DEPENDS="libc6, libvulkan1, mesa-vulkan-drivers, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libxcb1, libxcb-shape0, libxcb-xfixes0, libxcb-render0, libxcb-randr0, libfontconfig1, libfreetype6, libdbus-1-3, libasound2t64 | libasound2, ffmpeg, pulseaudio-utils | pipewire-bin, xclip | wl-clipboard"

usage() {
  cat <<EOF
Usage: $(basename "$0") [options]

Builds dist/${PKG_NAME}_<version>_<arch>.deb.

Options:
  --skip-build        Reuse the existing release binary instead of running cargo
  --binary PATH       Package this binary (default: target/release/remoters)
  --arch ARCH         Debian architecture override (default: dpkg --print-architecture
                      or mapped from uname -m: amd64 / arm64)
  --output-dir DIR    Where to write the .deb (default: dist)
  -h, --help          Show this help
EOF
}

SKIP_BUILD=0
BIN_PATH=""
DEB_ARCH=""
OUTPUT_DIR="${REPO_ROOT}/dist"

while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1 ;;
    --binary) BIN_PATH="${2:?--binary needs a path}"; shift ;;
    --arch) DEB_ARCH="${2:?--arch needs an architecture}"; shift ;;
    --output-dir) OUTPUT_DIR="${2:?--output-dir needs a path}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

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

if [ -z "${DEB_ARCH}" ]; then
  if command -v dpkg >/dev/null 2>&1; then
    DEB_ARCH="$(dpkg --print-architecture)"
  else
    case "$(uname -m)" in
      x86_64|amd64) DEB_ARCH="amd64" ;;
      aarch64|arm64) DEB_ARCH="arm64" ;;
      armv7l) DEB_ARCH="armhf" ;;
      *) DEB_ARCH="$(uname -m)" ;;
    esac
  fi
fi

cd "${REPO_ROOT}"

if [ -z "${BIN_PATH}" ]; then
  BIN_PATH="${REPO_ROOT}/target/release/remoters"
  if [ "${SKIP_BUILD}" -eq 0 ]; then
    echo "==> Building remoters ${VERSION} (release)"
    cargo build --release --locked -p remoters
  fi
fi

if [ ! -f "${BIN_PATH}" ]; then
  echo "Release binary not found: ${BIN_PATH}" >&2
  echo "Build it with 'cargo build --release --locked -p remoters' or drop --skip-build." >&2
  exit 1
fi

mkdir -p "${OUTPUT_DIR}"
OUTPUT_DIR="$(cd "${OUTPUT_DIR}" && pwd)"
DEB_PATH="${OUTPUT_DIR}/${PKG_NAME}_${VERSION}_${DEB_ARCH}.deb"

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/remoters-deb.XXXXXX")"
PKG_ROOT="${WORK_DIR}/root"
trap 'rm -rf "${WORK_DIR}"' EXIT

mkdir -p \
  "${PKG_ROOT}/DEBIAN" \
  "${PKG_ROOT}/usr/bin" \
  "${PKG_ROOT}/usr/share/applications" \
  "${PKG_ROOT}/usr/share/doc/${PKG_NAME}"

install_file() {
  local mode="$1" src="$2" dst="$3"
  mkdir -p "$(dirname "${dst}")"
  cp -f "${src}" "${dst}"
  chmod "${mode}" "${dst}"
}

install_file 0755 "${BIN_PATH}" "${PKG_ROOT}/usr/bin/remoters"
install_file 0644 "${REPO_ROOT}/packaging/linux/remoters.desktop" "${PKG_ROOT}/usr/share/applications/remoters.desktop"
install_file 0644 "${REPO_ROOT}/packaging/linux/README.md" "${PKG_ROOT}/usr/share/doc/${PKG_NAME}/README.md"

ICONS_DIR="${REPO_ROOT}/packaging/icons"
SVG_INSTALLED=0
for svg_candidate in \
  "${ICONS_DIR}/hicolor/scalable/apps/remoters.svg" \
  "${ICONS_DIR}/remoters.svg"; do
  if [ -f "${svg_candidate}" ]; then
    install_file 0644 "${svg_candidate}" "${PKG_ROOT}/usr/share/icons/hicolor/scalable/apps/remoters.svg"
    SVG_INSTALLED=1
    break
  fi
done
if [ "${SVG_INSTALLED}" -eq 0 ]; then
  echo "note: scalable SVG icon not found under ${ICONS_DIR}; skipping scalable icon" >&2
fi

PNG_COUNT=0
for size in 16 24 32 48 64 128 256 512; do
  for png_candidate in \
    "${ICONS_DIR}/hicolor/${size}x${size}/apps/remoters.png" \
    "${ICONS_DIR}/remoters-${size}.png" \
    "${ICONS_DIR}/remoters_${size}.png" \
    "${ICONS_DIR}/icon-${size}.png" \
    "${ICONS_DIR}/${size}x${size}.png"; do
    if [ -f "${png_candidate}" ]; then
      install_file 0644 "${png_candidate}" "${PKG_ROOT}/usr/share/icons/hicolor/${size}x${size}/apps/remoters.png"
      PNG_COUNT=$((PNG_COUNT + 1))
      break
    fi
  done
done
if [ "${PNG_COUNT}" -eq 0 ]; then
  echo "note: no PNG icon sizes (16..512) found under ${ICONS_DIR}; skipping raster icons" >&2
fi

INSTALLED_SIZE_KB="$(du -sk "${PKG_ROOT}/usr" | awk '{print $1}')"

cat > "${PKG_ROOT}/DEBIAN/control" <<CONTROL
Package: ${PKG_NAME}
Version: ${VERSION}
Section: net
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: ${MAINTAINER}
Homepage: ${HOMEPAGE}
Installed-Size: ${INSTALLED_SIZE_KB}
Depends: ${DEPENDS}
Description: Low-latency cross-platform remote desktop client and host
 Remote.rs provides hardware-accelerated remote desktop streaming, audio
 forwarding, bidirectional clipboard sync, file transfer, virtual displays,
 and controller sharing over QUIC and WebRTC.
CONTROL
chmod 0644 "${PKG_ROOT}/DEBIAN/control"

cat > "${PKG_ROOT}/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
POSTINST
chmod 0755 "${PKG_ROOT}/DEBIAN/postinst"

cat > "${PKG_ROOT}/DEBIAN/postrm" <<'POSTRM'
#!/bin/sh
set -e

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
POSTRM
chmod 0755 "${PKG_ROOT}/DEBIAN/postrm"

rm -f "${DEB_PATH}"

if command -v dpkg-deb >/dev/null 2>&1; then
  echo "==> Building ${DEB_PATH} with dpkg-deb"
  dpkg-deb --build --root-owner-group "${PKG_ROOT}" "${DEB_PATH}"
else
  echo "==> Building ${DEB_PATH} with ar + tar fallback (dpkg-deb not found)"
  ARCHIVE_DIR="${WORK_DIR}/deb"
  mkdir -p "${ARCHIVE_DIR}"
  printf '2.0\n' > "${ARCHIVE_DIR}/debian-binary"

  tar_create_root() {
    local src_dir="$1" out_tar="$2"
    shift 2
    if tar --version 2>/dev/null | grep -qi 'GNU tar'; then
      tar --numeric-owner --owner=0 --group=0 -C "${src_dir}" -czf "${out_tar}" "$@"
    else
      # BSD tar (macOS)
      tar --uid 0 --gid 0 --uname root --gname root -C "${src_dir}" -czf "${out_tar}" "$@"
    fi
  }

  tar_create_root "${PKG_ROOT}/DEBIAN" "${ARCHIVE_DIR}/control.tar.gz" control postinst postrm
  (
    cd "${PKG_ROOT}"
    DATA_ENTRIES=()
    for d in usr; do
      [ -e "${d}" ] && DATA_ENTRIES+=("${d}")
    done
    tar_create_root "${PKG_ROOT}" "${ARCHIVE_DIR}/data.tar.gz" "${DATA_ENTRIES[@]}"
  )

  if command -v python3 >/dev/null 2>&1; then
    python3 - "${DEB_PATH}" "${ARCHIVE_DIR}/debian-binary" "${ARCHIVE_DIR}/control.tar.gz" "${ARCHIVE_DIR}/data.tar.gz" <<'PY'
import os, sys, time

out_path, *members = sys.argv[1:]
mtime = int(time.time())
with open(out_path, "wb") as out:
    out.write(b"!<arch>\n")
    for path in members:
        name = os.path.basename(path)
        data = open(path, "rb").read()
        header = (
            f"{name:<16}"
            f"{mtime:<12}"
            f"{0:<6}"
            f"{0:<6}"
            f"{100644:<8}"
            f"{len(data):<10}"
            "`\n"
        ).encode("ascii")
        assert len(header) == 60
        out.write(header)
        out.write(data)
        if len(data) % 2 == 1:
            out.write(b"\n")
PY
  elif command -v ar >/dev/null 2>&1; then
    (
      cd "${ARCHIVE_DIR}"
      ar -rcS "${DEB_PATH}" debian-binary control.tar.gz data.tar.gz 2>/dev/null ||
        ar -rc "${DEB_PATH}" debian-binary control.tar.gz data.tar.gz
    )
  else
    echo "Neither dpkg-deb, python3, nor ar is available to assemble ${DEB_PATH}" >&2
    exit 1
  fi
fi

sha256_file() {
  local path="$1"
  local dir base
  dir="$(dirname "${path}")"
  base="$(basename "${path}")"
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "${dir}" && sha256sum "${base}" > "${base}.sha256")
  elif command -v shasum >/dev/null 2>&1; then
    (cd "${dir}" && shasum -a 256 "${base}" > "${base}.sha256")
  fi
}
sha256_file "${DEB_PATH}"

echo "==> Built ${DEB_PATH}"
if command -v dpkg-deb >/dev/null 2>&1; then
  dpkg-deb --info "${DEB_PATH}"
fi
