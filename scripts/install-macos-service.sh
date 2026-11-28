#!/usr/bin/env bash
set -euo pipefail

# Installs or uninstalls the system-level Remote.rs macOS service:
#   - /Library/LaunchDaemons/com.remoters.daemon.plist (root coordinator)
#   - /Library/LaunchAgents/com.remoters.agent.plist   (LoginWindow + Aqua sessions)
#   - /Library/Application Support/remoters/service.json
#
# Must be run with sudo so system launchd domains and /Library paths can be configured.

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

DAEMON_LABEL="com.remoters.daemon"
AGENT_LABEL="com.remoters.agent"
DAEMON_PLIST="/Library/LaunchDaemons/${DAEMON_LABEL}.plist"
AGENT_PLIST="/Library/LaunchAgents/${AGENT_LABEL}.plist"
SHARED_CONFIG_DIR="/Library/Application Support/remoters"
SERVICE_CONFIG="${SHARED_CONFIG_DIR}/service.json"
SOCKET_PATH="/var/run/remoters-daemon.sock"
LOG_DIR="/Library/Logs/remoters"
APP_BUNDLE="/Applications/Remote.rs.app"
APP_BIN="${APP_BUNDLE}/Contents/MacOS/remoters"

BIND_ADDR=""
DISPLAY_MODE="virtual"
ACCOUNT_SERVER=""
BINARY_PATH="${REPO_ROOT}/target/release/remoters"
UNINSTALL=0

usage() {
  cat <<EOF
Usage: sudo $(basename "$0") [options]

Options:
  --bind ADDR            Bind IP or IP:PORT (e.g. 100.64.0.11:47821)
  --display MODE         primary | virtual (default: virtual)
  --account-server URL   Account server URL (e.g. http://100.64.0.10:8787)
  --binary PATH          Path to compiled remoters binary
  --uninstall            Unload and remove system LaunchDaemon & LaunchAgent
  -h, --help             Show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --bind) BIND_ADDR="${2:?--bind requires a value}"; shift ;;
    --display) DISPLAY_MODE="${2:?--display requires a value}"; shift ;;
    --account-server) ACCOUNT_SERVER="${2:?--account-server requires a value}"; shift ;;
    --binary) BINARY_PATH="${2:?--binary requires a value}"; shift ;;
    --uninstall) UNINSTALL=1 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

if [ "$(uname -s)" != "Darwin" ]; then
  echo "install-macos-service.sh must run on macOS." >&2
  exit 1
fi

if [ "$(id -u)" -ne 0 ]; then
  echo "Please run with sudo: sudo bash $0 ..." >&2
  exit 1
fi

CONSOLE_USER="${SUDO_USER:-$(stat -f '%Su' /dev/console || true)}"
CONSOLE_UID=""
CONSOLE_HOME=""
if [ -n "${CONSOLE_USER}" ] && [ "${CONSOLE_USER}" != "root" ] && [ "${CONSOLE_USER}" != "loginwindow" ]; then
  CONSOLE_UID="$(id -u "${CONSOLE_USER}" 2>/dev/null || true)"
  CONSOLE_HOME="$(dscl . -read "/Users/${CONSOLE_USER}" NFSHomeDirectory 2>/dev/null | awk '{print $2}' || true)"
fi

unload_services() {
  launchctl bootout "system/${DAEMON_LABEL}" 2>/dev/null || true
  launchctl bootout "loginwindow/${AGENT_LABEL}" 2>/dev/null || true
  if [ -n "${CONSOLE_UID}" ]; then
    launchctl bootout "gui/${CONSOLE_UID}/${AGENT_LABEL}" 2>/dev/null || true
    launchctl bootout "gui/${CONSOLE_UID}/com.remoters.host" 2>/dev/null || true
  fi
  rm -f "${SOCKET_PATH}"
}

if [ "${UNINSTALL}" -eq 1 ]; then
  echo "==> Uninstalling Remote.rs macOS system service"
  unload_services
  rm -f "${DAEMON_PLIST}" "${AGENT_PLIST}"
  echo "==> Removed ${DAEMON_PLIST} and ${AGENT_PLIST}"
  exit 0
fi

if [ ! -x "${BINARY_PATH}" ]; then
  echo "Compiled binary not found or not executable: ${BINARY_PATH}" >&2
  exit 1
fi

unload_services

if [ -n "${CONSOLE_HOME}" ] && [ -f "${CONSOLE_HOME}/Library/LaunchAgents/com.remoters.host.plist" ]; then
  echo "==> Disabling legacy per-user Aqua agent com.remoters.host.plist"
  rm -f "${CONSOLE_HOME}/Library/LaunchAgents/com.remoters.host.plist"
fi

echo "==> Packaging and signing ${APP_BUNDLE}"
if [ -n "${CONSOLE_USER}" ] && [ "${CONSOLE_USER}" != "root" ]; then
  su - "${CONSOLE_USER}" -c "bash '${SCRIPT_DIR}/package-macos-app.sh' '${BINARY_PATH}' '${APP_BUNDLE}' '${REPO_ROOT}/packaging/icons/remoters.icns'"
