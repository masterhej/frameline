#!/bin/bash -p
set -euo pipefail
export PATH='/usr/sbin:/usr/bin:/sbin:/bin'
umask 022

if (( EUID != 0 )); then
  echo "Run the trusted system installer as root." >&2
  exit 1
fi

# Only an administrator bootstraps this helper. Never load adjacent bundle
# files, user settings or user-session binaries from the privileged process.
HELPER_DIR=/usr/local/libexec/frameline
HELPER="${HELPER_DIR}/install-system.sh"
for dir in /usr /usr/local /usr/local/libexec "${HELPER_DIR}"; do
  if [[ -L "$dir" ]]; then
    echo "Refusing symlink in system helper directory path: $dir" >&2
    exit 1
  fi
  [[ -e "$dir" ]] || continue
  mode="$(stat -c %a -- "$dir")"
  mask=022
  if [[ "$dir" == /usr/local ]]; then
    # Debian permits the staff group to maintain /usr/local.
    group="$(stat -c %G -- "$dir")"
    if [[ "$group" != root && "$group" != staff ]]; then
      echo "Unsafe group for $dir: $group" >&2
      exit 1
    fi
    mask=002
  fi
  if [[ ! -d "$dir" || ! -O "$dir" ]] || (( 8#$mode & mask )); then
    echo "Unsafe system helper directory: $dir" >&2
    exit 1
  fi
done
install -d -o root -g root -m 0755 "${HELPER_DIR}"
if [[ -L "$HELPER" ]]; then
  echo "Refusing symlink at system helper path: $HELPER" >&2
  exit 1
fi
if [[ -e "$HELPER" ]]; then
  mode="$(stat -c %a -- "$HELPER")"
  if [[ ! -f "$HELPER" || ! -O "$HELPER" ]] || (( 8#$mode & 022 )); then
    echo "Unsafe system helper: $HELPER" >&2
    exit 1
  fi
fi
if [[ ! "${BASH_SOURCE[0]}" -ef "${HELPER}" ]]; then
  install -T -o root -g root -m 0755 -- "${BASH_SOURCE[0]}" "${HELPER}"
fi
cd /
KERNEL_REL="$(uname -r)"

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
# Respect distribution and administrator options, including other virtual cameras.
reload=0
options="$(modprobe -c | awk '$1 == "options" && $2 == "v4l2loopback"')"
shopt -s nullglob
virtual_devices=(/sys/devices/virtual/video4linux/video*)
shopt -u nullglob
if [[ -e /etc/modprobe.d/frameline.conf || -n "$options" ]] ||
   (( ${#virtual_devices[@]} > 1 )); then
  echo "Preserving existing v4l2loopback setup. Check camera labels and exclusive_caps if needed."
else
  cat > /etc/modprobe.d/frameline.conf <<'EOF'
options v4l2loopback devices=2 exclusive_caps=1,1 card_label="GoPro HERO13 Black,Virtual Camera" max_buffers=4
EOF
  chmod 644 /etc/modprobe.d/frameline.conf
  reload=1
fi
if [[ ! -e /etc/modules-load.d/frameline.conf ]]; then
  printf '%s\n' v4l2loopback > /etc/modules-load.d/frameline.conf
  chmod 644 /etc/modules-load.d/frameline.conf
fi

echo "==> 3. Loading v4l2loopback kernel module..."
busy=0
if (( reload )) && [[ -d /sys/module/v4l2loopback ]] && ! modprobe -r v4l2loopback; then
  echo "WARNING: v4l2loopback could not be unloaded. A device may be busy. Close camera apps and reboot to apply the new options." >&2
  busy=1
fi
modprobe v4l2loopback

echo "==> 4. Installing GoPro USB udev rule..."
install -d -m 755 /etc/udev/rules.d
cat > /etc/udev/rules.d/99-frameline.rules <<'EOF'
# Disable USB autosuspend for GoPro cameras so webcam streaming is not suspended.
ACTION=="add|change", SUBSYSTEM=="usb", ATTR{idVendor}=="2672", TEST=="power/control", ATTR{power/control}="on"
EOF
chmod 644 /etc/udev/rules.d/99-frameline.rules
udevadm control --reload-rules
udevadm trigger --subsystem-match=usb --attr-match=idVendor=2672

echo "==> Active loopback device(s):"
ls -l /dev/video* 2>/dev/null || true
exit "$busy"
