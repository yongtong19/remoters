#!/usr/bin/env bash
set -euo pipefail

# Builds the Rust JNI libraries with cargo-ndk, assembles the Android APK with
# Gradle, copies a versioned APK into dist/, and optionally installs it via adb.

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
ANDROID_DIR="${REPO_ROOT}/android"

usage() {
  cat <<EOF
Usage: $(basename "$0") [options]

Builds dist/Remote.rs-<version>-android.apk (or -debug.apk).

Options:
  --release         Build a release APK (default: debug, or release when
                    REMOTERS_ANDROID_KEYSTORE or ANDROID_KEYSTORE is set)
  --debug           Force a debug APK
  --skip-rust       Skip cargo-ndk and reuse existing jniLibs/*.so
  --abi-arm64-only  Build only arm64-v8a (faster local device iteration)
  --install         Install the resulting APK with 'adb install -r'
  --serial ID       Target adb device serial (passed to 'adb -s <ID>')
  --output-dir DIR  Where to copy the APK (default: dist)
  -h, --help        Show this help
EOF
}

BUILD_MODE=""
SKIP_RUST=0
ARM64_ONLY=0
INSTALL_APK=0
ADB_SERIAL=""
OUTPUT_DIR="${REPO_ROOT}/dist"

while [ $# -gt 0 ]; do
  case "$1" in
    --release) BUILD_MODE="release" ;;
    --debug) BUILD_MODE="debug" ;;
    --skip-rust) SKIP_RUST=1 ;;
    --abi-arm64-only) ARM64_ONLY=1 ;;
    --install) INSTALL_APK=1 ;;
    --serial) ADB_SERIAL="${2:?--serial needs a device ID}"; shift ;;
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

# Locate Android SDK and NDK 27.3.13750724 (from android/app/build.gradle.kts).
REQUIRED_NDK="27.3.13750724"
SDK_DIR="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
if [ -z "${SDK_DIR}" ]; then
  for candidate in "$HOME/Library/Android/sdk" "$HOME/Android/Sdk" "/usr/local/lib/android/sdk"; do
    if [ -d "${candidate}" ]; then
      SDK_DIR="${candidate}"
      break
    fi
  done
fi
if [ -z "${SDK_DIR}" ] || [ ! -d "${SDK_DIR}" ]; then
  echo "Android SDK not found. Set ANDROID_HOME or ANDROID_SDK_ROOT." >&2
  exit 1
fi
export ANDROID_HOME="${SDK_DIR}"
export ANDROID_SDK_ROOT="${SDK_DIR}"

NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [ -z "${NDK_DIR}" ] || [ ! -d "${NDK_DIR}" ]; then
  if [ -d "${SDK_DIR}/ndk/${REQUIRED_NDK}" ]; then
    NDK_DIR="${SDK_DIR}/ndk/${REQUIRED_NDK}"
  else
    NDK_DIR="$(ls -d "${SDK_DIR}/ndk/"* 2>/dev/null | sort -V | tail -n 1 || true)"
  fi
fi
if [ -z "${NDK_DIR}" ] || [ ! -d "${NDK_DIR}" ]; then
  echo "Android NDK not found under ${SDK_DIR}/ndk. Install NDK ${REQUIRED_NDK}." >&2
  exit 1
fi
export ANDROID_NDK_HOME="${NDK_DIR}"
export ANDROID_NDK_ROOT="${NDK_DIR}"

KEYSTORE_PATH="${REMOTERS_ANDROID_KEYSTORE:-${ANDROID_KEYSTORE:-}}"
if [ -z "${BUILD_MODE}" ]; then
  if [ -n "${KEYSTORE_PATH}" ]; then
    BUILD_MODE="release"
  else
    BUILD_MODE="debug"
  fi
fi

if [ "${SKIP_RUST}" -eq 0 ]; then
  if ! command -v cargo-ndk >/dev/null 2>&1; then
    echo "cargo-ndk not found. Install it with: cargo install cargo-ndk" >&2
    exit 1
  fi
  ABI_ARGS=(-t arm64-v8a)
  if [ "${ARM64_ONLY}" -eq 0 ]; then
    ABI_ARGS+=(-t armeabi-v7a)
  fi
  echo "==> Building remoters-android-ffi (${ABI_ARGS[*]}) with NDK ${NDK_DIR}"
  (
    cd "${REPO_ROOT}"
    cargo ndk "${ABI_ARGS[@]}" -o "${ANDROID_DIR}/app/src/main/jniLibs" build --release --locked -p remoters-android-ffi
  )
fi

if [ ! -f "${ANDROID_DIR}/app/src/main/jniLibs/arm64-v8a/libremoters_android_ffi.so" ]; then
  echo "JNI library missing under android/app/src/main/jniLibs/arm64-v8a/." >&2
  exit 1
fi

if [ ! -x "${ANDROID_DIR}/gradlew" ]; then
  chmod +x "${ANDROID_DIR}/gradlew"
fi

if [ "${BUILD_MODE}" = "release" ]; then
  GRADLE_TASK="assembleRelease"
  GRADLE_OUT_DIR="${ANDROID_DIR}/app/build/outputs/apk/release"
  OUT_APK_NAME="Remote.rs-${VERSION}-android.apk"
else
  GRADLE_TASK="assembleDebug"
  GRADLE_OUT_DIR="${ANDROID_DIR}/app/build/outputs/apk/debug"
  OUT_APK_NAME="Remote.rs-${VERSION}-android-debug.apk"
fi

echo "==> Running Gradle ${GRADLE_TASK}"
(
  cd "${ANDROID_DIR}"
  ./gradlew "${GRADLE_TASK}" --no-daemon
)

BUILT_APK=""
for candidate in \
  "${GRADLE_OUT_DIR}/app-${BUILD_MODE}.apk" \
  "${GRADLE_OUT_DIR}/app-${BUILD_MODE}-unsigned.apk"; do
  if [ -f "${candidate}" ]; then
    BUILT_APK="${candidate}"
    break
  fi
done
if [ -z "${BUILT_APK}" ]; then
  BUILT_APK="$(find "${GRADLE_OUT_DIR}" -maxdepth 1 -name '*.apk' | head -n 1 || true)"
fi
if [ -z "${BUILT_APK}" ] || [ ! -f "${BUILT_APK}" ]; then
  echo "Gradle succeeded but no APK was found under ${GRADLE_OUT_DIR}" >&2
  exit 1
fi

# Sign release APK with apksigner if signing credentials were supplied and Gradle produced an unsigned APK.
if [ "${BUILD_MODE}" = "release" ] && [ -n "${KEYSTORE_PATH}" ] && [[ "${BUILT_APK}" == *-unsigned.apk ]]; then
  APKSIGNER="$(ls -d "${SDK_DIR}/build-tools/"*/apksigner 2>/dev/null | sort -V | tail -n 1 || true)"
  if [ -z "${APKSIGNER}" ]; then
    echo "apksigner not found in ${SDK_DIR}/build-tools; cannot sign ${BUILT_APK}" >&2
    exit 1
  fi
  KEY_ALIAS="${REMOTERS_ANDROID_KEY_ALIAS:-${ANDROID_KEY_ALIAS:-remoters}}"
  KEYSTORE_PASS="${REMOTERS_ANDROID_KEYSTORE_PASS:-${ANDROID_KEYSTORE_PASS:-}}"
  KEY_PASS="${REMOTERS_ANDROID_KEY_PASS:-${ANDROID_KEY_PASS:-${KEYSTORE_PASS}}}"
  SIGNED_APK="${BUILT_APK%-unsigned.apk}.apk"
  SIGN_ARGS=(sign --ks "${KEYSTORE_PATH}" --ks-key-alias "${KEY_ALIAS}" --out "${SIGNED_APK}")
  if [ -n "${KEYSTORE_PASS}" ]; then
    SIGN_ARGS+=(--ks-pass "pass:${KEYSTORE_PASS}")
  fi
  if [ -n "${KEY_PASS}" ]; then
    SIGN_ARGS+=(--key-pass "pass:${KEY_PASS}")
  fi
  echo "==> Signing release APK with apksigner"
  "${APKSIGNER}" "${SIGN_ARGS[@]}" "${BUILT_APK}"
  BUILT_APK="${SIGNED_APK}"
