# Platform master key custody

`PLATFORM_SECRET_KEY` seals plugin credentials, payment credentials, OAuth
tokens and member model keys. Prefer a private file or a systemd credential over
a long-lived environment value.

Resolution order:

1. `PLATFORM_SECRET_KEY` (trimmed), or
2. `PLATFORM_SECRET_KEY_FILE` (an absolute regular file), or
3. `$CREDENTIALS_DIRECTORY/platform_secret_key` when systemd exposes it.

Setting both `PLATFORM_SECRET_KEY` and `PLATFORM_SECRET_KEY_FILE` is rejected as
ambiguous. The file must be a regular file, at most 4 KiB, and on Unix must not
be readable by group or others (`0600` or stricter); symlinks are refused. One
trailing newline is trimmed, and an empty value is rejected. Production requires
one of the three sources.

```ini
[Service]
LoadCredential=platform_secret_key:/run/secrets/platform-secret-key
```

A KMS or secret-manager sidecar can mount a short-lived file and point
`PLATFORM_SECRET_KEY_FILE` at it. This project does not yet call a cloud KMS
API directly, so key rotation while the process is running is not claimed:
restart the API after the mounted secret changes. Values sealed with a previous
key require the previous key to remain available during a planned re-seal.

## Local Vault key-custody profile

A Docker Compose profile starts a local Vault container and a one-shot
`kms-init` container. `kms-init` creates a 48-byte master key in Vault KV and
stages it as a `0600` regular file in a shared volume; the API mounts that
volume read-only and reads `PLATFORM_SECRET_KEY_FILE`. This exercises the same
custody contract as a production secret-manager sidecar without pretending to
call a cloud KMS API.

```sh
export VAULT_DEV_ROOT_TOKEN_ID="$(openssl rand -hex 16)"
docker compose -f docker-compose.yml -f docker-compose.kms.yml \
  --profile kms up --build
```

The Vault process above is a development server and keeps its data in memory;
do not treat it as production key management. A production deployment should
use a sealed, persistent Vault or a real KMS/HSM and mount a short-lived key
file. Replacing the key after data has been sealed requires the old key during
a planned re-seal, and a running API must be restarted to pick up the new file.
