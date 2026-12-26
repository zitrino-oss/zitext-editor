#!/usr/bin/env bash
#
# Publish the files of a release to the download bucket: every file first, then
# latest.json, so the website and the in-app update check never point at a file
# that isn't there yet.
#
# The files of a published version are never replaced. If latest.json already
# names this version, the script succeeds without uploading anything when the
# bucket holds the same files, and fails when it doesn't. So a publishing job
# that stopped halfway can be run again.
#
# Usage: publish-downloads.sh <version> <folder>
# Reads R2_BUCKET_NAME. Needs the rclone remote from setup-rclone.sh. Run it
# from the root of the repository.

set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "Usage: $0 <version> <folder>" >&2
  exit 2
fi

fail() {
  echo "::error::$1" >&2
  exit 1
}

VERSION="$1"
FOLDER="$2"
BUCKET="r2:${R2_BUCKET_NAME:?is not set}"

shopt -s nullglob
FILES=("$FOLDER"/*)
[ "${#FILES[@]}" -gt 0 ] || fail "No files to publish in $FOLDER"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# Returns if this version may be published. Ends the script if it is already
# published, or not newer than the published one.
check_published_version() {
  local published
  rclone lsf "$BUCKET/" --files-only --include latest.json > "$WORK/root-files.txt"
  if ! grep -Fxq latest.json "$WORK/root-files.txt"; then
    node scripts/verify-release-version.mjs "$VERSION"
    return
  fi

  # A listed file must be readable. A network or authentication error stops the
  # script here and can't pass for "nothing is published yet".
  rclone cat "$BUCKET/latest.json" > "$WORK/published.json"
  published="$(node -p 'JSON.parse(fs.readFileSync(process.argv[1], "utf8")).version' "$WORK/published.json")"
  if [ "$published" = "$VERSION" ]; then
    # --download compares the contents. Without it, rclone settles for the size
    # of a file that has no usable hash.
    if rclone check "$FOLDER" "$BUCKET/v$VERSION" --one-way --download; then
      echo "Version $VERSION is already published with the same files. Nothing to upload."
      exit 0
    fi
    fail "Version $VERSION is already published, and its files are not the same as these or could not be compared (see above). Published files are not replaced. To change them, release a new version."
  fi
  node scripts/verify-release-version.mjs "$VERSION" "$WORK/published.json"
}

check_published_version

for file in "${FILES[@]}"; do
  rclone copy "$file" "$BUCKET/v$VERSION/" -v
done

cat > "$WORK/latest.json" <<JSON
{
  "version": "$VERSION",
  "releaseDate": "$(date -u +%Y-%m-%d)",
  "downloads": {
    "macOS-arm64":        "ZITEXT-$VERSION-macOS-arm64.dmg",
    "macOS-x64":          "ZITEXT-$VERSION-macOS-x64.dmg",
    "Windows-x64-msi":    "ZITEXT-$VERSION-Windows-x64.msi",
    "Windows-x64-exe":    "ZITEXT-$VERSION-Windows-x64.exe",
    "Linux-x64-AppImage": "ZITEXT-$VERSION-Linux-x64.AppImage",
    "Linux-amd64-deb":    "ZITEXT-$VERSION-Linux-amd64.deb"
  }
}
JSON

# Again, because the uploads take a while. The concurrency group of the release
# workflow keeps two releases from getting between this check and the copy.
check_published_version
rclone copy "$WORK/latest.json" "$BUCKET/" -v
echo "Published latest.json for v$VERSION"
