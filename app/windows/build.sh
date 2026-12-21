#!/usr/bin/env bash
# Builds Gyr for Windows x64 and its installer, in Git Bash:
#   bash windows/build.sh
# -> target/windows/gyr-<version>-windows-x64-setup.exe  (installer)
#    target/windows/gyr-<version>-windows-x64.exe        (portable, the same program)
# Needs Rust (MSVC toolchain) and Inno Setup 6 (winget install JRSoftware.InnoSetup).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"

ISCC=""
for c in "${LOCALAPPDATA:-}/Programs/Inno Setup 6/ISCC.exe" "/c/Program Files (x86)/Inno Setup 6/ISCC.exe" "/c/Program Files/Inno Setup 6/ISCC.exe"; do
  [ -f "$c" ] && { ISCC="$c"; break; }
done
if [ -z "$ISCC" ] && command -v ISCC.exe >/dev/null; then ISCC=ISCC.exe; fi
[ -n "$ISCC" ] || { echo "Inno Setup 6 not found: winget install JRSoftware.InnoSetup" >&2; exit 1; }

echo "==> cargo build --release"
(cd "$ROOT" && cargo build --release)
mkdir -p "$ROOT/target/windows"
cp "$ROOT/target/release/gyr.exe" "$ROOT/target/windows/gyr-$VERSION-windows-x64.exe"

echo "==> Inno Setup"
"$ISCC" -Q "-DAppVersion=$VERSION" "$(cygpath -w "$ROOT/windows/gyr.iss")"
echo "==> Built target/windows/gyr-$VERSION-windows-x64-setup.exe and the portable gyr-$VERSION-windows-x64.exe"
