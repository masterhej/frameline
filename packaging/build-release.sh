#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
NUSKI_DIR="${NUSKI_DIR:-$ROOT_DIR/../../devtech/nuski}"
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
  docs/assets/{banner,architecture,screenshot-ui,screenshot-cli,screenshot-slates}.png \
  crates/frameline-media/LICENSE-CAS obs/Makefile obs/obs-frameline.c \
  ui/{CMakeLists.txt,main.cpp,panel.cpp,panel.h,camera.cpp,camera.h,test.cpp} \
  packaging/{frameline-service.sh,frameline.svg,99-frameline.rules,frameline.desktop,frameline-app.desktop,frameline-openrc-user,install-system.sh}

echo "==> Building release workspace binaries..."
make -C "$ROOT_DIR" build NUSKI_DIR="$NUSKI_DIR"

mkdir -p -- "$DIST_DIR"
work="$(mktemp -d -- "$DIST_DIR/.bundle.XXXXXXXX")"
cleanup() {
  rm -rf -- "$work"
}
trap cleanup EXIT

echo "==> Building OBS zero-copy plugin..."
plugin="dist/${work##*/}/obs-frameline.so"
make -C "${ROOT_DIR}/obs" TARGET="../$plugin"
require_files target/release/{frameline,framelined,frameline-ui,frameline-service} "$plugin"

STAGE_DIR="$work/$STAGE_NAME"
echo "==> Staging portable one-click bundle..."
install -d -m 755 \
  "${STAGE_DIR}/bin" \
  "${STAGE_DIR}/docs/assets" \
  "${STAGE_DIR}/obs" \
  "${STAGE_DIR}/packaging"

install -m 755 "${ROOT_DIR}/target/release/frameline" "${STAGE_DIR}/bin/frameline"
install -m 755 "${ROOT_DIR}/target/release/framelined" "${STAGE_DIR}/bin/framelined"
install -m 755 "${ROOT_DIR}/target/release/frameline-ui" "${STAGE_DIR}/bin/frameline-ui"
install -m 755 "${ROOT_DIR}/target/release/frameline-service" "${STAGE_DIR}/bin/frameline-service"
install -m 755 "$ROOT_DIR/$plugin" "${STAGE_DIR}/obs/obs-frameline.so"

install -m 644 "${ROOT_DIR}/packaging/frameline.svg" "${STAGE_DIR}/packaging/frameline.svg"
install -m 644 "${ROOT_DIR}/packaging/99-frameline.rules" "${STAGE_DIR}/packaging/99-frameline.rules"
install -m 644 "${ROOT_DIR}/packaging/frameline.desktop" "${STAGE_DIR}/packaging/frameline.desktop"
install -m 644 "${ROOT_DIR}/packaging/frameline-app.desktop" "${STAGE_DIR}/packaging/frameline-app.desktop"
install -m 755 "${ROOT_DIR}/packaging/frameline-openrc-user" "${STAGE_DIR}/packaging/frameline-openrc-user"
install -m 755 "${ROOT_DIR}/packaging/install-system.sh" "${STAGE_DIR}/packaging/install-system.sh"

install -m 755 "${ROOT_DIR}/install.sh" "${STAGE_DIR}/install.sh"
install -m 755 "${ROOT_DIR}/Install Frameline.desktop" "${STAGE_DIR}/Install Frameline.desktop"
install -m 644 "${ROOT_DIR}/README.md" "${STAGE_DIR}/README.md"
install -m 644 "$ROOT_DIR"/docs/assets/{banner,architecture,screenshot-ui,screenshot-cli,screenshot-slates}.png "$STAGE_DIR/docs/assets/"
install -m 644 "${ROOT_DIR}/LICENSE" "${STAGE_DIR}/LICENSE"

install -m 644 "${ROOT_DIR}/crates/frameline-media/LICENSE-CAS" "${STAGE_DIR}/LICENSE-CAS"

# Ship rebuildable source for the Nuski-linked executable, including the
# framework, editable shaders, build scripts and third-party notices.
source_dir="$STAGE_DIR/source"
install -d "$source_dir"/{ui,packaging,nuski/scripts}
install -m 644 "$ROOT_DIR"/ui/{CMakeLists.txt,*.cpp,*.h} "$source_dir/ui/"
install -m 644 "$ROOT_DIR/Makefile" "$source_dir/"
install -m 755 "$ROOT_DIR"/packaging/{frameline-service.sh,build-release.sh} "$source_dir/packaging/"
cp -R "$NUSKI_DIR"/{src,include,cmake,CMakeLists.txt,LICENSE,LICENSES,LICENSING.md,THIRD_PARTY_NOTICES.md} "$source_dir/nuski/"
install -m 644 "$NUSKI_DIR/scripts/compile_shaders.py" "$source_dir/nuski/scripts/"

echo "==> Packing ${ARCHIVE}..."
tar -C "$work" -czf "$work/$STAGE_NAME.tar.gz" "$STAGE_NAME"
(cd "$work" && sha256sum -- "$STAGE_NAME.tar.gz" > SHA256SUMS.txt)
# Publish only completed output. The temporary directory is on the same filesystem.
if [[ -e "$DIST_DIR/$STAGE_NAME" || -L "$DIST_DIR/$STAGE_NAME" ]]; then
  mv -T -- "$DIST_DIR/$STAGE_NAME" "$work/previous"
fi
mv -T -- "$STAGE_DIR" "$DIST_DIR/$STAGE_NAME"
mv -fT -- "$work/$STAGE_NAME.tar.gz" "$ARCHIVE"
mv -fT -- "$work/SHA256SUMS.txt" "$DIST_DIR/SHA256SUMS.txt"
ls -lh "$ARCHIVE" "$DIST_DIR/SHA256SUMS.txt"