else
  bash "${SCRIPT_DIR}/package-macos-app.sh" "${BINARY_PATH}" "${APP_BUNDLE}" "${REPO_ROOT}/packaging/icons/remoters.icns"
fi
chmod -R a+rX "${APP_BUNDLE}"

mkdir -p "${SHARED_CONFIG_DIR}" "${LOG_DIR}"
chown root:staff "${SHARED_CONFIG_DIR}" "${LOG_DIR}"
chmod 770 "${SHARED_CONFIG_DIR}"
chmod 775 "${LOG_DIR}"
touch "${LOG_DIR}/agent.log"
chown root:staff "${LOG_DIR}/agent.log"
chmod 664 "${LOG_DIR}/agent.log"

if [ -n "${CONSOLE_HOME}" ]; then
  USER_ACCOUNT_JSON="${CONSOLE_HOME}/Library/Application Support/remoters/account.json"
  if [ ! -f "${SHARED_CONFIG_DIR}/account.json" ] && [ -f "${USER_ACCOUNT_JSON}" ]; then
    echo "==> Migrating account identity from ${USER_ACCOUNT_JSON} to ${SHARED_CONFIG_DIR}/account.json"
    cp -f "${USER_ACCOUNT_JSON}" "${SHARED_CONFIG_DIR}/account.json"
  fi
  USER_LOCALE="${CONSOLE_HOME}/Library/Application Support/remoters/locale"
  if [ ! -f "${SHARED_CONFIG_DIR}/locale" ] && [ -f "${USER_LOCALE}" ]; then
    cp -f "${USER_LOCALE}" "${SHARED_CONFIG_DIR}/locale"
  fi
fi

if [ -f "${SHARED_CONFIG_DIR}/account.json" ]; then
  chown root:staff "${SHARED_CONFIG_DIR}/account.json"
  chmod 660 "${SHARED_CONFIG_DIR}/account.json"
fi

python3 - "${SERVICE_CONFIG}" "${BIND_ADDR}" "${DISPLAY_MODE}" "${ACCOUNT_SERVER}" "${SHARED_CONFIG_DIR}" <<'PY'
import json, sys
out_path, bind_addr, display_mode, account_server, shared_dir = sys.argv[1:]
cfg = {
    "display": display_mode or "virtual",
    "invite_file": f"{shared_dir}/invite.txt",
    "config_dir": shared_dir,
}
if bind_addr:
    cfg["bind"] = bind_addr
if account_server:
    cfg["account_server"] = account_server
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(cfg, f, indent=2)
    f.write("\n")
PY
chown root:staff "${SERVICE_CONFIG}"
chmod 644 "${SERVICE_CONFIG}"

cat > "${DAEMON_PLIST}" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>${DAEMON_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>${APP_BIN}</string>
    <string>--macos-daemon</string>
    <string>--config-dir</string>
    <string>${SHARED_CONFIG_DIR}</string>
    <string>--service-socket</string>
    <string>${SOCKET_PATH}</string>
    <string>--service-config</string>
    <string>${SERVICE_CONFIG}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>${LOG_DIR}/daemon.log</string>
  <key>StandardErrorPath</key>
  <string>${LOG_DIR}/daemon.log</string>
</dict>
</plist>
PLIST
chown root:wheel "${DAEMON_PLIST}"
chmod 644 "${DAEMON_PLIST}"

cat > "${AGENT_PLIST}" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>${AGENT_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>${APP_BIN}</string>
    <string>--macos-agent</string>
    <string>--config-dir</string>
    <string>${SHARED_CONFIG_DIR}</string>
    <string>--service-socket</string>
    <string>${SOCKET_PATH}</string>
  </array>
  <key>LimitLoadToSessionType</key>
  <array>
    <string>LoginWindow</string>
    <string>Aqua</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>${LOG_DIR}/agent.log</string>
  <key>StandardErrorPath</key>
  <string>${LOG_DIR}/agent.log</string>
</dict>
</plist>
PLIST
chown root:wheel "${AGENT_PLIST}"
chmod 644 "${AGENT_PLIST}"

echo "==> Bootstrapping ${DAEMON_LABEL} and ${AGENT_LABEL}"
launchctl bootstrap system "${DAEMON_PLIST}"
launchctl kickstart -k "system/${DAEMON_LABEL}"
launchctl bootstrap loginwindow "${AGENT_PLIST}" 2>/dev/null || true
if [ -n "${CONSOLE_UID}" ]; then
  launchctl bootstrap "gui/${CONSOLE_UID}" "${AGENT_PLIST}" 2>/dev/null || true
  launchctl kickstart -k "gui/${CONSOLE_UID}/${AGENT_LABEL}" 2>/dev/null || true
fi

echo "==> Installed macOS system service."
echo "Note: Grant Screen Recording & Accessibility to ${APP_BUNDLE} in System Settings -> Privacy & Security if prompted."
