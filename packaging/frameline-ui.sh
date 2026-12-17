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

have_gui() {
  [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && (command -v kdialog >/dev/null 2>&1 || command -v zenity >/dev/null 2>&1)
}

notify() {
  local title="$1" body="$2"
  if command -v notify-send >/dev/null 2>&1 && [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
    notify-send -a "Frameline" -i frameline "${title}" "$(xml_escape "$body")" || true
  fi
}

show_msg() {
  local title="$1" body="$2"
  if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v kdialog >/dev/null 2>&1; then
    kdialog --title "${title}" --msgbox "<pre>$(xml_escape "$body")</pre>" || true
  elif [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v zenity >/dev/null 2>&1; then
    zenity --info --title="${title}" --no-markup --text="${body}" --width=540 || true
  else
    printf '=== %s ===\n%s\n' "${title}" "${body}"
  fi
}

show_text() {
  local title="$1" body="$2"
  if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v kdialog >/dev/null 2>&1; then
    (
      tmp="$(mktemp -- "$STATE_DIR/diagnostics.XXXXXXXX")" || exit 1
      trap 'rm -f -- "$tmp"' EXIT
      printf '%s\n' "${body}" >"${tmp}"
      kdialog --title "${title}" --textbox "${tmp}" 680 440 || true
    )
  elif [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v zenity >/dev/null 2>&1; then
    printf '%s\n' "${body}" | zenity --text-info --title="${title}" --width=680 --height=440 --font="monospace 10" || true
  else
    printf '=== %s ===\n%s\n' "${title}" "${body}"
  fi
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
    show_text "V4L2 & USB Setup Complete" "${out}"
  elif [[ "${rc}" -eq 126 || "${rc}" -eq 127 ]]; then
    show_text "Setup canceled or unavailable" "${out:-Authorization was canceled.}"
  else
    show_text "V4L2 & USB Setup Failed (exit ${rc})" "${out}"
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

case "${1:-}" in
  --privacy-on|--privacy-off)
    set_privacy "${1#--privacy-}"
    exit 0
    ;;
  --enable-system)
    run_system_setup
    exit $?
    ;;
  --restart)
    restart_daemon
    exit 0
    ;;
  --stop)
    stop_daemon
    notify "GoPro Webcam" "Camera daemon stopped."
    exit 0
    ;;
  "") ;;
  *) show_msg "Frameline" "Unknown option: $1"; exit 2 ;;
esac

ensure_daemon

if ! have_gui; then
  "${FRAMELINE}" status
  echo ""
  "${FRAMELINE}" doctor || true
  exit 0
fi

format_status() {
  command -v python3 >/dev/null 2>&1 || return 1
  python3 - "$1" <<'PY'
import json, sys
try:
    s = json.loads(sys.argv[1])
    s = s.get("status") or s
    if not isinstance(s.get("privacy"), bool):
        sys.exit(1)
    t = s.get("telemetry") or {}
    st = s.get("stats") or {}
    grade = s.get("grade") or {}
    model = t.get("model_name") or "No GoPro detected (plug in & power on)"
    bat = f"{t['battery_percent']}%" if t.get("battery_percent") is not None else "—"
    priv = "ON" if s.get("privacy") else "OFF"
    always = "ON" if s.get("always_on") else "On-Demand"
    mirror = "ON" if grade.get("mirror") else "OFF"
    zoom = grade.get("zoom") or 1.0
    fps = st.get("fps") or 0.0
    p50 = st.get("decode_grade_p50_ms") or 0.0
    print(
        f"Camera: {model} (Battery: {bat})\n"
        f"State: {s.get('camera_state')} / Output: {s.get('output_state')} | Mode: {always}\n"
        f"Pipeline: {s.get('backend')} | FPS: {fps:.1f} | p50: {p50:.1f} ms\n"
        f"Consumers: PipeWire={s.get('pipewire_consumers',0)} OBS={s.get('obs_plugin_consumers',0)} V4L2={s.get('v4l2_consumers',0)}\n"
        f"Privacy: {priv} | Zoom: {zoom:.2f}x | Mirror: {mirror}"
    )
except (ValueError, TypeError, KeyError, AttributeError, OverflowError, RecursionError):
    sys.exit(1)
PY
}

actions=(
  privacy-on  "Close Privacy Shutter"
  privacy-off "Open Privacy Shutter"
  studio      "Preset: Studio Crisp (1.0x, Deband + CAS)"
  zoom        "Preset: Close Framing (1.2x Zoom)"
  mirror-on   "Enable Horizontal Mirror Flip"
  mirror-off  "Disable Horizontal Mirror Flip"
  always-on   "Use Always-On Streaming"
  always-off  "Use On-Demand Streaming"
  doctor      "View Full Status & Diagnostics"
  system      "Enable V4L2 (Discord) & USB Rule"
  restart     "Restart Daemon"
  stop        "Stop Camera & Quit Daemon"
)

while true; do
  if ! STATUS_JSON="$("$FRAMELINE" status --json 2>/dev/null)" || ! SUMMARY="$(format_status "$STATUS_JSON")"; then
    SUMMARY="$("$FRAMELINE" status 2>&1)" || SUMMARY="Daemon unreachable. Check $LOG_FILE."
  fi
  if command -v kdialog >/dev/null 2>&1; then
    CHOICE="$(kdialog --title "Frameline" --menu "<pre>$(xml_escape "$SUMMARY")</pre>" "${actions[@]}")" || break
  else
    CHOICE="$(zenity --list --title="Frameline" --text="$(xml_escape "$SUMMARY")" \
      --column="Action" --column="Description" --hide-column=1 --width=540 --height=520 \
      "${actions[@]}")" || break
  fi

  case "$CHOICE" in
    privacy-on|privacy-off)
      set_privacy "${CHOICE#privacy-}" || continue
      ;;
    studio)
      apply_setting "Applied Studio Crisp preset." set --zoom 1.0 --pan-x 0.0 --pan-y 0.0 \
        --deband 0.45 --cas 0.45 --exposure 0.0 --contrast 1.0 --saturation 1.0 || continue
      ;;
    zoom)
      apply_setting "Applied Close Framing preset." set --zoom 1.2 --deband 0.45 --cas 0.55 || continue
      ;;
    mirror-on|mirror-off)
      apply_setting "Mirror flip ${CHOICE#mirror-}." set --mirror "${CHOICE#mirror-}" || continue
      ;;
    always-on|always-off)
      apply_setting "Always-on streaming ${CHOICE#always-}." set --always-on "${CHOICE#always-}" || continue
      ;;
    doctor)
      DIAG="$("${FRAMELINE}" status 2>&1 || true)"$'\n\n'"$("${FRAMELINE}" doctor 2>&1 || true)"
      show_text "GoPro Webcam Diagnostics" "${DIAG}"
      ;;
    system)
      run_system_setup || true
      ;;
    restart)
      restart_daemon || continue
      ;;
    stop)
      stop_daemon || continue
      break
      ;;
    *)
      break
      ;;
  esac
done
