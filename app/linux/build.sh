#!/usr/bin/env bash
# Builds Gyr for Linux x64 and its pacman package, on Arch or CachyOS:
#   bash linux/build.sh
# -> target/linux/gyr-<version>-linux-x64.pkg.tar.zst  (package: sudo pacman -U <file>)
#    target/linux/gyr-<version>-linux-x64              (portable, the same program)
# Needs Rust and base-devel. The binary needs the glibc of the system it is built on, or newer.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
OUT="$ROOT/target/linux"
BIN="$OUT/gyr-$VERSION-linux-x64"

echo "==> cargo build --release"
# Any x64 CPU, whatever the builder's flags say (CachyOS packages build with target-cpu=native).
(cd "$ROOT" && RUSTFLAGS="-C target-cpu=x86-64" cargo build --release --locked --target x86_64-unknown-linux-gnu)
mkdir -p "$OUT"
install -m755 "$ROOT/target/x86_64-unknown-linux-gnu/release/gyr" "$BIN"

# The newest glibc symbols it uses: the package asks for at least that version.
GLIBC="$(objdump -T "$BIN" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1 | sed s/GLIBC_//)"

echo "==> makepkg (glibc >= $GLIBC)"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
cp "$ROOT/linux/PKGBUILD" "$WORK/"
(cd "$WORK" && GYR_VERSION="$VERSION" GYR_BIN="$BIN" GYR_ROOT="$ROOT" GYR_GLIBC="$GLIBC" PKGDEST="$WORK" PKGEXT=.pkg.tar.zst \
  makepkg --nodeps --force)
cp "$WORK/gyr-$VERSION-1-x86_64.pkg.tar.zst" "$BIN.pkg.tar.zst"
echo "==> Built target/linux/gyr-$VERSION-linux-x64.pkg.tar.zst and the portable gyr-$VERSION-linux-x64"
