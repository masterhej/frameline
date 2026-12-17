#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GUI_MODE=0
SKIP_SYSTEM=0
UNINSTALL=0

for arg in "$@"; do
  case "${arg}" in
    --gui) GUI_MODE=1 ;;
    --no-system) SKIP_SYSTEM=1 ;;
    --uninstall) UNINSTALL=1 ;;
    -h|--help)
      cat <<'EOF'
Usage: ./install.sh [--gui] [--no-system] [--uninstall]

Installs gpcast (daemon, CLI, desktop control app, OBS zero-copy plugin,
PipeWire camera autostart, and optional V4L2 loopback + USB udev rule).
Works both from a prebuilt release bundle and from a source checkout.
EOF
      exit 0
      ;;
    *)
      echo "Unknown option: ${arg}" >&2
      exit 2
      ;;
  esac
done

# Auto-enable GUI dialogs when double-clicked without a controlling terminal.
if [[ ! -t 1 && -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
  GUI_MODE=1
fi

BIN_DST="${HOME}/.local/bin"
APP_DST="${XDG_DATA_HOME:-${HOME}/.local/share}/applications"
ICON_DST="${XDG_DATA_HOME:-${HOME}/.local/share}/icons/hicolor/scalable/apps"
DATA_DST="${XDG_DATA_HOME:-${HOME}/.local/share}/gpcast"
AUTOSTART_DST="${XDG_CONFIG_HOME:-${HOME}/.config}/autostart"
OBS_USER_DST="${XDG_CONFIG_HOME:-${HOME}/.config}/obs-studio/plugins/obs-gpcast/bin/64bit"
OBS_FLATPAK_ROOT="${HOME}/.var/app/com.obsproject.Studio"
OBS_FLATPAK_DST="${OBS_FLATPAK_ROOT}/config/obs-studio/plugins/obs-gpcast/bin/64bit"
RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp}"

say() {
  printf '==> %s\n' "$*"
}

gui_info() {
  local title="$1" body="$2"
  if [[ "${GUI_MODE}" -eq 1 ]]; then
    if command -v kdialog >/dev/null 2>&1; then
      kdialog --title "${title}" --msgbox "${body}" || true
      return
    elif command -v zenity >/dev/null 2>&1; then
      zenity --info --title="${title}" --no-markup --text="${body}" --width=560 || true
      return
    fi
  fi
  printf '\n%s\n%s\n' "${title}" "${body}"
}

gui_error() {
  local title="$1" body="$2"
  if [[ "${GUI_MODE}" -eq 1 ]]; then
    if command -v kdialog >/dev/null 2>&1; then
      kdialog --title "${title}" --error "${body}" || true
      return
    elif command -v zenity >/dev/null 2>&1; then
      zenity --error --title="${title}" --no-markup --text="${body}" --width=560 || true
      return
    fi
  fi
  printf '\nERROR: %s\n%s\n' "${title}" "${body}" >&2
}

gui_question() {
  local title="$1" body="$2"
  if [[ "${GUI_MODE}" -eq 1 ]]; then
    if command -v kdialog >/dev/null 2>&1; then
      kdialog --title "${title}" --yesno "${body}"
      return $?
    elif command -v zenity >/dev/null 2>&1; then
      zenity --question --title="${title}" --no-markup --text="${body}" --width=540
      return $?
    fi
  fi
  return 0
}

if [[ "${UNINSTALL}" -eq 1 ]]; then
  say "Stopping gpcastd..."
  "${BIN_DST}/gpcast" stop >/dev/null 2>&1 || true
  rm -f \
    "${BIN_DST}/gpcast" \
    "${BIN_DST}/gpcastd" \
    "${BIN_DST}/gpcast-ui" \
    "${AUTOSTART_DST}/gpcast.desktop" \
    "${APP_DST}/gpcast.desktop" \
    "${ICON_DST}/gpcast.svg" \
    "${OBS_USER_DST}/obs-gpcast.so" \
    "${OBS_FLATPAK_DST}/obs-gpcast.so"
  rm -rf "${DATA_DST}"
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "${APP_DST}" >/dev/null 2>&1 || true
  gui_info "GoPro Webcam (gpcast) Uninstalled" "Removed user binaries, autostart, Start Menu app, and OBS plugin."
  exit 0
fi

# 1. Locate or build binaries (supports both prebuilt release bundles and source clones).
SRC_GPCAST=""
SRC_GPCASTD=""
SRC_OBS=""

if [[ -x "${SCRIPT_DIR}/bin/gpcast" && -x "${SCRIPT_DIR}/bin/gpcastd" ]]; then
  SRC_GPCAST="${SCRIPT_DIR}/bin/gpcast"
  SRC_GPCASTD="${SCRIPT_DIR}/bin/gpcastd"
elif [[ -x "${SCRIPT_DIR}/target/release/gpcast" && -x "${SCRIPT_DIR}/target/release/gpcastd" ]]; then
  SRC_GPCAST="${SCRIPT_DIR}/target/release/gpcast"
  SRC_GPCASTD="${SCRIPT_DIR}/target/release/gpcastd"
elif [[ -f "${SCRIPT_DIR}/Cargo.toml" ]]; then
  if ! command -v cargo >/dev/null 2>&1; then
    gui_error "Missing Rust Toolchain" "Prebuilt binaries were not found and 'cargo' is not installed.\nInstall Rust (rustup) or download a prebuilt gpcast release bundle."
    exit 1
  fi
  say "Building release binaries from source..."
  if ! (cd "${SCRIPT_DIR}" && cargo build --release --workspace); then
    gui_error "Build Failed" "cargo build --release --workspace failed. Run ./install.sh in a terminal to inspect build output."
    exit 1
  fi
  SRC_GPCAST="${SCRIPT_DIR}/target/release/gpcast"
  SRC_GPCASTD="${SCRIPT_DIR}/target/release/gpcastd"
else
  gui_error "Invalid Package" "Could not locate gpcast binaries or Cargo.toml in ${SCRIPT_DIR}."
  exit 1
fi

if [[ -f "${SCRIPT_DIR}/obs/obs-gpcast.so" ]]; then
  SRC_OBS="${SCRIPT_DIR}/obs/obs-gpcast.so"
elif [[ -f "${SCRIPT_DIR}/obs/Makefile" ]] && command -v make >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
  say "Building OBS zero-copy plugin..."
  if make -C "${SCRIPT_DIR}/obs" >/dev/null 2>&1 && [[ -f "${SCRIPT_DIR}/obs/obs-gpcast.so" ]]; then
    SRC_OBS="${SCRIPT_DIR}/obs/obs-gpcast.so"
  else
    say "OBS headers not installed; skipping OBS zero-copy plugin (PipeWire Camera still works)."
  fi
fi

# 2. Stop an already-running daemon cleanly before replacing binaries.
if [[ -S "${RUNTIME_DIR}/gpcast.sock" && -x "${BIN_DST}/gpcast" ]]; then
  say "Stopping existing gpcastd before upgrading..."
  "${BIN_DST}/gpcast" stop >/dev/null 2>&1 || true
  sleep 0.5
fi

# 3. Install user binaries, desktop UI, icon, autostart, Start Menu entry, and helper scripts.
say "Installing gpcast binaries to ${BIN_DST}..."
install -Dm755 "${SRC_GPCAST}" "${BIN_DST}/gpcast"
install -Dm755 "${SRC_GPCASTD}" "${BIN_DST}/gpcastd"
if [[ -f "${SCRIPT_DIR}/bin/gpcast-ui" ]]; then
  install -Dm755 "${SCRIPT_DIR}/bin/gpcast-ui" "${BIN_DST}/gpcast-ui"
else
  install -Dm755 "${SCRIPT_DIR}/packaging/gpcast-ui.sh" "${BIN_DST}/gpcast-ui"
fi

OBS_STATUS="Not installed (OBS headers unavailable)"
if [[ -n "${SRC_OBS}" ]]; then
  say "Installing OBS zero-copy plugin..."
  install -Dm755 "${SRC_OBS}" "${OBS_USER_DST}/obs-gpcast.so"
  OBS_STATUS="Installed (${OBS_USER_DST}/obs-gpcast.so)"
  if [[ -d "${OBS_FLATPAK_ROOT}" ]]; then
    install -Dm755 "${SRC_OBS}" "${OBS_FLATPAK_DST}/obs-gpcast.so"
    OBS_STATUS="${OBS_STATUS} + Flatpak OBS"
  fi
fi

say "Installing icon, Start Menu launcher, and desktop autostart..."
install -Dm644 "${SCRIPT_DIR}/packaging/gpcast.svg" "${ICON_DST}/gpcast.svg"
install -Dm755 "${SCRIPT_DIR}/packaging/install-system.sh" "${DATA_DST}/install-system.sh"
install -Dm644 "${SCRIPT_DIR}/packaging/99-gpcast.rules" "${DATA_DST}/99-gpcast.rules"

install -d -m 755 "${AUTOSTART_DST}" "${APP_DST}"
sed "s|^Exec=.*|Exec=${BIN_DST}/gpcastd|" \
  "${SCRIPT_DIR}/packaging/gpcast.desktop" >"${AUTOSTART_DST}/gpcast.desktop"
chmod 644 "${AUTOSTART_DST}/gpcast.desktop"

sed "s|^Exec=gpcast-ui|Exec=${BIN_DST}/gpcast-ui|" \
  "${SCRIPT_DIR}/packaging/gpcast-app.desktop" >"${APP_DST}/gpcast.desktop"
chmod 644 "${APP_DST}/gpcast.desktop"

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "${APP_DST}" >/dev/null 2>&1 || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "${XDG_DATA_HOME:-${HOME}/.local/share}/icons/hicolor" >/dev/null 2>&1 || true

# 4. Optional system integration (v4l2loopback for Discord/V4L2 + GoPro USB udev rule).
V4L2_READY=0
if lsmod 2>/dev/null | awk '{print $1}' | grep -qx v4l2loopback && [[ -f /etc/udev/rules.d/99-gpcast.rules ]]; then
  V4L2_READY=1
fi

SYSTEM_STATUS="Already configured"
if [[ "${V4L2_READY}" -eq 0 ]]; then
  if [[ "${SKIP_SYSTEM}" -eq 1 ]]; then
    SYSTEM_STATUS="Skipped (--no-system); enable anytime from GoPro Webcam menu"
  else
    DO_SYSTEM=1
    if [[ "${GUI_MODE}" -eq 1 ]]; then
      if ! gui_question "Enable V4L2 (Discord) & USB Rule?" \
        "PipeWire Camera and OBS Zero-Copy are already installed.\n\nWould you like to also install v4l2loopback (so Discord and legacy V4L2 apps see /dev/video*) and the GoPro USB udev rule?\n\nThis asks for your administrator password once and persists across reboots."; then
        DO_SYSTEM=0
        SYSTEM_STATUS="Skipped by user (enable anytime from GoPro Webcam menu)"
      fi
    fi

    if [[ "${DO_SYSTEM}" -eq 1 ]]; then
      say "Installing v4l2loopback and GoPro USB udev rule (administrator prompt)..."
      SYS_RC=0
      if [[ "${GUI_MODE}" -eq 1 ]] && command -v pkexec >/dev/null 2>&1; then
        pkexec "${DATA_DST}/install-system.sh" || SYS_RC=$?
      elif command -v sudo >/dev/null 2>&1 && [[ -t 0 ]]; then
        sudo "${DATA_DST}/install-system.sh" || SYS_RC=$?
      elif command -v pkexec >/dev/null 2>&1; then
        pkexec "${DATA_DST}/install-system.sh" || SYS_RC=$?
      else
        SYS_RC=1
      fi

      if [[ "${SYS_RC}" -eq 0 ]]; then
        SYSTEM_STATUS="Active (v4l2loopback + GoPro USB rule installed)"
      else
        SYSTEM_STATUS="Skipped/incomplete (PipeWire + OBS Zero-Copy still work; enable anytime from GoPro Webcam menu)"
      fi
    fi
  fi
fi

# 5. Start gpcastd in the background right away (if install-system.sh did not already start it).
if ! "${BIN_DST}/gpcast" status --json >/dev/null 2>&1; then
  say "Starting gpcastd in the background..."
  nohup setsid "${BIN_DST}/gpcastd" >"${RUNTIME_DIR}/gpcastd.log" 2>&1 </dev/null &
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if "${BIN_DST}/gpcast" status --json >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
fi

SUMMARY="GoPro Webcam (gpcast) is installed and running!

- PipeWire Camera: Ready (GoPro HERO13 Black)
- OBS Zero-Copy Plugin: ${OBS_STATUS}
- V4L2 (Discord/Zoom) & USB Rule: ${SYSTEM_STATUS}
- Login Autostart: Enabled (${AUTOSTART_DST}/gpcast.desktop)
- Control App: GoPro Webcam (gpcast) in your application menu

Just plug in & power on your GoPro HERO13 Black, then open OBS, Discord, Firefox, or Chromium."

gui_info "GoPro Webcam (gpcast) Ready" "${SUMMARY}"
