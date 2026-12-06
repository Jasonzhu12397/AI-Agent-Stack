# Platform master key custody

`PLATFORM_SECRET_KEY` seals plugin credentials, payment credentials, OAuth
tokens and member model keys. Prefer a private file or a systemd credential over
a long-lived environment value.

Resolution order:

1. `PLATFORM_SECRET_KEY_KMS_URL` plus `PLATFORM_SECRET_KEY_KMS_TOKEN_FILE`
   (the KMS unwrap response), or
2. `PLATFORM_SECRET_KEY` (trimmed), or
3. `PLATFORM_SECRET_KEY_FILE` (an absolute regular file), or
4. `$CREDENTIALS_DIRECTORY/platform_secret_key` when systemd exposes it.

Setting more than one of the environment, file and KMS sources is rejected as
ambiguous. Blank values are ignored. The file and token must be regular files,
at most 4 KiB, and on Unix must not be readable by group or others (`0600` or
stricter); symlinks are refused. One trailing newline is trimmed, and an empty
value is rejected. Production requires one of the sources. A plaintext KMS URL
is only accepted outside production when `KMS_ALLOW_INSECURE_HTTP=true`.

```ini
[Service]
LoadCredential=platform_secret_key:/run/secrets/platform-secret-key
```

The built-in KMS path calls the unwrap endpoint once at startup. Rotating the
KEK does not change the data key, so it is applied online: after the operator
replaces `KMS_KEK_FILE`, `POST /v1/keys/platform-master-key/rewrap` decrypts the
record with the active KEK, wraps it with the replacement and swaps both atomically.
The API keeps using the data key it fetched at startup. Rotating the data key
itself still requires re-sealing every stored value and restarting the API; that
is not automatic. A cloud KMS/HSM endpoint must be reachable over HTTPS; the
Compose profile is a local software KMS behind plaintext.

## Local KMS profile

`deploy/docker-compose.kms.yml` starts a Rust KMS service and a one-shot
init container:

1. `kms-init` generates a 32-byte hex KEK and a 48-byte bearer token with mode
   `0600` on a shared volume.
2. `kms` stores a 48-byte data-encryption key wrapped with AES-256-GCM under the
   KEK. The raw data key is never written to disk.
3. The API calls `POST /v1/keys/platform-master-key/unwrap` with the token,
   receives the base64 data key in memory, and uses it as the platform master
   key. The KEK and token are never exposed to the API process.

```sh
docker compose -f docker-compose.yml -f docker-compose.kms.yml \
  --profile kms up --build
```

The local service is software key custody, not an HSM or a cloud KMS control
plane. It listens over plaintext inside the Compose network; production must
put TLS in front of it or use a real KMS/HSM endpoint over HTTPS. Losing both
`kms_secrets` and `kms_data` makes previously sealed values unrecoverable.
KEK rotation is transactional and online:

```sh
docker compose -f docker-compose.yml -f docker-compose.kms.yml \
  --profile kms --profile kms-rotate run --rm kms-rotate
```

`kms-rotate` writes a fresh 32-byte KEK into the shared volume, calls the
authenticated rewrap endpoint, and restores the previous KEK if the request
fails. `GET /v1/status` reports only the wrapped-key version and 128-bit
fingerprints of the active KEK and data key, so a rotation can be verified
without exposing either key. The KMS re-wraps the existing data key under the new KEK, so the API
needs no restart and the unwrapped key value is unchanged. Data-key rotation
remains a planned re-seal: every value sealed by the API must be re-encrypted,
then the API restarted.
