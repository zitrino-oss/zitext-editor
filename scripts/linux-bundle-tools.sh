#!/usr/bin/env bash
#
# Provide the tools that build the AppImage, with their checksums verified.
#
# `tauri build` downloads these tools itself and does not verify them, and one
# of them, appimagetool, downloads the AppImage runtime on its own. The runtime
# is the program that starts the AppImage on the user's computer. This script
# puts verified copies where Tauri looks before it downloads anything.
#
# Usage:
#   linux-bundle-tools.sh install
#       Fills Tauri's tool cache. In GitHub Actions it also sets the variables
#       that the build step needs:
#         LDAI_RUNTIME_FILE                 use this runtime, don't download one
#         TAURI_BUNDLER_TOOLS_GITHUB_MIRROR a dead address for what Tauri itself
#                                           downloads from github.com, so that a
#                                           tool that is missing here stops the
#                                           build instead of being used unverified
#       The dead address doesn't apply to downloads that the tools make on their
#       own, or to other hosts. For the runtime, verify-appimage covers that.
#   linux-bundle-tools.sh verify-appimage <file>
#       Fails if the AppImage does not start with the runtime pinned here. The
#       runtime may differ only where appimagetool writes the digest of the
#       contents.
#   linux-bundle-tools.sh check-cli
#       Fails if the installed Tauri CLI expects other tools than these.
#       Needs node_modules; downloads nothing.
#
# The file names, URLs and cache folders come from the Tauri CLI:
#   crates/tauri-bundler/src/bundle/linux/appimage/linuxdeploy.rs
# at the tag "@tauri-apps/cli-v<version in package-lock.json>".
#
# When Tauri changes a tool, or a checksum below no longer matches:
#   1. Read linuxdeploy.rs at that tag for the new names and URLs.
#   2. Look at the release page of the changed file and see why it changed. A
#      file that changes under an existing version tag deserves suspicion.
#   3. Download it, compare its SHA-256 with the digest on the release page,
#      and update this script through a normal pull request. For a new runtime,
#      also update the position of its digest section:
#        readelf -SW runtime-x86_64 | grep digest_md5
#   4. Run the "Release rehearsal" workflow before tagging.
#
# linuxdeploy's AppImage plugin is left out on purpose. Tauri would fetch it
# from a release that is replaced in place, but treats it as optional: without
# it, linuxdeploy uses the copy built into the file verified here. So the line
# "Download of AppImage plugin failed. Using older built-in version instead."
# is expected in the build log.

set -euo pipefail

LINUXDEPLOY_COMMIT="07333c6"
BINARY_RELEASES="https://github.com/tauri-apps/binary-releases/releases/download"

APPRUN_URL="$BINARY_RELEASES/apprun-old/AppRun-x86_64"
APPRUN_SHA256="f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f"

LINUXDEPLOY_URL="$BINARY_RELEASES/linuxdeploy-$LINUXDEPLOY_COMMIT/linuxdeploy-x86_64.AppImage"
LINUXDEPLOY_SHA256="36a2d7e274d12e1050d0e9ecfe11d339ed54720b2bec464c286d53f8b07f5c62"

RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
RUNTIME_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
# The ELF section .digest_md5 of this runtime: first byte and length.
RUNTIME_DIGEST_OFFSET=932096
RUNTIME_DIGEST_SIZE=16

CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/tauri"
RUNTIME="$CACHE/zitext-verified/runtime-x86_64"

fail() {
  echo "::error::$1" >&2
  exit 1
}

# fetch <url> <sha256> <destination>
fetch() {
  local url="$1" expected="$2" destination="$3" partial actual
  mkdir -p "$(dirname "$destination")"
  partial="$destination.partial"
  curl -fsSL --proto '=https' --retry 5 --retry-all-errors --connect-timeout 30 -o "$partial" "$url" \
    || fail "Could not download $url"
  actual="$(sha256sum "$partial" | cut -d ' ' -f 1)"
  if [ "$actual" != "$expected" ]; then
    rm -f "$partial"
    fail "Checksum mismatch for $url: expected $expected, got $actual. See scripts/linux-bundle-tools.sh for how to review and update it."
  fi
  chmod 755 "$partial"
  mv "$partial" "$destination"
  echo "Verified $destination"
}

