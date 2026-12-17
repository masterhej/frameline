#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARCH="$(uname -m)"
STAGE_NAME="frameline-linux-${ARCH}"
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

# Keep source obs/ directory clean after copying obs-frameline.so into the bundle.
rm -f "${ROOT_DIR}/obs/obs-frameline.so"

echo "==> Packing ${ARCHIVE}..."
tar -C "${DIST_DIR}" -czf "${ARCHIVE}" "${STAGE_NAME}"
ls -lh "${ARCHIVE}"
