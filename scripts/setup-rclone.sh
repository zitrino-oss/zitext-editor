#!/usr/bin/env bash
#
# Install rclone, with its checksum verified, and give it a remote named "r2"
# for the download bucket. For the Linux runners of the release workflow.
#
# Reads R2_ACCOUNT_ID, R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY.

set -euo pipefail

: "${R2_ACCOUNT_ID:?is not set}"
: "${R2_ACCESS_KEY_ID:?is not set}"
: "${R2_SECRET_ACCESS_KEY:?is not set}"

RCLONE_VERSION="v1.74.3"
RCLONE_SHA256="dbee7ccd7a5d617e4ed4cd4555c16669b511abfe8d31164f61be35ac9e999bd2"
RCLONE_NAME="rclone-$RCLONE_VERSION-linux-amd64"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

curl -fsSL --proto '=https' --retry 5 --retry-all-errors --connect-timeout 30 \
  -o "$WORK/rclone.zip" "https://downloads.rclone.org/$RCLONE_VERSION/$RCLONE_NAME.zip"
echo "$RCLONE_SHA256  $WORK/rclone.zip" | sha256sum -c -
unzip -q "$WORK/rclone.zip" -d "$WORK"
sudo install -m 755 -D "$WORK/$RCLONE_NAME/rclone" /usr/local/bin/rclone

umask 077
mkdir -p ~/.config/rclone
cat > ~/.config/rclone/rclone.conf <<CONFIG
[r2]
type = s3
provider = Cloudflare
access_key_id = $R2_ACCESS_KEY_ID
secret_access_key = $R2_SECRET_ACCESS_KEY
endpoint = https://$R2_ACCOUNT_ID.r2.cloudflarestorage.com
acl = public-read
no_check_bucket = true
CONFIG