install_tools() {
  [ "$(uname -s)-$(uname -m)" = "Linux-x86_64" ] || fail "These tools are for Linux on x86_64."
  local linuxdeploy="linuxdeploy-$LINUXDEPLOY_COMMIT-x86_64"

  fetch "$APPRUN_URL" "$APPRUN_SHA256" "$CACHE/AppRun-x86_64"
  fetch "$LINUXDEPLOY_URL" "$LINUXDEPLOY_SHA256" "$CACHE/$linuxdeploy/$linuxdeploy.AppImage"
  fetch "$RUNTIME_URL" "$RUNTIME_SHA256" "$RUNTIME"

  if [ -n "${GITHUB_ENV:-}" ]; then
    {
      echo "LDAI_RUNTIME_FILE=$RUNTIME"
      # Tauri puts the original URL in the path, so the query is only a hint for
      # whoever reads the failed build log.
      echo "TAURI_BUNDLER_TOOLS_GITHUB_MIRROR=http://127.0.0.1:9/?pin-it-in=scripts/linux-bundle-tools.sh"
    } >> "$GITHUB_ENV"
  fi
}

# appimagetool falls back to a download if it ever stops reading
# LDAI_RUNTIME_FILE, and nothing else in the build would show that.
verify_appimage() {
  local appimage="$1" actual size changed
  [ -f "$appimage" ] || fail "AppImage not found: $appimage"
  actual="$(sha256sum "$RUNTIME" | cut -d ' ' -f 1)"
  [ "$actual" = "$RUNTIME_SHA256" ] || fail "The runtime in $RUNTIME was changed during the build."
  size="$(stat -c %s "$RUNTIME")"
  # appimagetool writes a digest of the contents into its section of the runtime.
  # Count what differs anywhere else. cmp numbers the bytes from 1.
  changed="$({ cmp -l -n "$size" "$RUNTIME" "$appimage" || true; } \
    | awk -v start="$RUNTIME_DIGEST_OFFSET" -v end="$((RUNTIME_DIGEST_OFFSET + RUNTIME_DIGEST_SIZE))" \
      '$1 <= start || $1 > end { count++ } END { print count + 0 }')"
  if [ "$(stat -c %s "$appimage")" -le "$size" ] || [ "$changed" -ne 0 ]; then
    fail "$appimage was not built with the runtime pinned in scripts/linux-bundle-tools.sh ($changed bytes differ outside its digest section)."
  fi
  echo "$appimage starts with the pinned runtime."
}

check_cli() {
  local root cli expected
  root="$(cd "$(dirname "$0")/.." && pwd)"
  cli="$root/node_modules/@tauri-apps/cli-linux-x64-gnu/cli.linux-x64-gnu.node"
  [ -f "$cli" ] || fail "Tauri CLI for Linux not found: $cli"
  for expected in \
    "binary-releases/releases/download/apprun-old/AppRun-" \
    "binary-releases/releases/download/linuxdeploy-" \
    "$LINUXDEPLOY_COMMIT" \
    "TAURI_BUNDLER_TOOLS_GITHUB_MIRROR"; do
    grep -aqF -- "$expected" "$cli" \
      || fail "This version of the Tauri CLI no longer mentions \"$expected\". Update scripts/linux-bundle-tools.sh, or the next release will fail."
  done
  echo "The Tauri CLI expects the AppImage tools pinned in scripts/linux-bundle-tools.sh."
}

case "${1:-}" in
  install) install_tools ;;
  verify-appimage) verify_appimage "${2:?AppImage}" ;;
  check-cli) check_cli ;;
  *)
    echo "Usage: $0 install | verify-appimage <file> | check-cli" >&2
    exit 2
    ;;
esac
