#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARCH="$(uname -m)"
STAGE_NAME="gpcast-linux-${ARCH}"
DIST_DIR="${ROOT_DIR}/dist"
STAGE_DIR="${DIST_DIR}/${STAGE_NAME}"
ARCHIVE="${DIST_DIR}/${STAGE_NAME}.tar.gz"

echo "==> Building release workspace binaries..."
(cd "${ROOT_DIR}" && cargo build --release --workspace)

echo "==> Building OBS zero-copy plugin..."
make -C "${ROOT_DIR}/obs" clean
make -C "${ROOT_DIR}/obs"

echo "==> Staging portable one-click bundle in ${STAGE_DIR}..."
rm -rf "${STAGE_DIR}" "${ARCHIVE}"
install -d -m 755 \
  "${STAGE_DIR}/bin" \
  "${STAGE_DIR}/obs" \
  "${STAGE_DIR}/packaging"

install -m 755 "${ROOT_DIR}/target/release/gpcast" "${STAGE_DIR}/bin/gpcast"
install -m 755 "${ROOT_DIR}/target/release/gpcastd" "${STAGE_DIR}/bin/gpcastd"
install -m 755 "${ROOT_DIR}/packaging/gpcast-ui.sh" "${STAGE_DIR}/bin/gpcast-ui"
install -m 755 "${ROOT_DIR}/obs/obs-gpcast.so" "${STAGE_DIR}/obs/obs-gpcast.so"

install -m 644 "${ROOT_DIR}/packaging/gpcast.svg" "${STAGE_DIR}/packaging/gpcast.svg"
install -m 644 "${ROOT_DIR}/packaging/99-gpcast.rules" "${STAGE_DIR}/packaging/99-gpcast.rules"
install -m 644 "${ROOT_DIR}/packaging/gpcast.desktop" "${STAGE_DIR}/packaging/gpcast.desktop"
install -m 644 "${ROOT_DIR}/packaging/gpcast-app.desktop" "${STAGE_DIR}/packaging/gpcast-app.desktop"
install -m 755 "${ROOT_DIR}/packaging/gpcast-openrc-user" "${STAGE_DIR}/packaging/gpcast-openrc-user"
install -m 755 "${ROOT_DIR}/packaging/install-system.sh" "${STAGE_DIR}/packaging/install-system.sh"

install -m 755 "${ROOT_DIR}/install.sh" "${STAGE_DIR}/install.sh"
install -m 755 "${ROOT_DIR}/Install GoPro Webcam.desktop" "${STAGE_DIR}/Install GoPro Webcam.desktop"
install -m 644 "${ROOT_DIR}/README.md" "${STAGE_DIR}/README.md"

# Keep source obs/ directory clean after copying obs-gpcast.so into the bundle.
rm -f "${ROOT_DIR}/obs/obs-gpcast.so"

echo "==> Packing ${ARCHIVE}..."
tar -C "${DIST_DIR}" -czf "${ARCHIVE}" "${STAGE_NAME}"
ls -lh "${ARCHIVE}"
