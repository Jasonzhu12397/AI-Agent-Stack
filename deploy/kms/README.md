# Local KMS profile

This profile is for local and integration testing, not an HSM.

```sh
docker compose -f docker-compose.yml -f docker-compose.kms.yml --profile kms up --build
```

What happens:

1. `kms-init` generates a 32-byte KEK and a 48-byte bearer token in the
   `kms_secrets` volume with mode `0600`.
2. `kms` creates a 48-byte platform data key, wraps it with AES-256-GCM and
   stores only the wrapped record in `kms_data`.
3. `api` calls the KMS unwrap endpoint with the token file and receives the
   data key in memory. It does not mount the raw key.

The service is plaintext inside the Compose network. Put TLS in front of it or
use a real KMS/HSM over HTTPS in production. Back up `kms_secrets` and
`kms_data`; losing either makes sealed values unrecoverable. Changing the key
requires a planned re-seal and an API restart.
