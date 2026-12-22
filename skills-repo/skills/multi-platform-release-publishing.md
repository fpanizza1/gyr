---
name: multi-platform-release-publishing
description: Use when publishing a multi-platform app release.
category: Ops
tags: release, github, updater, desktop, android, gyr
---

# Multi-platform release publishing

How to ship a versioned release of Gyr (Linux and Windows desktop, Android) and distribute through GitHub Releases with an in-app updater.

## Normalized tags and asset names (Gyr)

Always use these exact tag formats (non-prerelease):
- Desktop: `desktop-v<version>`
- Android: `android-v<version>`

Always use these exact asset names (never upload bare `gyr.exe` or `gyr-linux-x86_64`):
- Windows installer (required): `gyr-<version>-windows-x64-setup.exe`
- Windows portable: `gyr-<version>-windows-x64.exe`
- Linux binary: `gyr-<version>-linux-x64`
- Android APK: `gyr-arm64-v8a-release.apk` (or `gyr-<version>-android-arm64.apk` if the updater matches it)

## Build hosts and parallelism

Run independent builds in parallel (`delegate` subagents, background processes, or parallel tool calls) instead of one after another:
- **MiniPC (local)**: Linux (`cd app && cargo build --release --bin gyr`)
- **Horus (`fedee@192.168.68.115`, `~/Documents/gyr`)**:
  - Windows installer + portable: `cd ~/Documents/gyr/app/windows && ./build.sh` (runs `cargo build --release` and Inno Setup `gyr.iss`)
  - Android APK: `cd ~/Documents/gyr/app/android && ./build.sh`

## Rules

- Bump the version in `app/Cargo.toml` before tagging or building. Never overwrite an existing version tag.
- Always run `app/windows/build.sh` on Windows so the installer (`gyr-<version>-windows-x64-setup.exe`) is built and uploaded.
- Do not stop after tagging, pulling, or one of several builds. Finish all requested builds, copy artifacts, and publish all releases in one turn.
- Verify every uploaded release with `gh release view <tag> --json assets --jq '.assets[].name'`.

## Procedure

1. Bump `app/Cargo.toml`, commit, create tags (`desktop-v<version>`, `android-v<version>`), and push commit and tags.
2. Pull the commit on Horus (`ssh fedee@192.168.68.115 "cd ~/Documents/gyr && git pull"`).
3. Run Linux build (MiniPC), Windows build (`app/windows/build.sh` on Horus), and Android build (`app/android/build.sh` on Horus) in parallel.
4. Copy artifacts from Horus with `scp` and rename the Linux binary to `gyr-<version>-linux-x64`.
5. Publish `android-v<version>` and `desktop-v<version>` with `gh release create`.
6. Verify asset names with `gh release view` and report the release URLs.
