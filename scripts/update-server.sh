#!/usr/bin/env bash
# Pull the latest Gyr server from origin, rebuild it, and restart the user service.
# Usage: scripts/update-server.sh (or link it into ~/.local/bin as gyr-update)
set -euo pipefail

export PATH="$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin:${PATH:-}"

SELF="$(readlink -f "$0" 2>/dev/null || printf '%s' "$0")"
ROOT="$(cd "$(dirname "$SELF")/.." && pwd)"
cd "$ROOT"

echo "==> git pull --ff-only"
git pull --ff-only

echo "==> npm ci && npm run build"
cd "$ROOT/server"
npm ci
npm run build

if command -v systemctl >/dev/null 2>&1 && systemctl --user list-unit-files gyr.service >/dev/null 2>&1; then
  systemctl --user restart gyr.service
  echo "==> Gyr server updated and restarted"
else
  echo "==> Gyr server updated (no gyr.service found to restart)"
fi
