#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
ARCH="$(uname -m)"
[[ "$ARCH" =~ ^[a-zA-Z0-9_+-]+$ ]] || { echo "Invalid architecture: $ARCH" >&2; exit 1; }
STAGE_NAME="frameline-linux-${ARCH}"
DIST_DIR="${ROOT_DIR}/dist"
ARCHIVE="${DIST_DIR}/${STAGE_NAME}.tar.gz"

require_files() {
  local input
  for input in "$@"; do
    if [[ ! -f "$ROOT_DIR/$input" || ! -s "$ROOT_DIR/$input" || ! -r "$ROOT_DIR/$input" ]]; then
      echo "Missing or unreadable release input: $input" >&2
      exit 1
    fi
  done
}

require_files Cargo.toml Cargo.lock install.sh "Install Frameline.desktop" README.md LICENSE \
  crates/frameline-media/LICENSE-CAS obs/Makefile obs/obs-frameline.c \
  packaging/{frameline-ui.sh,frameline.svg,99-frameline.rules,frameline.desktop,frameline-app.desktop,frameline-openrc-user,install-system.sh}

echo "==> Building release workspace binaries..."
(cd "${ROOT_DIR}" && cargo build --release --locked --workspace)

mkdir -p -- "$DIST_DIR"
work="$(mktemp -d -- "$DIST_DIR/.bundle.XXXXXXXX")"
cleanup() {
  rm -f -- "$ROOT_DIR/obs/obs-frameline.so"
  rm -rf -- "$work"
}
trap cleanup EXIT

echo "==> Building OBS zero-copy plugin..."
make -B -C "${ROOT_DIR}/obs"
require_files target/release/frameline target/release/framelined obs/obs-frameline.so

STAGE_DIR="$work/$STAGE_NAME"
echo "==> Staging portable one-click bundle..."
install -d -m 755 \
  "${STAGE_DIR}/bin" \
  "${STAGE_DIR}/obs" \
  "${STAGE_DIR}/packaging"

install -m 755 "${ROOT_DIR}/target/release/frameline" "${STAGE_DIR}/bin/frameline"
install -m 755 "${ROOT_DIR}/target/release/framelined" "${STAGE_DIR}/bin/framelined"
install -m 755 "${ROOT_DIR}/packaging/frameline-ui.sh" "${STAGE_DIR}/bin/frameline-ui"
install -m 755 "${ROOT_DIR}/obs/obs-frameline.so" "${STAGE_DIR}/obs/obs-frameline.so"

install -m 644 "${ROOT_DIR}/packaging/frameline.svg" "${STAGE_DIR}/packaging/frameline.svg"
install -m 644 "${ROOT_DIR}/packaging/99-frameline.rules" "${STAGE_DIR}/packaging/99-frameline.rules"
install -m 644 "${ROOT_DIR}/packaging/frameline.desktop" "${STAGE_DIR}/packaging/frameline.desktop"
install -m 644 "${ROOT_DIR}/packaging/frameline-app.desktop" "${STAGE_DIR}/packaging/frameline-app.desktop"
install -m 755 "${ROOT_DIR}/packaging/frameline-openrc-user" "${STAGE_DIR}/packaging/frameline-openrc-user"
install -m 755 "${ROOT_DIR}/packaging/install-system.sh" "${STAGE_DIR}/packaging/install-system.sh"

install -m 755 "${ROOT_DIR}/install.sh" "${STAGE_DIR}/install.sh"
install -m 755 "${ROOT_DIR}/Install Frameline.desktop" "${STAGE_DIR}/Install Frameline.desktop"
install -m 644 "${ROOT_DIR}/README.md" "${STAGE_DIR}/README.md"
install -m 644 "${ROOT_DIR}/LICENSE" "${STAGE_DIR}/LICENSE"

install -m 644 "${ROOT_DIR}/crates/frameline-media/LICENSE-CAS" "${STAGE_DIR}/LICENSE-CAS"

echo "==> Packing ${ARCHIVE}..."
tar -C "$work" -czf "$work/bundle.tar.gz" "$STAGE_NAME"
# Publish only completed output. The temporary directory is on the same filesystem.
if [[ -e "$DIST_DIR/$STAGE_NAME" || -L "$DIST_DIR/$STAGE_NAME" ]]; then
  mv -T -- "$DIST_DIR/$STAGE_NAME" "$work/previous"
fi
mv -T -- "$STAGE_DIR" "$DIST_DIR/$STAGE_NAME"
mv -fT -- "$work/bundle.tar.gz" "$ARCHIVE"
ls -lh "${ARCHIVE}"
