#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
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

Installs frameline (daemon, CLI, desktop control app, OBS zero-copy plugin,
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

BIN_DST="${HOME}/.local/bin"
APP_DST="${XDG_DATA_HOME:-${HOME}/.local/share}/applications"
ICON_DST="${XDG_DATA_HOME:-${HOME}/.local/share}/icons/hicolor/scalable/apps"
DATA_DST="${XDG_DATA_HOME:-${HOME}/.local/share}/frameline"
AUTOSTART_DST="${XDG_CONFIG_HOME:-${HOME}/.config}/autostart"
OBS_USER_DST="${XDG_CONFIG_HOME:-${HOME}/.config}/obs-studio/plugins/obs-frameline/bin/64bit"
LEGACY_FLATPAK_PLUGIN="${HOME}/.var/app/com.obsproject.Studio/config/obs-studio/plugins/obs-frameline/bin/64bit/obs-frameline.so"
STATE_DIR="${XDG_STATE_HOME:-${HOME}/.local/state}/frameline"
LOG_FILE="${STATE_DIR}/framelined.log"
SOCKET="${XDG_RUNTIME_DIR:-/run/user/$UID}/frameline.sock"

say() {
  printf '==> %s\n' "$*"
}

kdialog_text() {
  printf '<pre>%s</pre>' "$(printf '%s' "$1" | sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g')"
}

gui_info() {
  local title="$1" body="$2"
  if [[ "${GUI_MODE}" -eq 1 ]]; then
    if command -v kdialog >/dev/null 2>&1; then
      kdialog --title "${title}" --msgbox "$(kdialog_text "$body")" || true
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
      kdialog --title "${title}" --error "$(kdialog_text "$body")" || true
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
      kdialog --title "${title}" --yesno "$(kdialog_text "$body")"
      return $?
    elif command -v zenity >/dev/null 2>&1; then
      zenity --question --title="${title}" --no-markup --text="${body}" --width=540
      return $?
    fi
  fi
  return 0
}

stop_daemon() {
  local cli="${BIN_DST}/frameline" error
  [[ -S "$SOCKET" ]] || return 0
  if [[ ! -x "$cli" && -n "${SRC_FRAMELINE:-}" ]]; then
    cli="$SRC_FRAMELINE"
  fi
  if [[ ! -x "$cli" ]]; then
    say "No frameline CLI available to check the daemon. Continuing uninstall."
    return 0
  fi
  "$cli" status --json >/dev/null 2>&1 || return 0
  say "Stopping framelined..."
  if ! error="$("$cli" stop 2>&1)"; then
    gui_error "Could not stop framelined" "${error:-Check $LOG_FILE for details.}"
    exit 1
  fi
  for _ in {1..50}; do
    sleep 0.1
    if [[ ! -S "$SOCKET" ]] || ! "$cli" status --json >/dev/null 2>&1; then
      return 0
    fi
  done
  gui_error "Daemon still running" "framelined did not stop after 5 seconds. Check $LOG_FILE."
  exit 1
}

if [[ "${UNINSTALL}" -eq 1 ]]; then
  stop_daemon
  rm -f \
    "${BIN_DST}/frameline" \
    "${BIN_DST}/framelined" \
    "${BIN_DST}/frameline-ui" \
    "${AUTOSTART_DST}/frameline.desktop" \
    "${APP_DST}/frameline.desktop" \
    "${ICON_DST}/frameline.svg" \
    "${OBS_USER_DST}/obs-frameline.so" \
    "${LEGACY_FLATPAK_PLUGIN}" \
    "${DATA_DST}/install-system.sh" \
    "${DATA_DST}/99-frameline.rules"
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "${APP_DST}" >/dev/null 2>&1 || true
  gui_info "Frameline Uninstalled" "Removed user binaries, autostart, Start Menu app, and OBS plugin."
  exit 0
fi

# 1. Locate or build binaries (supports both prebuilt release bundles and source clones).
SRC_OBS=""
if [[ -f "${SCRIPT_DIR}/Cargo.toml" ]]; then
  say "Building release binaries from source..."
  if ! (cd "$SCRIPT_DIR" && cargo build --release --locked --workspace); then
    gui_error "Build Failed" "Check that Rust and build dependencies are installed. Run ./install.sh in a terminal for details."
    exit 1
  fi
  SRC_FRAMELINE="${SCRIPT_DIR}/target/release/frameline"
  SRC_FRAMELINED="${SCRIPT_DIR}/target/release/framelined"
  SRC_UI="${SCRIPT_DIR}/packaging/frameline-ui.sh"
  say "Building OBS zero-copy plugin..."
  if make -C "${SCRIPT_DIR}/obs" && [[ -f "${SCRIPT_DIR}/obs/obs-frameline.so" ]]; then
    SRC_OBS="${SCRIPT_DIR}/obs/obs-frameline.so"
  else
    say "OBS plugin build failed. Skipping plugin installation."
  fi
elif [[ -x "${SCRIPT_DIR}/bin/frameline" && -x "${SCRIPT_DIR}/bin/framelined" ]]; then
  SRC_FRAMELINE="${SCRIPT_DIR}/bin/frameline"
  SRC_FRAMELINED="${SCRIPT_DIR}/bin/framelined"
  SRC_UI="${SCRIPT_DIR}/bin/frameline-ui"
  if ! load_error="$("$SRC_FRAMELINE" --help 2>&1)"; then
    gui_error "Incompatible release bundle" "Cannot load bin/frameline. Check shared libraries and CPU architecture. $load_error"
    exit 1
  fi
  if ! load_error="$("$SRC_FRAMELINED" --help 2>&1)"; then
    gui_error "Incompatible release bundle" "Cannot load bin/framelined. Check shared libraries and CPU architecture. $load_error"
    exit 1
  fi
  if [[ -f "${SCRIPT_DIR}/obs/obs-frameline.so" ]]; then
    SRC_OBS="${SCRIPT_DIR}/obs/obs-frameline.so"
  fi
else
  gui_error "Invalid Package" "Could not locate frameline binaries or Cargo.toml in ${SCRIPT_DIR}."
  exit 1
fi

for file in "$SRC_FRAMELINE" "$SRC_FRAMELINED" "$SRC_UI" "$SCRIPT_DIR"/packaging/frameline{.svg,.desktop,-app.desktop}; do
  if [[ ! -s "$file" || ! -f "$file" ]]; then
    gui_error "Incomplete installation package" "Missing or empty file: $file"
    exit 1
  fi
done

# 2. Stop an already-running daemon cleanly before replacing binaries.
install -d -m 0700 -- "$STATE_DIR"
stop_daemon

# 3. Install user binaries, desktop UI, icon, autostart, Start Menu entry, and helper scripts.
say "Installing frameline binaries to ${BIN_DST}..."
install -Dm755 "${SRC_FRAMELINE}" "${BIN_DST}/frameline"
install -Dm755 "${SRC_FRAMELINED}" "${BIN_DST}/framelined"
install -Dm755 "$SRC_UI" "${BIN_DST}/frameline-ui"

# Older installers copied a host plugin into Flatpak's separate runtime.
rm -f -- "$LEGACY_FLATPAK_PLUGIN"
OBS_STATUS="Not installed (plugin unavailable)"
if [[ -n "${SRC_OBS}" ]]; then
  say "Installing OBS zero-copy plugin..."
  install -Dm755 "${SRC_OBS}" "${OBS_USER_DST}/obs-frameline.so"
  OBS_STATUS="Installed (${OBS_USER_DST}/obs-frameline.so)"
fi

say "Installing icon, Start Menu launcher, and desktop autostart..."
install -Dm644 "${SCRIPT_DIR}/packaging/frameline.svg" "${ICON_DST}/frameline.svg"

# Remove legacy user copies. Only the system helper is eligible for elevation.
rm -f -- "$DATA_DST/install-system.sh" "$DATA_DST/99-frameline.rules"

write_desktop() {
  local template="$1" binary="$2" line path="$BIN_DST/$2"
  # Escape for Exec argument parsing, then for desktop string parsing.
  path=${path//\\/\\\\}
  path=${path//\"/\\\"}
  path=${path//$/\\$}
  path=${path//\`/\\\`}
  path=${path//%/%%}
  path=${path//\\/\\\\}
  while IFS= read -r line || [[ -n "$line" ]]; do
    if [[ "$line" == "Exec=$binary"* ]]; then
      printf 'Exec="%s"%s\n' "$path" "${line#Exec="$binary"}"
    else
      printf '%s\n' "$line"
    fi
  done <"$template"
}

install -d -m 755 "${AUTOSTART_DST}" "${APP_DST}"
write_desktop "$SCRIPT_DIR/packaging/frameline.desktop" framelined >"$AUTOSTART_DST/frameline.desktop"
write_desktop "$SCRIPT_DIR/packaging/frameline-app.desktop" frameline-ui >"$APP_DST/frameline.desktop"
chmod 644 "$AUTOSTART_DST/frameline.desktop" "$APP_DST/frameline.desktop"

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "${APP_DST}" >/dev/null 2>&1 || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "${XDG_DATA_HOME:-${HOME}/.local/share}/icons/hicolor" >/dev/null 2>&1 || true

# 4. Optional system integration (v4l2loopback for Discord/V4L2 + GoPro USB udev rule).
install_system() {
  local PATH='/usr/sbin:/usr/bin:/sbin:/bin'
  local helper="$SCRIPT_DIR/packaging/install-system.sh" output
  if [[ ! -f "$helper" || -L "$helper" || ! -x "$helper" ]]; then
    gui_error "System setup unavailable" "Missing or invalid installer at $helper."
    return 1
  fi
  # Bootstrap from the trusted release. Later UI actions use the root-owned copy.
  if (( GUI_MODE )) && command -v pkexec >/dev/null 2>&1; then
    if ! output="$(pkexec "$helper" 2>&1)"; then
      gui_error "System setup incomplete" "${output:-Authorization was canceled.}"
      return 1
    fi
  elif command -v sudo >/dev/null 2>&1 && [[ -t 0 || "$GUI_MODE" == 0 ]]; then
    sudo -- "$helper"
  else
    gui_error "Administrator setup required" "Run sudo ./packaging/install-system.sh from the trusted release directory."
    return 1
  fi
}

if [[ -d /sys/module/v4l2loopback && -f /etc/udev/rules.d/99-frameline.rules && -x /usr/local/libexec/frameline/install-system.sh ]]; then
  SYSTEM_STATUS="Already configured"
elif (( SKIP_SYSTEM )); then
  SYSTEM_STATUS="Skipped (--no-system)"
elif ! gui_question "Enable V4L2 (Discord) & USB Rule?" \
    "Run the bundled system installer as administrator to install the loopback driver, USB rule and system helper? Only proceed if you trust this release."; then
  SYSTEM_STATUS="Skipped by user"
elif install_system; then
  SYSTEM_STATUS="Active (v4l2loopback + GoPro USB rule installed)"
else
  SYSTEM_STATUS="Incomplete. Retry with sudo ./packaging/install-system.sh from the trusted release directory."
fi

# 5. Start in this user session and only report success after the CLI responds.
say "Starting framelined in the background..."
(umask 077; exec nohup setsid "$BIN_DST/framelined" >"$LOG_FILE" 2>&1 </dev/null) &
ready=0
for _ in {1..20}; do
  sleep 0.25
  if "$BIN_DST/frameline" status --json >/dev/null 2>&1; then
    ready=1
    break
  fi
done
if (( ! ready )); then
  gui_error "Frameline failed to start" "No response after 5 seconds. Check $LOG_FILE."
  exit 1
fi

SUMMARY="Frameline is installed and running!

- PipeWire Camera: Ready (GoPro HERO13 Black)
- OBS Zero-Copy Plugin: ${OBS_STATUS}
- V4L2 (Discord/Zoom) & USB Rule: ${SYSTEM_STATUS}
- Login Autostart: Enabled (${AUTOSTART_DST}/frameline.desktop)
- Control App: Frameline in your application menu

Just plug in & power on your GoPro HERO13 Black, then open OBS, Discord, Firefox, or Chromium."

gui_info "Frameline Ready" "${SUMMARY}"
