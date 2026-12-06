#!/bin/sh
# Rotate the local KMS key-encryption key without restarting the API.
#
# The new KEK is written to the shared secrets volume, then the KMS re-wraps
# the existing data key under it. The data key never changes, so the API keeps
# serving sealed values with the key it already fetched at startup. If the
# rewrap request fails, the previous KEK is restored before exiting.
set -eu

: "${KMS_SECRET_DIR:?KMS_SECRET_DIR is required}"
: "${KMS_URL:?KMS_URL is required}"

umask 077
token="$(cat "$KMS_SECRET_DIR/token")"
previous="$KMS_SECRET_DIR/kek.previous"
next="$KMS_SECRET_DIR/kek.next"

cp "$KMS_SECRET_DIR/kek" "$previous"
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$next"
chmod 600 "$next"
mv "$next" "$KMS_SECRET_DIR/kek"
chmod 600 "$KMS_SECRET_DIR/kek"

response="$KMS_SECRET_DIR/rewrap-response"
if wget --quiet --header "Authorization: Bearer $token" \
  --post-data "" -O "$response" \
  "$KMS_URL/v1/keys/platform-master-key/rewrap"; then
  rm -f "$previous" "$response"
  echo "local KMS KEK rotated; the data key and API process are unchanged"
else
  mv "$previous" "$KMS_SECRET_DIR/kek"
  chmod 600 "$KMS_SECRET_DIR/kek"
  echo "local KMS KEK rotation failed; restored the previous KEK" >&2
  exit 1
fi
