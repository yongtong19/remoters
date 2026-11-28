#!/usr/bin/env bash
set -euo pipefail

# Installs or uninstalls the Remote.rs Linux systemd background service:
#   - User scope (default when non-root and systemd --user is active):
#       ~/.config/systemd/user/remoters.service
#       ~/.config/remoters/service.json
#       IPC socket: $XDG_RUNTIME_DIR/remoters-service.sock
#   - System scope (default when root, or with --system):
#       /etc/systemd/system/remoters.service
#       /etc/remoters/service.json
#       IPC socket: /run/remoters/service.sock

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

SCOPE="auto"
BIND_ADDR=""
DISPLAY_MODE="primary"
ACCOUNT_SERVER=""
BINARY_PATH=""
TARGET_USER=""
UNINSTALL=0

usage() {
  cat <<EOF
Usage: $(basename "$0") [options]

Options:
  --user                 Install/uninstall as systemd --user service (no root needed)
  --system               Install/uninstall as system-wide /etc/systemd/system service (requires root)
  --bind ADDR            Bind IP or IP:PORT (e.g. 100.64.0.12:47821)
  --display MODE         primary | virtual (default: primary)
  --account-server URL   Account server URL (e.g. http://100.64.0.10:8787)
  --binary PATH          Path to compiled remoters binary
  --user-name USER       Desktop user to run system service as (with --system)
  --uninstall            Disable and remove the systemd service
  -h, --help             Show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --user) SCOPE="user" ;;
    --system) SCOPE="system" ;;
    --bind) BIND_ADDR="${2:?--bind requires a value}"; shift ;;
    --display) DISPLAY_MODE="${2:?--display requires a value}"; shift ;;
    --account-server) ACCOUNT_SERVER="${2:?--account-server requires a value}"; shift ;;
    --binary) BINARY_PATH="${2:?--binary requires a value}"; shift ;;
    --user-name) TARGET_USER="${2:?--user-name requires a value}"; shift ;;
    --uninstall) UNINSTALL=1 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

if [ "$(uname -s)" != "Linux" ]; then
  echo "install-linux-service.sh must run on Linux." >&2
  exit 1
fi

if [ "${SCOPE}" = "auto" ]; then
  if [ "$(id -u)" -eq 0 ]; then
    SCOPE="system"
  else
    SCOPE="user"
  fi
fi

if [ "${SCOPE}" = "system" ] && [ "$(id -u)" -ne 0 ]; then
  echo "System service installation requires root privileges. Re-run with sudo or use --user." >&2
  exit 1
fi

if [ "${SCOPE}" = "user" ] && [ "$(id -u)" -eq 0 ]; then
  echo "Run without sudo when installing a --user systemd service." >&2
  exit 1
fi

if [ -z "${BINARY_PATH}" ]; then
  if [ -x "${REPO_ROOT}/target/release/remoters" ]; then
    BINARY_PATH="${REPO_ROOT}/target/release/remoters"
  elif [ -x "/usr/bin/remoters" ]; then
    BINARY_PATH="/usr/bin/remoters"
  elif command -v remoters >/dev/null 2>&1; then
    BINARY_PATH="$(command -v remoters)"
  fi
fi

if [ -z "${BINARY_PATH}" ] || [ ! -x "${BINARY_PATH}" ]; then
  echo "Compiled remoters binary not found or not executable: ${BINARY_PATH:-<none>}" >&2
  exit 1
fi

if [ "${UNINSTALL}" -eq 1 ]; then
  echo "==> Uninstalling Remote.rs Linux ${SCOPE} service"
  "${BINARY_PATH}" --linux-uninstall-service
  echo "==> Uninstalled Remote.rs Linux ${SCOPE} service."
  exit 0
fi

TMP_CFG="$(mktemp "${TMPDIR:-/tmp}/remoters-linux-service.XXXXXX.json")"
trap 'rm -f "${TMP_CFG}"' EXIT

python3 - "${TMP_CFG}" "${BIND_ADDR}" "${DISPLAY_MODE}" "${ACCOUNT_SERVER}" <<'PY'
import json, sys
out_path, bind_addr, display_mode, account_server = sys.argv[1:]
cfg = {
    "display": display_mode or "primary",
}
if bind_addr:
    cfg["bind"] = bind_addr
if account_server:
    cfg["account_server"] = account_server
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(cfg, f, indent=2)
    f.write("\n")
PY

ARGS=("--linux-install-service" "--service-config" "${TMP_CFG}")
if [ "${SCOPE}" = "system" ] && [ -n "${TARGET_USER}" ]; then
  ARGS+=("--user" "${TARGET_USER}")
fi

echo "==> Installing Remote.rs Linux ${SCOPE} service using ${BINARY_PATH}"
"${BINARY_PATH}" "${ARGS[@]}"

if [ "${SCOPE}" = "user" ]; then
  echo "==> Status (user):"
  systemctl --user --no-pager status remoters.service || true
else
  echo "==> Status (system):"
  systemctl --no-pager status remoters.service || true
fi
