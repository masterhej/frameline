#!/usr/bin/env bash
set -eu

root="$(dirname -- "$(realpath -- "$0")")"
export PATH="$root/target/release:$root/target/debug:$PATH"
exec "$root/packaging/frameline-ui.sh" "$@"
