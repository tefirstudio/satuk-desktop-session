#!/usr/bin/env bash
set -euo pipefail
if [[ $# -ne 1 ]]; then
  printf 'Usage: scripts/stage.sh DESTDIR\n' >&2
  exit 1
fi
root=$(cd "$(dirname "$0")/.." && pwd)
dest=$1
install -d "$dest/usr/share/wayland-sessions" "$dest/usr/share/xsessions"
install -m 0644 "$root/data/satuk-wayland.desktop" "$dest/usr/share/wayland-sessions/satuk-wayland.desktop"
install -m 0644 "$root/data/satuk-x11.desktop" "$dest/usr/share/xsessions/satuk-x11.desktop"
printf 'Staged session entries into %s\n' "$dest"
