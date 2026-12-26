#!/usr/bin/env bash
#
# Create a detached GPG signature, "<file>.asc", for each file and verify it.
#
# Usage: sign-linux.sh <file>...
# Reads GPG_PRIVATE_KEY (armored) and GPG_PASSPHRASE.

set -euo pipefail

: "${GPG_PRIVATE_KEY:?is not set}"
: "${GPG_PASSPHRASE:?is not set}"
[ "$#" -gt 0 ] || { echo "Usage: $0 <file>..." >&2; exit 2; }

# A keyring of its own, which is gone when the script ends.
GNUPGHOME="$(mktemp -d)"
export GNUPGHOME
trap 'gpgconf --kill all || true; rm -rf "$GNUPGHOME"' EXIT

echo "$GPG_PRIVATE_KEY" | gpg --batch --import
for file in "$@"; do
  gpg --batch --yes --pinentry-mode loopback --passphrase "$GPG_PASSPHRASE" \
    --detach-sign --armor "$file"
  gpg --verify "$file.asc" "$file"
done
