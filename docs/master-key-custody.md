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

The built-in KMS path calls the unwrap endpoint once at startup. Key rotation
while the process is running is not claimed: restart the API after the key
changes. Values sealed with a previous key require the previous key to remain
available during a planned re-seal. A cloud KMS/HSM endpoint must be reachable
over HTTPS; the Compose profile is a local software KMS behind plaintext.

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
Replacing the KEK or data key requires a planned re-seal and an API restart;
live rotation is not implemented.
