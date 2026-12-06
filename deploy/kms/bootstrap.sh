#!/bin/sh
# Provision the platform master key into a shared Docker volume.
#
# This is a local key-custody sidecar for docker compose. Vault stores the key
# at rest; the API only ever sees the short-lived 0600 file mounted from the
# shared volume. It is not a cloud KMS API integration and it does not rotate
# keys while the API is running.
set -eu

: "${VAULT_ADDR:?VAULT_ADDR is required}"
: "${VAULT_TOKEN:?VAULT_TOKEN is required}"
: "${PLATFORM_KEY_FILE:?PLATFORM_KEY_FILE is required}"

attempt=0
until vault status >/dev/null 2>&1; do
  attempt=$((attempt + 1))
  if [ "$attempt" -ge 60 ]; then
    echo "vault did not become ready" >&2
    exit 1
  fi
  sleep 1
done

# Dev-mode Vault mounts secret/ as KV v2. Keep the enable step idempotent for
# non-dev deployments that disable the default mount.
vault secrets enable -path=secret kv-v2 >/dev/null 2>&1 || true

if ! vault kv get secret/platform-master-key >/dev/null 2>&1; then
  key=$(head -c 48 /dev/urandom | base64 | tr -d '\n')
  vault kv put secret/platform-master-key value="$key" >/dev/null
  echo "created platform master key in Vault"
fi

umask 077
directory=$(dirname "$PLATFORM_KEY_FILE")
mkdir -p "$directory"
temporary=$(mktemp "$directory/.platform-master-key.XXXXXX")
trap 'rm -f "$temporary"' EXIT INT TERM
vault kv get -field=value secret/platform-master-key >"$temporary"
if [ ! -s "$temporary" ]; then
  echo "vault returned an empty platform master key" >&2
  exit 1
fi
chmod 600 "$temporary"
mv "$temporary" "$PLATFORM_KEY_FILE"
trap - EXIT INT TERM
echo "platform master key is staged at $PLATFORM_KEY_FILE"
