#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FRAMELINE="${BIN_DIR}/frameline"
FRAMELINED="${BIN_DIR}/framelined"
[[ -x "${FRAMELINE}" ]] || FRAMELINE="$(command -v frameline || true)"
[[ -x "${FRAMELINED}" ]] || FRAMELINED="$(command -v framelined || true)"

DATA_DIR="${XDG_DATA_HOME:-${HOME}/.local/share}/frameline"
SYSTEM_INSTALLER="${DATA_DIR}/install-system.sh"
if [[ ! -x "${SYSTEM_INSTALLER}" && -x "${BIN_DIR}/../packaging/install-system.sh" ]]; then
  SYSTEM_INSTALLER="${BIN_DIR}/../packaging/install-system.sh"
fi

RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp}"
LOG_FILE="${RUNTIME_DIR}/framelined.log"

have_gui() {
  [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && (command -v kdialog >/dev/null 2>&1 || command -v zenity >/dev/null 2>&1)
}

notify() {
  local title="$1" body="$2"
  if command -v notify-send >/dev/null 2>&1 && [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
    notify-send -a "Frameline" -i frameline "${title}" "${body}" || true
  fi
}

show_msg() {
  local title="$1" body="$2"
  if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v kdialog >/dev/null 2>&1; then
    kdialog --title "${title}" --msgbox "${body}" || true
  elif [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v zenity >/dev/null 2>&1; then
    zenity --info --title="${title}" --no-markup --text="${body}" --width=540 || true
  else
    printf '=== %s ===\n%s\n' "${title}" "${body}"
  fi
}

show_text() {
  local title="$1" body="$2"
  if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v kdialog >/dev/null 2>&1; then
    local tmp
    tmp="$(mktemp)"
    printf '%s\n' "${body}" >"${tmp}"
    kdialog --title "${title}" --textbox "${tmp}" 680 440 || true
    rm -f "${tmp}"
  elif [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v zenity >/dev/null 2>&1; then
    printf '%s\n' "${body}" | zenity --text-info --title="${title}" --width=680 --height=440 --font="monospace 10" || true
  else
    printf '=== %s ===\n%s\n' "${title}" "${body}"
  fi
}

ensure_daemon() {
  if [[ -x "${FRAMELINE}" ]] && "${FRAMELINE}" status --json >/dev/null 2>&1; then
    return 0
  fi
  if [[ -z "${FRAMELINED}" || ! -x "${FRAMELINED}" ]]; then
    show_msg "Frameline" "framelined binary not found. Re-run install.sh."
    exit 1
  fi
  nohup setsid "${FRAMELINED}" >"${LOG_FILE}" 2>&1 </dev/null &
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if "${FRAMELINE}" status --json >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.25
  done
  return 0
}

run_system_setup() {
  if [[ ! -x "${SYSTEM_INSTALLER}" ]]; then
    show_msg "Frameline" "System installer not found at ${SYSTEM_INSTALLER}."
    return 1
  fi
  local out="" rc=0
  if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v pkexec >/dev/null 2>&1; then
    out="$(pkexec "${SYSTEM_INSTALLER}" 2>&1)" || rc=$?
  elif [[ -t 0 ]] && command -v sudo >/dev/null 2>&1; then
    sudo "${SYSTEM_INSTALLER}" || rc=$?
    out="Completed in terminal."
  else
    show_msg "Frameline" "Run in a terminal:\n\nsudo ${SYSTEM_INSTALLER}"
    return 1
  fi

  if [[ "${rc}" -eq 0 ]]; then
    notify "V4L2 & USB Rule Enabled" "Discord/V4L2 loopback (/dev/video*) and GoPro USB rule are active."
    show_text "V4L2 & USB Setup Complete" "${out}"
  elif [[ "${rc}" -eq 126 || "${rc}" -eq 127 ]]; then
    notify "Setup Canceled" "PipeWire and OBS Zero-Copy remain active."
  else
    show_text "V4L2 & USB Setup Failed (exit ${rc})" "${out}"
  fi
  return "${rc}"
}

restart_daemon() {
  "${FRAMELINE}" stop >/dev/null 2>&1 || true
  sleep 0.6
  ensure_daemon
  notify "GoPro Webcam" "Daemon restarted."
}

stop_daemon() {
  if "${FRAMELINE}" stop >/dev/null 2>&1; then
    notify "GoPro Webcam" "Camera stopped and daemon shut down."
  else
    notify "GoPro Webcam" "Daemon is already stopped."
  fi
}

toggle_privacy() {
  ensure_daemon
  if "${FRAMELINE}" privacy toggle >/dev/null 2>&1; then
    local state
    state="$("${FRAMELINE}" status --json 2>/dev/null | sed -n 's/.*"privacy":[[:space:]]*\(true\|false\).*/\1/p' | head -n1)"
    if [[ "${state}" == "true" ]]; then
      notify "Privacy Shutter ON" "GoPro sensor stopped; privacy slate active."
    else
      notify "Privacy Shutter OFF" "GoPro ready to stream on demand."
    fi
  else
    show_msg "Frameline" "Could not toggle privacy shutter."
  fi
}

case "${1:-}" in
  --privacy-toggle)
    toggle_privacy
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
    exit 0
    ;;
esac

ensure_daemon

if ! have_gui; then
  "${FRAMELINE}" status
  echo ""
  "${FRAMELINE}" doctor || true
  exit 0
fi

while true; do
  STATUS_JSON="$("${FRAMELINE}" status --json 2>/dev/null || true)"
  SUMMARY="$(python3 - "${STATUS_JSON}" <<'PY'
import json, sys
raw = sys.argv[1].strip()
if not raw:
    print("Daemon: starting or unreachable")
    sys.exit(0)
s = json.loads(raw)
t = s.get("telemetry", {})
st = s.get("stats", {})
model = t.get("model_name") or "No GoPro detected (plug in & power on)"
bat = f"{t['battery_percent']}%" if t.get("battery_percent") is not None else "—"
priv = "ON" if s.get("privacy") else "OFF"
always = "ON" if s.get("always_on") else "On-Demand"
mirror = "ON" if s.get("grade", {}).get("mirror") else "OFF"
zoom = s.get("grade", {}).get("zoom", 1.0)
print(
    f"Camera: {model} (Battery: {bat})\n"
    f"State: {s.get('camera_state')} / Output: {s.get('output_state')} | Mode: {always}\n"
    f"Pipeline: {s.get('backend')} | FPS: {st.get('fps', 0.0):.1f} | p50: {st.get('decode_grade_p50_ms', 0.0):.1f} ms\n"
    f"Consumers: PipeWire={s.get('pipewire_consumers',0)} OBS={s.get('obs_plugin_consumers',0)} V4L2={s.get('v4l2_consumers',0)}\n"
    f"Privacy: {priv} | Zoom: {zoom:.2f}x | Mirror: {mirror}"
)
PY
)"

  CHOICE=""
  if command -v kdialog >/dev/null 2>&1; then
    CHOICE="$(kdialog --title "Frameline" --menu "${SUMMARY}" \
      "privacy" "Toggle Privacy Shutter" \
      "studio"  "Preset: Studio Crisp (1.0x, Deband + CAS)" \
      "zoom"    "Preset: Close Framing (1.2x Zoom)" \
      "mirror"  "Toggle Horizontal Mirror Flip" \
      "always"  "Toggle Always-On vs On-Demand" \
      "doctor"  "View Full Status & Diagnostics" \
      "system"  "Enable V4L2 (Discord) & USB Rule" \
      "restart" "Restart Daemon" \
      "stop"    "Stop Camera & Quit Daemon" 2>/dev/null)" || break
  else
    CHOICE="$(zenity --list --title="Frameline" --text="${SUMMARY}" \
      --column="Action" --column="Description" --hide-column=1 --width=540 --height=420 \
      "privacy" "Toggle Privacy Shutter" \
      "studio"  "Preset: Studio Crisp (1.0x, Deband + CAS)" \
      "zoom"    "Preset: Close Framing (1.2x Zoom)" \
      "mirror"  "Toggle Horizontal Mirror Flip" \
      "always"  "Toggle Always-On vs On-Demand" \
      "doctor"  "View Full Status & Diagnostics" \
      "system"  "Enable V4L2 (Discord) & USB Rule" \
      "restart" "Restart Daemon" \
      "stop"    "Stop Camera & Quit Daemon" 2>/dev/null)" || break
  fi

  case "${CHOICE}" in
    privacy)
      toggle_privacy
      ;;
    studio)
      "${FRAMELINE}" set --zoom 1.0 --pan-x 0.0 --pan-y 0.0 --deband 0.45 --cas 0.45 --exposure 0.0 --contrast 1.0 --saturation 1.0 >/dev/null 2>&1 || true
      notify "GoPro Webcam" "Applied Studio Crisp preset."
      ;;
    zoom)
      "${FRAMELINE}" set --zoom 1.2 --deband 0.45 --cas 0.55 >/dev/null 2>&1 || true
      notify "GoPro Webcam" "Applied 1.2x Close Framing preset."
      ;;
    mirror)
      CUR_MIRROR="$(printf '%s' "${STATUS_JSON}" | sed -n 's/.*"mirror":[[:space:]]*\(true\|false\).*/\1/p' | head -n1)"
      if [[ "${CUR_MIRROR}" == "true" ]]; then
        "${FRAMELINE}" set --mirror off >/dev/null 2>&1 || true
        notify "GoPro Webcam" "Mirror flip OFF."
      else
        "${FRAMELINE}" set --mirror on >/dev/null 2>&1 || true
        notify "GoPro Webcam" "Mirror flip ON."
      fi
      ;;
    always)
      CUR_ALWAYS="$(printf '%s' "${STATUS_JSON}" | sed -n 's/.*"always_on":[[:space:]]*\(true\|false\).*/\1/p' | head -n1)"
      if [[ "${CUR_ALWAYS}" == "true" ]]; then
        "${FRAMELINE}" set --always-on off >/dev/null 2>&1 || true
        notify "GoPro Webcam" "Switched to On-Demand wake (cool & automatic)."
      else
        "${FRAMELINE}" set --always-on on >/dev/null 2>&1 || true
        notify "GoPro Webcam" "Switched to Always-On streaming."
      fi
      ;;
    doctor)
      DIAG="$("${FRAMELINE}" status 2>&1 || true)"$'\n\n'"$("${FRAMELINE}" doctor 2>&1 || true)"
      show_text "GoPro Webcam Diagnostics" "${DIAG}"
      ;;
    system)
      run_system_setup || true
      ;;
    restart)
      restart_daemon
      ;;
    stop)
      stop_daemon
      break
      ;;
    *)
      break
      ;;
  esac
done
