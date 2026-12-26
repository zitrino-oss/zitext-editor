#!/usr/bin/env bash
#
# Build, sign and package ZITEXT Editor for the Mac App Store.
#
# The store build is the normal app with src-tauri/tauri.appstore.conf.json on
# top: it runs in the App Sandbox and never checks for updates itself. It is
# made by hand on a Mac that has the certificates, not by the release workflow.
#
# Usage: package-macos-appstore.sh <build> <profile> <app identity> <installer identity>
#        package-macos-appstore.sh --test <output folder>
#
#   build               A whole number, higher than that of every earlier
#                       upload, also of older versions (CFBundleVersion).
#   profile             The "Mac App Store Connect" provisioning profile.
#   app identity        "Apple Distribution: ..."
#   installer identity  "3rd Party Mac Developer Installer: ..."
#
# The package is written to the current folder. Upload it with Apple's
# Transporter app.
#
# --test needs no certificate. It makes "ZITEXT Store Test.app", signed for this
# Mac only. It has an identifier of its own, so that it can't touch the data of
# an installed copy. A new test build can't open files that an older one
# remembered, and macOS may ask before it uses the older one's data.
#
# Both processors are supported in one app, so Rust needs both targets:
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin

set -euo pipefail

fail() {
  echo "error: $1" >&2
  exit 1
}

usage() {
  sed -n 's/^# \{0,1\}//; /^Usage:/,/^Transporter/p' "$0" >&2
  exit 2
}

TEST=0
if [ "${1:-}" = "--test" ]; then
  [ "$#" -eq 2 ] || usage
  TEST=1
  BUILD=1
  OUTPUT_DIR="$2"
  [ -d "$OUTPUT_DIR" ] || fail "Not a folder: $OUTPUT_DIR"
else
  [ "$#" -eq 4 ] || usage
  BUILD="$1"
  PROFILE="$2"
  APP_IDENTITY="$3"
  INSTALLER_IDENTITY="$4"
  OUTPUT_DIR="$PWD"
  [[ "$BUILD" =~ ^[1-9][0-9]*$ ]] || fail "The build must be a whole number: $BUILD"
  [ -f "$PROFILE" ] || fail "Provisioning profile not found: $PROFILE"
  PROFILE="$(cd "$(dirname "$PROFILE")" && pwd)/$(basename "$PROFILE")"
fi
OUTPUT_DIR="$(cd "$OUTPUT_DIR" && pwd)"
TEST_NAME="ZITEXT Store Test"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CONFIG="$ROOT/src-tauri/tauri.conf.json"
STORE_CONFIG="$ROOT/src-tauri/tauri.appstore.conf.json"
PRODUCT_NAME="$(plutil -extract productName raw -o - "$CONFIG")"
IDENTIFIER="$(plutil -extract identifier raw -o - "$CONFIG")"
VERSION="$(plutil -extract version raw -o - "$CONFIG")"
ENTITLEMENTS_SOURCE="$ROOT/src-tauri/$(plutil -extract bundle.macOS.entitlements raw -o - "$STORE_CONFIG")"

if [ "$TEST" -eq 1 ]; then
  RESULT="$OUTPUT_DIR/$TEST_NAME.app"
else
  RESULT="$OUTPUT_DIR/ZITEXT-$VERSION-$BUILD-macOS-AppStore.pkg"
fi
[ ! -e "$RESULT" ] || fail "Output already exists: $RESULT"

WORK="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/package-appstore.XXXXXX")" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT
APP="$WORK/$PRODUCT_NAME.app"
ENTITLEMENTS="$WORK/entitlements.plist"
cp "$ENTITLEMENTS_SOURCE" "$ENTITLEMENTS"

# --- Check the profile before the long build --------------------------------

if [ "$TEST" -eq 0 ]; then
  security cms -D -i "$PROFILE" -o "$WORK/profile.plist"
  profile() {
    /usr/libexec/PlistBuddy -c "Print :$1" "$WORK/profile.plist" 2>/dev/null
  }
  TEAM="$(profile TeamIdentifier:0)" || fail "The profile names no team."
  APP_ID="$(profile Entitlements:com.apple.application-identifier)" ||
    fail "This is not a profile for a Mac app."
  [ "$APP_ID" = "$TEAM.$IDENTIFIER" ] || fail "The profile is for $APP_ID, not for $TEAM.$IDENTIFIER"
  if profile ProvisionedDevices >/dev/null || profile ProvisionsAllDevices >/dev/null; then
    fail "This is not a profile for the Mac App Store."
  fi
  EXPIRES="$(plutil -extract ExpirationDate raw -o - "$WORK/profile.plist")"
  [[ "$EXPIRES" > "$(date -u +%Y-%m-%dT%H:%M:%SZ)" ]] || fail "The profile expired on $EXPIRES"

  # The store accepts the app only if it names who it belongs to.
  /usr/libexec/PlistBuddy \
    -c "Add :com.apple.application-identifier string $APP_ID" \
    -c "Add :com.apple.developer.team-identifier string $TEAM" "$ENTITLEMENTS"
