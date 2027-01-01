#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="$(cd "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
FRAMELINE="${BIN_DIR}/frameline"
FRAMELINED="${BIN_DIR}/framelined"
[[ -x "${FRAMELINE}" ]] || FRAMELINE="$(command -v frameline || true)"
[[ -x "${FRAMELINED}" ]] || FRAMELINED="$(command -v framelined || true)"

SYSTEM_INSTALLER="/usr/local/libexec/frameline/install-system.sh"
STATE_DIR="${XDG_STATE_HOME:-${HOME}/.local/state}/frameline"
LOG_FILE="${STATE_DIR}/framelined.log"
SOCKET="${XDG_RUNTIME_DIR:-/run/user/$UID}/frameline.sock"
umask 077
install -d -m 0700 -- "$STATE_DIR"

xml_escape() {
  printf '%s' "$1" | sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g'
}

notify() {
  local title="$1" body="$2"
  if (( QUIET )); then return; fi
  if command -v notify-send >/dev/null 2>&1 && [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
    notify-send -a "Frameline" -i frameline "${title}" "$(xml_escape "$body")" || true
  fi
}

show_msg() {
  local title="$1" body="$2"
  if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" && "${QUIET}" == 0 ]]; then
    if printf '%s\n' "$body" | "$BIN_DIR/frameline-ui" --message "$title"; then
      return
    fi
  fi
  printf '%s\n%s\n' "$title" "$body" >&2
}

ensure_daemon() {
  if [[ ! -x "$FRAMELINE" ]]; then
    show_msg "Frameline" "frameline binary not found. Re-run install.sh."
    exit 1
  fi
  if "${FRAMELINE}" status --json >/dev/null 2>&1; then
    return 0
  fi
  if [[ -z "${FRAMELINED}" || ! -x "${FRAMELINED}" ]]; then
    show_msg "Frameline" "framelined binary not found. Re-run install.sh."
    exit 1
  fi
  nohup setsid "${FRAMELINED}" >"${LOG_FILE}" 2>&1 </dev/null &
  for _ in {1..20}; do
    sleep 0.25
    if "${FRAMELINE}" status --json >/dev/null 2>&1; then
      return 0
    fi
  done
  show_msg "Frameline failed to start" "No response after 5 seconds. Check $LOG_FILE."
  exit 1
}

trusted_installer() {
  local path mode mask group
  for path in / /usr /usr/local /usr/local/libexec /usr/local/libexec/frameline "$SYSTEM_INSTALLER"; do
    [[ ! -L "$path" ]] || return 1
    [[ $(stat -c %u -- "$path" 2>/dev/null) == 0 ]] || return 1
    mode="$(stat -c %a -- "$path")" || return 1
    mask=022
    if [[ "$path" == /usr/local ]]; then
      # Match the Debian staff exception in install-system.sh only here.
      group="$(stat -c %G -- "$path")" || return 1
      [[ "$group" == root || "$group" == staff ]] || return 1
      mask=002
    fi
    (( (8#$mode & mask) == 0 )) || return 1
  done
  [[ -f "$SYSTEM_INSTALLER" && -x "$SYSTEM_INSTALLER" ]]
}

run_system_setup() {
  local PATH='/usr/sbin:/usr/bin:/sbin:/bin'
  if ! trusted_installer; then
    show_msg "Administrator setup required" "Missing or unsafe helper at $SYSTEM_INSTALLER. Ask an administrator to review a trusted Frameline release and run sudo ./packaging/install-system.sh from its top-level directory. Then retry setup."
    return 1
  fi
  local out="" rc=0
  if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v pkexec >/dev/null 2>&1; then
    out="$(pkexec "${SYSTEM_INSTALLER}" 2>&1)" || rc=$?
  elif [[ -t 0 ]] && command -v sudo >/dev/null 2>&1; then
    sudo "${SYSTEM_INSTALLER}" || rc=$?
    out="See terminal output for details."
  else
    show_msg "Frameline" "Run sudo ${SYSTEM_INSTALLER} in a terminal."
    return 1
  fi

  if [[ "${rc}" -eq 0 ]]; then
    notify "V4L2 & USB Rule Enabled" "Discord/V4L2 loopback (/dev/video*) and GoPro USB rule are active."
    show_msg "V4L2 & USB Setup Complete" "${out}"
  elif [[ "${rc}" -eq 126 || "${rc}" -eq 127 ]]; then
    show_msg "Setup canceled or unavailable" "${out:-Authorization was canceled.}"
  else
    show_msg "V4L2 & USB Setup Failed (exit ${rc})" "${out}"
  fi
  return "${rc}"
}

stop_daemon() {
  local cli="$FRAMELINE" error
  [[ -S "$SOCKET" ]] || return 0
  if [[ ! -x "$cli" ]]; then
    show_msg "Frameline" "frameline binary not found. Re-run install.sh."
    return 1
  fi
  "$cli" status --json >/dev/null 2>&1 || return 0
  if ! error="$("$cli" stop 2>&1)"; then
    show_msg "Could not stop framelined" "${error:-Check $LOG_FILE for details.}"
    return 1
  fi
  for _ in {1..50}; do
    sleep 0.1
    if [[ ! -S "$SOCKET" ]] || ! "$cli" status --json >/dev/null 2>&1; then
      return 0
    fi
  done
  show_msg "Frameline" "Daemon did not stop after 5 seconds. Check $LOG_FILE."
  return 1
}

restart_daemon() {
  stop_daemon || return 1
  ensure_daemon
  notify "GoPro Webcam" "Daemon restarted."
}

apply_setting() {
  local success="$1" error
  shift
  if ! error="$("$FRAMELINE" "$@" 2>&1)"; then
    show_msg "Frameline command failed" "${error:-Check $LOG_FILE for details.}"
    return 1
  fi
  notify "GoPro Webcam" "$success"
}

set_privacy() {
  ensure_daemon
  apply_setting "Privacy shutter $1." privacy "$1"
}

# Interactive desktop actions report errors in Nuski. The panel captures
# output from its own background jobs and displays it in the existing window.
QUIET=0
if [[ "${1:-}" == --quiet ]]; then
  QUIET=1
  shift
fi

case "${1:-}" in
  --start) ensure_daemon ;;
  --privacy-on|--privacy-off) set_privacy "${1#--privacy-}" ;;
  --enable-system) run_system_setup ;;
  --restart) restart_daemon ;;
  --stop)
    stop_daemon
    notify "GoPro Webcam" "Camera daemon stopped."
    ;;
  --status)
    ensure_daemon
    "$FRAMELINE" status
    echo
    "$FRAMELINE" doctor || true
    ;;
  *) echo "Unknown service action" >&2; exit 2 ;;
esac
