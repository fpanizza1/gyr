#!/usr/bin/env bash
# Build a signed Gyr APK: the Rust library with cargo, then packaging with Gradle (the Gradle
# project in this folder: Rune's Kotlin host, Gyr's classes, Firebase Cloud Messaging).
# Runs on Linux, macOS and in Git Bash on Windows.
#
#   bash android/build.sh                      # arm64 phone, release build
#   bash android/build.sh --abi x86_64         # x86_64 emulator
#   bash android/build.sh --debug              # unoptimised, faster to build
#   bash android/build.sh --install            # also adb install + launch
#
# Needs: the Android SDK (ANDROID_HOME, else the default Android Studio location) with an NDK;
# a JDK 17+ (JAVA_HOME, else Android Studio's bundled one); python; the Rust target
#   rustup target add aarch64-linux-android x86_64-linux-android
# and android/google-services.json, the Firebase project's config (not in git).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ABI="arm64-v8a"
PROFILE="release"
INSTALL=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --abi) shift; ABI="$1" ;;
    --debug) PROFILE="debug" ;;
    --install) INSTALL=1 ;;
    -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

case "$ABI" in
  arm64-v8a) TARGET="aarch64-linux-android" ;;
  x86_64) TARGET="x86_64-linux-android" ;;
  *) echo "unsupported ABI: $ABI (arm64-v8a or x86_64)" >&2; exit 2 ;;
esac

case "$(uname -s)" in
  Linux) HOST="linux-x86_64"; EXE=""; CMD="" ;;
  Darwin) HOST="darwin-x86_64"; EXE=""; CMD="" ;;
  MINGW*|MSYS*|CYGWIN*) HOST="windows-x86_64"; EXE=".exe"; CMD=".cmd"
    : "${LOCALAPPDATA:=$USERPROFILE/AppData/Local}" ;;
  *) echo "unsupported host: $(uname -s)" >&2; exit 1 ;;
esac

newest() { { ls -1d "$@" 2>/dev/null || true; } | sort -V | tail -n 1; }

SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
if [ -z "$SDK" ]; then
  for c in "${LOCALAPPDATA:-}/Android/Sdk" "$HOME/Library/Android/sdk" "$HOME/Android/Sdk"; do
    [ -d "$c" ] && { SDK="$c"; break; }
  done
fi
[ -d "$SDK" ] || { echo "Android SDK not found: set ANDROID_HOME" >&2; exit 1; }
NDK="${ANDROID_NDK_HOME:-$(newest "$SDK"/ndk/*)}"
NDK_BIN="$NDK/toolchains/llvm/prebuilt/$HOST/bin"
CC_PATH="$NDK_BIN/${TARGET}26-clang$CMD"
[ -f "$CC_PATH" ] || { echo "NDK clang not found: $CC_PATH" >&2; exit 1; }

# A JDK: JAVA_HOME, else Android Studio's bundled one, else PATH.
if [ -z "${JAVA_HOME:-}" ]; then
  for c in "/c/Program Files/Android/Android Studio/jbr" "/Applications/Android Studio.app/Contents/jbr/Contents/Home"; do
    [ -d "$c" ] && { export JAVA_HOME="$c"; break; }
  done
fi
[ -n "${JAVA_HOME:-}" ] && export PATH="$JAVA_HOME/bin:$PATH"
[ -f "$ROOT/android/google-services.json" ] || {
  echo "android/google-services.json missing: download it from the Firebase console (Project settings)" >&2; exit 1; }

PY=""
for p in python3 python; do
  if command -v "$p" >/dev/null && "$p" -c "" 2>/dev/null; then PY="$(command -v "$p")"; break; fi
done
[ -n "$PY" ] || { echo "python not found" >&2; exit 1; }

TARGET_ENV="${TARGET//-/_}"
TARGET_UPPER="$(printf '%s' "$TARGET_ENV" | tr '[:lower:]' '[:upper:]')"
export "CC_${TARGET_ENV}=$CC_PATH"
export "CXX_${TARGET_ENV}=$NDK_BIN/${TARGET}26-clang++$CMD"
export "AR_${TARGET_ENV}=$NDK_BIN/llvm-ar$EXE"
export "CARGO_TARGET_${TARGET_UPPER}_LINKER=$CC_PATH"
export ANDROID_NDK_HOME="$NDK" ANDROID_NDK_ROOT="$NDK"

echo "==> Rust ($TARGET, $PROFILE)"
PROFILE_ARGS=(); [ "$PROFILE" = release ] && PROFILE_ARGS=(--release)
cargo rustc --manifest-path "$ROOT/Cargo.toml" --lib --crate-type cdylib --target "$TARGET" "${PROFILE_ARGS[@]}"
SO="$ROOT/target/$TARGET/$PROFILE/libgyr.so"
[ -f "$SO" ] || { echo "missing $SO" >&2; exit 1; }
"$NDK_BIN/llvm-nm$EXE" -D --defined-only "$SO" | grep -q ' JNI_OnLoad$' || { echo "JNI_OnLoad not exported from $SO" >&2; exit 1; }

# Rune's Kotlin host (dev.rune.*), from the same Rune checkout Cargo resolved.
RUNE_DIR="$(cargo metadata --manifest-path "$ROOT/Cargo.toml" --format-version 1 --filter-platform "$TARGET"   | "$PY" -c 'import json,sys,os; m=json.load(sys.stdin); print(next(os.path.dirname(p["manifest_path"]) for p in m["packages"] if p["name"]=="rune"))')"
KT_DIR="$RUNE_DIR/android/src/main/java"

OUT="$ROOT/target/android/$ABI-$PROFILE"
rm -rf "$OUT"; mkdir -p "$OUT/jni/$ABI"
# Strip a copy: stripping target/ in place would make cargo re-link next time.
"$NDK_BIN/llvm-strip$EXE" --strip-unneeded -o "$OUT/jni/$ABI/libgyr.so" "$SO"

echo "==> Gradle (Kotlin, Firebase, packaging, signing)"
KEYPROPS="${GYR_KEYSTORE_PROPERTIES:-$HOME/.gyr/keystore.properties}"
if [ "$PROFILE" = release ] && [ ! -f "$KEYPROPS" ]; then
  echo "warning: no release key ($KEYPROPS): signing with the shared debug key; don't distribute this APK" >&2
fi
# Gradle wants native paths on Windows.
native() { if command -v cygpath >/dev/null; then cygpath -m "$1"; else printf '%s' "$1"; fi; }
export ANDROID_HOME="$SDK"
TASK=assembleRelease; [ "$PROFILE" = debug ] && TASK=assembleDebug
(cd "$ROOT/android" && ./gradlew --quiet "$TASK"   "-Pgyr.runeKotlin=$(native "$KT_DIR")" "-Pgyr.jniLibs=$(native "$OUT/jni")"   "-Pandroid.injected.abi=$ABI")
APK="$ROOT/target/android/gyr-$ABI-$PROFILE.apk"
cp "$ROOT/android/build/outputs/apk/$PROFILE/gyr-$PROFILE.apk" "$APK"
echo "==> Built $APK ($(du -h "$APK" | cut -f1))"

if [ "$INSTALL" -eq 1 ]; then
  ADB="$SDK/platform-tools/adb$EXE"
  "$ADB" install -r "$APK"
  "$ADB" shell am start -n "app.gyr/app.gyr.GyrActivity"
  echo "logs: $ADB logcat -s Rune"
fi