fi

# --- Build ------------------------------------------------------------------

cd "$ROOT"
npm run tauri build -- --target universal-apple-darwin --bundles app --no-sign \
  --config "$STORE_CONFIG"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/src-tauri/target}"
# A copy, so that the build output stays as it is.
ditto "$TARGET_DIR/universal-apple-darwin/release/bundle/macos/$PRODUCT_NAME.app" "$APP"

# --- Check what was built ---------------------------------------------------

INFO="$APP/Contents/Info.plist"
plist() {
  plutil -extract "$1" raw -o - "$INFO" || fail "Info.plist has no $1"
}
EXECUTABLE="$APP/Contents/MacOS/$(plist CFBundleExecutable)"
[ "$(plist CFBundleIdentifier)" = "$IDENTIFIER" ] || fail "Unexpected bundle identifier"
[ "$(plist CFBundleShortVersionString)" = "$VERSION" ] || fail "Unexpected version"
[ "$(plist LSApplicationCategoryType)" = "public.app-category.developer-tools" ] ||
  fail "Unexpected category"
[ "$(plist ITSAppUsesNonExemptEncryption)" = "false" ] ||
  fail "The statement about encryption is missing from Info.plist"
if plutil -extract NSAppTransportSecurity xml1 -o /dev/null "$INFO" 2>/dev/null; then
  fail "Info.plist has an exception for insecure connections"
fi
for ARCH in arm64 x86_64; do
  lipo "$EXECUTABLE" -verify_arch "$ARCH" || fail "The app is not built for $ARCH"
done
while IFS= read -r -d '' path; do
  if [ "$path" != "$EXECUTABLE" ] && file -b "$path" | grep -F 'Mach-O' >/dev/null; then
    fail "Unexpected nested code in the app: $path. Teach this script to sign it first."
  fi
done < <(find "$APP" -type f -print0)

# --- Sign -------------------------------------------------------------------

plutil -replace CFBundleVersion -string "$BUILD" "$INFO"
if [ "$TEST" -eq 1 ]; then
  APP_IDENTITY="-"
  plutil -replace CFBundleIdentifier -string "$IDENTIFIER.storetest" "$INFO"
  plutil -replace CFBundleName -string "$TEST_NAME" "$INFO"
  plutil -replace CFBundleDisplayName -string "$TEST_NAME" "$INFO"
  # Files must keep opening in the installed app.
  plutil -remove CFBundleDocumentTypes "$INFO"
else
  cp "$PROFILE" "$APP/Contents/embedded.provisionprofile"
fi

# The store refuses files that only their owner can read. A profile is often
# kept like that.
chmod -R u+rwX,go+rX,go-w "$APP"
# Extended attributes can make codesign fail, and the store refuses files that
# are marked as downloaded, which the profile is.
xattr -crs "$APP"
codesign --force --sign "$APP_IDENTITY" --options runtime \
  --entitlements "$ENTITLEMENTS" "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"
SIGNED="$(codesign --display --entitlements - --xml "$APP" 2>/dev/null)"
for KEY in $(/usr/libexec/PlistBuddy -c Print "$ENTITLEMENTS" | sed -n 's/^ *\([a-z.-]*\) = .*/\1/p'); do
  case "$SIGNED" in
    *"<key>$KEY</key>"*) ;;
    *) fail "The signed app lacks the entitlement $KEY" ;;
  esac
done

if [ "$TEST" -eq 1 ]; then
  ditto "$APP" "$RESULT"
  echo "Created $RESULT"
  exit 0
fi

# --- Package ----------------------------------------------------------------

productbuild --component "$APP" /Applications --sign "$INSTALLER_IDENTITY" "$WORK/app.pkg"
pkgutil --check-signature "$WORK/app.pkg"
mv "$WORK/app.pkg" "$RESULT"
echo "Created $RESULT"
