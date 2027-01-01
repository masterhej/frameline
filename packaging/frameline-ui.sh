#!/usr/bin/env bash
# Source tree entry point, also used by run.sh.
set -euo pipefail
root="$(cd "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ ! -x "$root/target/release/frameline-ui" || ! -x "$root/target/release/frameline" || ! -x "$root/target/release/framelined" ]]; then
  make -C "$root" build
fi
exec "$root/target/release/frameline-ui" "$@"
