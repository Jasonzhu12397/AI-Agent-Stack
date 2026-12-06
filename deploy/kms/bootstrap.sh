#!/bin/sh
# Generate the local KMS key-encryption key and bearer token once.
#
# The KEK never enters an environment variable and is only mounted into the
# KMS container. The API receives just the token file and the wrapped data key
# through the KMS unwrap endpoint.
set -eu

: "${KMS_SECRET_DIR:?KMS_SECRET_DIR is required}"
mkdir -p "$KMS_SECRET_DIR"
umask 077

make_hex() {
  head -c "$1" /dev/urandom | od -An -tx1 | tr -d ' \n'
}

if [ ! -s "$KMS_SECRET_DIR/kek" ]; then
  make_hex 32 > "$KMS_SECRET_DIR/kek"
fi
if [ ! -s "$KMS_SECRET_DIR/token" ]; then
  make_hex 48 > "$KMS_SECRET_DIR/token"
fi
chmod 600 "$KMS_SECRET_DIR/kek" "$KMS_SECRET_DIR/token"
echo "local KMS credentials are staged in $KMS_SECRET_DIR"
