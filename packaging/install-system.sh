#!/usr/bin/env bash
set -euo pipefail

if [[ "${EUID}" -ne 0 ]]; then
  echo "Run as root: sudo $0" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

TARGET_USER="${SUDO_USER:-}"
TARGET_UID=""
TARGET_HOME=""
RUNTIME_DIR=""
GPCAST_BIN=""
GPCASTD_BIN=""
if [[ -n "${TARGET_USER}" && "${TARGET_USER}" != "root" ]]; then
  TARGET_UID="$(id -u "${TARGET_USER}")"
  TARGET_HOME="$(getent passwd "${TARGET_USER}" | cut -d: -f6)"
  RUNTIME_DIR="/run/user/${TARGET_UID}"
  GPCAST_BIN="$(command -v gpcast || echo "${TARGET_HOME}/.local/bin/gpcast")"
  GPCASTD_BIN="$(command -v gpcastd || echo "${TARGET_HOME}/.local/bin/gpcastd")"
fi

echo "==> 1. Installing v4l2loopback-dkms..."
if command -v pacman >/dev/null 2>&1; then
  pacman -S --needed --noconfirm v4l2loopback-dkms
else
  echo "Unsupported package manager: install v4l2loopback-dkms manually, then re-run." >&2
  exit 1
fi

echo "==> 2. Configuring persistent v4l2loopback options and boot autoload..."
install -d -m 755 /etc/modprobe.d /etc/modules-load.d
cat > /etc/modprobe.d/gpcast.conf <<'EOF'
options v4l2loopback devices=1 exclusive_caps=1 card_label="GoPro HERO13 Black" max_buffers=4
EOF
chmod 644 /etc/modprobe.d/gpcast.conf

cat > /etc/modules-load.d/gpcast.conf <<'EOF'
v4l2loopback
EOF
chmod 644 /etc/modules-load.d/gpcast.conf

if [[ -n "${RUNTIME_DIR}" && -S "${RUNTIME_DIR}/gpcast.sock" && -x "${GPCAST_BIN}" ]]; then
  echo "==> Stopping running gpcastd before reloading v4l2loopback..."
  su -s /bin/sh "${TARGET_USER}" -c "XDG_RUNTIME_DIR='${RUNTIME_DIR}' '${GPCAST_BIN}' stop" >/dev/null 2>&1 || true
  sleep 1
fi

echo "==> 3. Loading v4l2loopback kernel module..."
if lsmod | awk '{print $1}' | grep -qx v4l2loopback; then
  modprobe -r v4l2loopback
fi
modprobe v4l2loopback

echo "==> 4. Installing GoPro USB udev rule..."
install -Dm644 "${SCRIPT_DIR}/99-gpcast.rules" /etc/udev/rules.d/99-gpcast.rules
udevadm control --reload-rules
udevadm trigger --subsystem-match=usb --attr-match=idVendor=2672 || true

if [[ -n "${RUNTIME_DIR}" && -d "${RUNTIME_DIR}" && -x "${GPCASTD_BIN}" ]]; then
  echo "==> 5. Starting user gpcastd with V4L2 mirroring enabled..."
  su -s /bin/sh "${TARGET_USER}" -c "XDG_RUNTIME_DIR='${RUNTIME_DIR}' nohup setsid '${GPCASTD_BIN}' --nmcli >'${RUNTIME_DIR}/gpcastd.log' 2>&1 </dev/null &"
  sleep 1
fi

echo "==> Done! Active loopback device(s):"
ls -l /dev/video* 2>/dev/null || true
