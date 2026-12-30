#!/usr/bin/env bash
set -euo pipefail
if [[ $# -lt 1 || $# -gt 2 ]]; then
  printf 'Usage: scripts/stage-units.sh DESTDIR [prefix]\n' >&2
  exit 1
fi
root=$(cd "$(dirname "$0")/.." && pwd)
dest=$1
prefix=${2:-'%h/.local/bin'}
target=$dest/usr/lib/systemd/user
install -d "$target"
install -m 0644 "$root/data/systemd/user/satuk-session@.service" "$target/satuk-session@.service"
if [[ $prefix != '%h/.local/bin' ]]; then
  content=$(cat "$target/satuk-session@.service")
  content=${content//'%h/.local/bin'/$prefix}
  printf '%s\n' "$content" > "$target/satuk-session@.service"
fi
printf 'Staged systemd user units into %s\n' "$dest"
