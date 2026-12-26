#!/usr/bin/env bash
#
# Sign an unsigned "ZITEXT Editor.app" and wrap it in a disk image.
#
# The release workflow builds the app in a job that holds no credentials and
# runs this script in a separate job that holds the Developer ID certificate.
# So this script must only use tools that come with macOS and Xcode: never npm,
# cargo, or anything taken from the build job other than the app itself.
#
# It repeats what `tauri build` does in CI (tauri-bundler, src/bundle/macos):
# the same codesign options, and the same disk image steps without the Finder
# window layout, which Tauri also skips when CI=true. If tauri.conf.json starts
# using bundle.macOS.dmg, frameworks, files or external binaries, update this
# script to match.
#
# Usage: package-macos.sh <app.tar.gz> <arm64|x64> <identity> <output.dmg>
#
# To try it locally, build with
#   npm run tauri build -- --bundles app --no-sign
# archive the app as the build workflow does, and pass "-" as the identity.

set -euo pipefail

if [ "$#" -ne 4 ]; then
  echo "Usage: $0 <app.tar.gz> <arm64|x64> <identity> <output.dmg>" >&2
  exit 2
fi

fail() {
  echo "::error::$1" >&2
  exit 1
}

ARCHIVE="$1"
ARCH="$2"
IDENTITY="$3"
OUTPUT="$4"

case "$ARCH" in
  arm64) MACHO_ARCH="arm64" ;;
  x64) MACHO_ARCH="x86_64" ;;
  *) fail "Unknown architecture: $ARCH" ;;
esac

[ -n "$IDENTITY" ] || fail "No signing identity was given."
[ -f "$ARCHIVE" ] || fail "App archive not found: $ARCHIVE"
[ ! -e "$OUTPUT" ] || fail "Output already exists: $OUTPUT"

TAURI_DIR="$(cd "$(dirname "$0")/../src-tauri" && pwd)"
CONFIG="$TAURI_DIR/tauri.conf.json"

# Prints a value from tauri.conf.json, or nothing if it is not set.
config() {
  plutil -extract "$1" raw -o - "$CONFIG" 2>/dev/null || true
}

PRODUCT_NAME="$(config productName)"
IDENTIFIER="$(config identifier)"
VERSION="$(config version)"
ENTITLEMENTS="$(config bundle.macOS.entitlements)"
if [ -z "$PRODUCT_NAME" ] || [ -z "$IDENTIFIER" ] || [ -z "$VERSION" ]; then
  fail "Could not read productName, identifier and version from $CONFIG"
fi

WORK="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/package-macos.XXXXXX")" && pwd -P)"
MOUNT_POINT="$WORK/mount"

detach() {
  local attempt
  for attempt in 1 2 3 4 5; do
    if hdiutil detach "$MOUNT_POINT"; then
      return 0
    fi
    # Spotlight or a security scan can hold the volume for a moment.
    echo "Volume is busy (attempt $attempt), retrying..."
    sleep $((attempt * 2))
  done
  hdiutil detach -force "$MOUNT_POINT"
}

