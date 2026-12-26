#!/usr/bin/env bash
#
# Hand release files from one workflow job to the next without trusting the
# artifact storage in between: a job passes on the SHA-256 of its files as a job
# output, and the next job checks what it downloaded against that.
#
# Usage:
#   release-files.sh output <name> <file>...
#       Sets the step output <name> to one "<sha256>  <file name>" line per file.
#   release-files.sh verify <folder>
#       Checks that the folder holds exactly the files listed in $CHECKSUMS.
#       Hidden files count too.
#   release-files.sh check-list <version>
#       Checks that $CHECKSUMS lists exactly the files of a complete release,
#       and prints the lines of the installers.
#   release-files.sh sidecars <folder>
#       Writes "<installer>.sha256" for every installer listed in $CHECKSUMS.
#
# Runs on macOS, Linux, and Git Bash on Windows.

set -euo pipefail

fail() {
  echo "::error::$1" >&2
  exit 1
}

sha256() {
  local line
  if [ "$(uname -s)" = "Darwin" ]; then
    line="$(shasum -a 256 < "$1")" || return 1
  else
    line="$(sha256sum < "$1")" || return 1
  fi
  printf '%s\n' "${line%% *}"
}

# The non-empty lines of $CHECKSUMS, sorted by file name.
listed() {
  local lines
  lines="$(printf '%s\n' "${CHECKSUMS:-}" | tr -d '\r' | sed '/^[[:space:]]*$/d')"
  [ -n "$lines" ] || fail "The previous job passed on no checksums."
  if grep -Ev '^[0-9a-f]{64}  [A-Za-z0-9][A-Za-z0-9._+-]*$' <<< "$lines" >&2; then
    fail "The previous job passed on a malformed checksum line."
  fi
  printf '%s\n' "$lines" | LC_ALL=C sort -k 2
}

sum_files() {
  local file hash
  [ "$#" -gt 0 ] || fail "No files were given."
  for file in "$@"; do
    [ -f "$file" ] || fail "File not found: $file"
    hash="$(sha256 "$file")" || fail "Could not read $file"
    printf '%s  %s\n' "$hash" "$(basename "$file")"
  done
}

set_output() {
  local name="$1" lines
  shift
  lines="$(sum_files "$@")"
  printf '%s\n' "$lines"
  printf '%s<<END_OF_CHECKSUMS\n%s\nEND_OF_CHECKSUMS\n' "$name" "$lines" \
    >> "${GITHUB_OUTPUT:?is not set}"
}

verify_folder() {
  local folder="$1" expected actual entry
  expected="$(listed)"
  actual="$(
    shopt -s dotglob nullglob
    for entry in "$folder"/*; do sum_files "$entry"; done | LC_ALL=C sort -k 2
  )"
  if [ "$actual" != "$expected" ]; then
    printf 'Expected:\n%s\nFound:\n%s\n' "$expected" "$actual" >&2
    fail "The downloaded files are not the ones the previous job produced."
  fi
  printf 'Verified:\n%s\n' "$actual"
}

check_list() {
  local version="$1" lines names expected
  lines="$(listed)"
  names="$(printf '%s\n' "$lines" | cut -d ' ' -f 3)"
  expected="$(LC_ALL=C sort <<LIST
ZITEXT-$version-macOS-arm64.dmg
ZITEXT-$version-macOS-x64.dmg
ZITEXT-$version-Windows-x64.msi
ZITEXT-$version-Windows-x64.exe
ZITEXT-$version-Linux-x64.AppImage
ZITEXT-$version-Linux-x64.AppImage.asc
ZITEXT-$version-Linux-amd64.deb
ZITEXT-$version-Linux-amd64.deb.asc
LIST
)"
  if [ "$names" != "$expected" ]; then
    printf 'Expected:\n%s\nFound:\n%s\n' "$expected" "$names" >&2
    fail "This is not a complete set of release files."
  fi
  printf '%s\n' "$lines" | grep -v '\.asc$'
}

write_sidecars() {
  local folder="$1" lines line name
  lines="$(listed)"
  while IFS= read -r line; do
    name="${line##* }"
    case "$name" in
      *.asc) ;;
      *) printf '%s\n' "$line" > "$folder/$name.sha256" ;;
    esac
  done <<< "$lines"
}

command="${1:-}"
[ "$#" -gt 0 ] && shift
case "$command" in
  output) set_output "${1:?name}" "${@:2}" ;;
  verify) verify_folder "${1:?folder}" ;;
  check-list) check_list "${1:?version}" ;;
  sidecars) write_sidecars "${1:?folder}" ;;
  *)
    echo "Usage: $0 output <name> <file>... | verify <folder> | check-list <version> | sidecars <folder>" >&2
    exit 2
    ;;
esac
