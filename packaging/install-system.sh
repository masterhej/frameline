#!/usr/bin/env bash
set -euo pipefail

if [[ "${EUID}" -ne 0 ]]; then
  echo "Run as root: sudo $0 (or pkexec $0)" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
KERNEL_REL="$(uname -r)"

TARGET_USER=""
if [[ -n "${SUDO_USER:-}" && "${SUDO_USER}" != "root" ]]; then
  TARGET_USER="${SUDO_USER}"
elif [[ -n "${PKEXEC_UID:-}" && "${PKEXEC_UID}" != "0" ]]; then
  TARGET_USER="$(getent passwd "${PKEXEC_UID}" | cut -d: -f1 || true)"
fi

TARGET_UID=""
TARGET_HOME=""
RUNTIME_DIR=""
FRAMELINE_BIN=""
FRAMELINED_BIN=""
if [[ -n "${TARGET_USER}" && "${TARGET_USER}" != "root" ]]; then
  TARGET_UID="$(id -u "${TARGET_USER}")"
  TARGET_HOME="$(getent passwd "${TARGET_USER}" | cut -d: -f6)"
  RUNTIME_DIR="/run/user/${TARGET_UID}"
  FRAMELINE_BIN="$(command -v frameline || echo "${TARGET_HOME}/.local/bin/frameline")"
  FRAMELINED_BIN="$(command -v framelined || echo "${TARGET_HOME}/.local/bin/framelined")"
fi

install_v4l2loopback() {
  if modinfo v4l2loopback >/dev/null 2>&1; then
    echo "==> 1. v4l2loopback kernel module already built for ${KERNEL_REL}."
    return 0
  fi

  echo "==> 1. Installing v4l2loopback for kernel ${KERNEL_REL}..."
  if command -v pacman >/dev/null 2>&1; then
    local pkgs=(v4l2loopback-dkms)
    if [[ ! -d "/lib/modules/${KERNEL_REL}/build" ]]; then
      case "${KERNEL_REL}" in
        *-zen*) pkgs+=(linux-zen-headers) ;;
        *-lts*) pkgs+=(linux-lts-headers) ;;
        *-hardened*) pkgs+=(linux-hardened-headers) ;;
        *) pkgs+=(linux-headers) ;;
      esac
    fi
    pacman -S --needed --noconfirm "${pkgs[@]}"
  elif command -v apt-get >/dev/null 2>&1; then
    apt-get update
    DEBIAN_FRONTEND=noninteractive apt-get install -y v4l2loopback-dkms v4l2loopback-utils
  elif command -v dnf >/dev/null 2>&1; then
    dnf install -y v4l2loopback || dnf install -y akmod-v4l2loopback
  elif command -v zypper >/dev/null 2>&1; then
    zypper --non-interactive install v4l2loopback-kmp-default v4l2loopback-autoload || \
      zypper --non-interactive install v4l2loopback-kmp-default
  else
    echo "Unsupported package manager: install v4l2loopback-dkms manually, then re-run." >&2
    return 1
  fi
}

install_v4l2loopback

echo "==> 2. Configuring persistent v4l2loopback options and boot autoload..."
install -d -m 755 /etc/modprobe.d /etc/modules-load.d
cat > /etc/modprobe.d/frameline.conf <<'EOF'
options v4l2loopback devices=1 exclusive_caps=1 card_label="GoPro HERO13 Black" max_buffers=4
EOF
chmod 644 /etc/modprobe.d/frameline.conf

cat > /etc/modules-load.d/frameline.conf <<'EOF'
v4l2loopback
EOF
chmod 644 /etc/modules-load.d/frameline.conf

STOPPED_FOR_RELOAD=0
if lsmod | awk '{print $1}' | grep -qx v4l2loopback; then
  if [[ -n "${RUNTIME_DIR}" && -S "${RUNTIME_DIR}/frameline.sock" && -x "${FRAMELINE_BIN}" ]]; then
    echo "==> Stopping framelined briefly to reload v4l2loopback with GoPro label..."
    su -s /bin/sh "${TARGET_USER}" -c "XDG_RUNTIME_DIR='${RUNTIME_DIR}' '${FRAMELINE_BIN}' stop" >/dev/null 2>&1 || true
    STOPPED_FOR_RELOAD=1
    sleep 1
  fi
  modprobe -r v4l2loopback || true
fi

echo "==> 3. Loading v4l2loopback kernel module..."
modprobe v4l2loopback

echo "==> 4. Installing GoPro USB udev rule..."
install -Dm644 "${SCRIPT_DIR}/99-frameline.rules" /etc/udev/rules.d/99-frameline.rules
udevadm control --reload-rules
udevadm trigger --subsystem-match=usb --attr-match=idVendor=2672 || true

if [[ -n "${TARGET_USER}" ]]; then
  for grp in video render; do
    if getent group "${grp}" >/dev/null 2>&1 && ! id -nG "${TARGET_USER}" | tr ' ' '\n' | grep -qx "${grp}"; then
      echo "==> Adding ${TARGET_USER} to ${grp} group..."
      usermod -aG "${grp}" "${TARGET_USER}" || true
    fi
  done
fi

if [[ "${STOPPED_FOR_RELOAD}" -eq 1 && -n "${RUNTIME_DIR}" && -d "${RUNTIME_DIR}" && -x "${FRAMELINED_BIN}" ]]; then
  echo "==> 5. Restarting user framelined..."
  su -s /bin/sh "${TARGET_USER}" -c "XDG_RUNTIME_DIR='${RUNTIME_DIR}' nohup setsid '${FRAMELINED_BIN}' >'${RUNTIME_DIR}/framelined.log' 2>&1 </dev/null &"
  sleep 1
fi

echo "==> Done! Active loopback device(s):"
ls -l /dev/video* 2>/dev/null || true
