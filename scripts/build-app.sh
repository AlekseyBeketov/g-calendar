#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/dist/g-calendar.app"
BUILD_ROOT="$ROOT/.build/g-calendar"
BUILD_DIR="$BUILD_ROOT/run-$$"
CARGO_TARGET_DIR="$BUILD_ROOT/cargo-target"
STAGE="$BUILD_DIR/g-calendar.app"
BACKUP=""

restore_previous_app() {
  if [[ -n "$BACKUP" && -e "$BACKUP" && ! -e "$APP" ]]; then
    mv "$BACKUP" "$APP"
  fi
}
trap restore_previous_app EXIT

mkdir -p "$BUILD_DIR" "$STAGE/Contents/MacOS" "$STAGE/Contents/Resources" "$ROOT/dist"

if [[ -e "$APP" && ! -f "$APP/Contents/Resources/g-calendar-build-origin.txt" ]]; then
  printf '%s\n' "Refusing to replace an app bundle not created by scripts/build-app.sh: $APP" >&2
  exit 2
fi

ICON_DIGEST="$(/usr/bin/shasum -a 256 "$ROOT/resources/AppIcon.icns" | /usr/bin/cut -d ' ' -f 1)"
# Give changed artwork a new resource URL instead of reusing a cached icon name.
ICON_NAME="WorkspaceIcon-${ICON_DIGEST:0:12}"
cp "$ROOT/resources/AppIcon.icns" "$STAGE/Contents/Resources/$ICON_NAME.icns"
cp -R "$ROOT/resources/AuthorSupport" "$STAGE/Contents/Resources/AuthorSupport"
cp "$ROOT/resources/GoogleSignIn/g-logo.png" "$STAGE/Contents/Resources/GoogleSignInLogo.png"

CARGO_PROFILE="release"
CARGO_BUILD_ARGS=(--manifest-path "$ROOT/Cargo.toml" --locked --target aarch64-apple-darwin)
if [[ "${G_CALENDAR_DEBUG_BUILD:-0}" == "1" ]]; then
  CARGO_PROFILE="debug"
  CARGO_BUILD_ARGS+=(--profile dev)
else
  CARGO_BUILD_ARGS+=(--release)
fi
MACOSX_DEPLOYMENT_TARGET=13.0 CARGO_TARGET_DIR="$CARGO_TARGET_DIR" \
  cargo build "${CARGO_BUILD_ARGS[@]}"
cp "$CARGO_TARGET_DIR/aarch64-apple-darwin/$CARGO_PROFILE/g-calendar" "$STAGE/Contents/MacOS/g-calendar"

cp "$ROOT/resources/Info.plist" "$STAGE/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleIconFile $ICON_NAME" "$STAGE/Contents/Info.plist"
# Use the same signed update channel and native identifier as 0.2.x.
SPARKLE_ROOT="$("$ROOT/scripts/fetch-sparkle.sh")"
mkdir -p "$STAGE/Contents/Frameworks"
/usr/bin/ditto "$SPARKLE_ROOT/Sparkle.framework" "$STAGE/Contents/Frameworks/Sparkle.framework"
cp "$SPARKLE_ROOT/LICENSE" "$STAGE/Contents/Resources/Sparkle-LICENSE.txt"
printf '%s\n' 'built-by=scripts/build-app.sh' > "$STAGE/Contents/Resources/g-calendar-build-origin.txt"
/usr/bin/plutil -lint "$STAGE/Contents/Info.plist"
BUNDLE_IDENTIFIER="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$STAGE/Contents/Info.plist")"
if [[ -z "$BUNDLE_IDENTIFIER" ]]; then
  printf '%s\n' "CFBundleIdentifier is missing from Info.plist" >&2
  exit 2
fi
# Use a local ad-hoc signature whose identifier matches the app bundle.
# This is not Developer ID signing, notarization, or a release signature.
/usr/bin/codesign --force --sign - --identifier "$BUNDLE_IDENTIFIER" "$STAGE"
/usr/bin/codesign --verify --deep --strict "$STAGE"

if [[ -e "$APP" ]]; then
  # Keep rollback data without advertising another application to Launch Services.
  BACKUP="$BUILD_DIR/previous-g-calendar.build-backup"
  mv "$APP" "$BACKUP"
fi
mv "$STAGE" "$APP"
BACKUP=""
printf 'APP_BUNDLE=%s\n' "$APP"
/usr/bin/file "$APP/Contents/MacOS/g-calendar"
