# Local Vault key custody

This profile is for local and integration testing, not production KMS.

```sh
export VAULT_DEV_ROOT_TOKEN_ID="$(openssl rand -hex 16)"
docker compose -f docker-compose.yml -f docker-compose.kms.yml --profile kms up --build
```

What happens:

1. `vault` starts a development server on `127.0.0.1:8200`.
2. `kms-init` waits for Vault, creates `secret/platform-master-key` if absent,
   and writes the value atomically to `/run/secrets/platform_master_key` with
   mode `0600`.
3. `api` mounts the `platform_secret` volume read-only and reads
   `PLATFORM_SECRET_KEY_FILE`.

The development server keeps data in memory and uses a root token. Use a
sealed, persistent Vault or a real KMS/HSM in production and mount a short-lived
file there. Rotating the master key requires a planned re-seal and an API
restart; live rotation is not implemented.
