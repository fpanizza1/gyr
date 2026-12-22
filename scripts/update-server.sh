#!/usr/bin/env bash
# Incremental update for the Gyr server checkout: git pull is already a delta, and we only
# touch npm/build/restart when the server itself actually changed.
set -euo pipefail

export PATH="$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin:${PATH:-}"

SELF="$(readlink -f "$0" 2>/dev/null || printf '%s' "$0")"
ROOT="$(cd "$(dirname "$SELF")/.." && pwd)"
cd "$ROOT"

before="$(git rev-parse HEAD)"
git pull --ff-only --quiet --no-tags
after="$(git rev-parse HEAD)"

if [ "$before" = "$after" ]; then
  echo "Gyr is already up to date ($(git rev-parse --short HEAD))."
  exit 0
fi

changed="$(git diff --name-only "$before" "$after")"
deps_changed=0
src_changed=0
server_changed=0
while IFS= read -r path; do
  [ -n "$path" ] || continue
  case "$path" in
    server/package.json|server/package-lock.json)
      deps_changed=1
      server_changed=1
      ;;
    server/src/*|server/tsconfig.json)
      src_changed=1
      server_changed=1
      ;;
    server/*)
      server_changed=1
      ;;
  esac
done <<< "$changed"

if [ "$server_changed" -eq 0 ]; then
  echo "Updated to $(git rev-parse --short HEAD); no server changes."
  exit 0
fi

cd "$ROOT/server"
if [ "$deps_changed" -eq 1 ]; then
  echo "==> installing changed dependencies"
  npm install --no-audit --no-fund --prefer-offline --loglevel=error
fi
if [ "$src_changed" -eq 1 ]; then
  echo "==> building server"
  npm run build --silent
fi

if command -v systemctl >/dev/null 2>&1 && systemctl --user list-unit-files gyr.service >/dev/null 2>&1; then
  mkdir -p "$HOME/.gyr"
  short_sha="$(git rev-parse --short HEAD)"
  printf '{"message":"Gyr server updated to %s and restarted."}\n' "$short_sha" > "$HOME/.gyr/restart-notify.json"
  systemctl --user restart gyr.service
  echo "==> Updated server and restarted gyr.service ($short_sha)"
else
  echo "==> Updated server ($(git rev-parse --short HEAD)); no gyr.service found to restart"
fi