cleanup() {
  if [ -d "$MOUNT_POINT" ] && mount | grep -F " on $MOUNT_POINT " >/dev/null; then
    hdiutil detach -force "$MOUNT_POINT" || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

# --- Unpack and check the app -----------------------------------------------

STAGING="$WORK/staging"
APP="$STAGING/$PRODUCT_NAME.app"
mkdir "$STAGING" "$MOUNT_POINT"
tar -xzf "$ARCHIVE" -C "$STAGING"

if [ "$(ls -A "$STAGING")" != "$PRODUCT_NAME.app" ] || [ ! -d "$APP" ] || [ -L "$APP" ]; then
  ls -lA "$STAGING" >&2
  fail "The archive must contain exactly one folder, \"$PRODUCT_NAME.app\"."
fi

# Before anything in the app is read: a link could lead to a file of this machine.
UNEXPECTED="$(find "$APP" ! -type f ! -type d)"
[ -z "$UNEXPECTED" ] || fail "Only files and folders are expected in the app, found: $UNEXPECTED"

plist() {
  plutil -extract "$1" raw -o - "$APP/Contents/Info.plist"
}

# Prints a value from Info.plist that is used as a file name. With a "/" in it,
# it could name a file outside the app.
plist_file_name() {
  local value
  value="$(plist "$1")" || fail "Info.plist has no $1"
  case "$value" in
    '' | */*) fail "$1 in Info.plist is not a file name: \"$value\"" ;;
  esac
  printf '%s\n' "$value"
}

EXECUTABLE_NAME="$(plist_file_name CFBundleExecutable)"
ICON_NAME="$(plist_file_name CFBundleIconFile)"
EXECUTABLE="$APP/Contents/MacOS/$EXECUTABLE_NAME"
ICON="$APP/Contents/Resources/$ICON_NAME"
[ -f "$ICON" ] || fail "App icon not found: $ICON"
[ -x "$EXECUTABLE" ] || fail "Main executable is missing or not executable: $EXECUTABLE"
[ "$(plist CFBundleIdentifier)" = "$IDENTIFIER" ] || fail "Unexpected bundle identifier: $(plist CFBundleIdentifier)"
[ "$(plist CFBundleShortVersionString)" = "$VERSION" ] || fail "App version is $(plist CFBundleShortVersionString), expected $VERSION"
[ "$(lipo -archs "$EXECUTABLE")" = "$MACHO_ARCH" ] || fail "App is built for $(lipo -archs "$EXECUTABLE"), expected $MACHO_ARCH"

# Nested code has to be signed before the app that contains it. There is none
# today, so stop instead of producing something that notarization would reject.
while IFS= read -r -d '' path; do
  if [ "$path" != "$EXECUTABLE" ] && file -b "$path" | grep -F 'Mach-O' >/dev/null; then
    fail "Unexpected nested code in the app: $path. Teach scripts/package-macos.sh to sign it first."
  fi
done < <(find "$APP" -type f -print0)

# --- Sign the app -----------------------------------------------------------

SIGN_APP=(codesign --force -s "$IDENTITY" --options runtime)
if [ -n "$ENTITLEMENTS" ]; then
  SIGN_APP+=(--entitlements "$TAURI_DIR/$ENTITLEMENTS")
fi

# Extended attributes can make codesign fail.
xattr -crs "$APP"
"${SIGN_APP[@]}" "$EXECUTABLE"
"${SIGN_APP[@]}" "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

# --- Create the disk image --------------------------------------------------

WRITABLE_DMG="$WORK/writable.dmg"
hdiutil create -srcfolder "$STAGING" -volname "$PRODUCT_NAME" -fs HFS+ \
  -fsargs "-c c=64,a=16,e=16" -format UDRW "$WRITABLE_DMG"

# Leave room for the volume icon and the file system's own bookkeeping.
SIZE_MB="$(($(stat -f %z "$WRITABLE_DMG") / 1000000 + 21))"
hdiutil resize -size "${SIZE_MB}m" "$WRITABLE_DMG"

hdiutil attach -mountpoint "$MOUNT_POINT" -readwrite -noverify -noautoopen -nobrowse "$WRITABLE_DMG"
ln -s /Applications "$MOUNT_POINT/Applications"
cp "$ICON" "$MOUNT_POINT/.VolumeIcon.icns"
SetFile -c icnC "$MOUNT_POINT/.VolumeIcon.icns"
chmod -Rf go-w "$MOUNT_POINT" || true
SetFile -a C "$MOUNT_POINT"
rm -rf "$MOUNT_POINT/.fseventsd" || true
detach

# The signature takes its identifier from this file name, so use Tauri's.
case "$ARCH" in
  arm64) SIGNED_DMG="$WORK/${PRODUCT_NAME}_${VERSION}_aarch64.dmg" ;;
  x64) SIGNED_DMG="$WORK/${PRODUCT_NAME}_${VERSION}_x64.dmg" ;;
esac
hdiutil convert "$WRITABLE_DMG" -format UDZO -imagekey zlib-level=9 -o "$SIGNED_DMG"

# An ad-hoc signature on a disk image means nothing, so Tauri skips it too.
if [ "$IDENTITY" != "-" ]; then
  codesign --force -s "$IDENTITY" "$SIGNED_DMG"
  codesign --verify --strict --verbose=2 "$SIGNED_DMG"
fi

mv "$SIGNED_DMG" "$OUTPUT"
echo "Created $OUTPUT"