fi

mkdir -p "${OUTPUT_DIR}"
OUTPUT_DIR="$(cd "${OUTPUT_DIR}" && pwd)"
OUT_APK="${OUTPUT_DIR}/${OUT_APK_NAME}"
cp -f "${BUILT_APK}" "${OUT_APK}"

if command -v shasum >/dev/null 2>&1; then
  (cd "${OUTPUT_DIR}" && shasum -a 256 "$(basename "${OUT_APK}")" > "$(basename "${OUT_APK}").sha256")
elif command -v sha256sum >/dev/null 2>&1; then
  (cd "${OUTPUT_DIR}" && sha256sum "$(basename "${OUT_APK}")" > "$(basename "${OUT_APK}").sha256")
fi

echo "==> Built ${OUT_APK} ($(du -h "${OUT_APK}" | awk '{print $1}'))"

if [ "${INSTALL_APK}" -eq 1 ]; then
  ADB_BIN="$(command -v adb || echo "${SDK_DIR}/platform-tools/adb")"
  if [ ! -x "${ADB_BIN}" ]; then
    echo "adb not found; install Android Platform-Tools or drop --install." >&2
    exit 1
  fi
  ADB_CMD=("${ADB_BIN}")
  if [ -n "${ADB_SERIAL}" ]; then
    ADB_CMD+=(-s "${ADB_SERIAL}")
  else
    DEVICE_COUNT="$("${ADB_BIN}" devices | awk 'NR>1 && $2=="device" {count++} END {print count+0}')"
    if [ "${DEVICE_COUNT}" -eq 0 ]; then
      echo "No online adb devices found. Connect a device with USB debugging enabled or pass --serial <id>." >&2
      exit 1
    elif [ "${DEVICE_COUNT}" -gt 1 ]; then
      echo "Multiple adb devices connected; pass --serial <id>:" >&2
      "${ADB_BIN}" devices -l >&2
      exit 1
    fi
  fi
  echo "==> Installing onto Android device (${ADB_CMD[*]})"
  "${ADB_CMD[@]}" install -r "${OUT_APK}"
fi
