#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
APP_BUNDLE="$ROOT_DIR/DupFinder.app"
RELEASE_BUNDLE="$ROOT_DIR/apps/dupfinder-gui/src-tauri/target/release/bundle/macos/DupFinder.app"

if [ -d "$APP_BUNDLE" ]; then
  open "$APP_BUNDLE"
elif [ -d "$RELEASE_BUNDLE" ]; then
  open "$RELEASE_BUNDLE"
else
  cd "$ROOT_DIR/apps/dupfinder-gui"
  pnpm tauri dev
fi
