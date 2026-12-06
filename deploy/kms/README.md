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
`kms_data`; losing either makes sealed values unrecoverable.

## Rotate the KEK online

```sh
docker compose -f docker-compose.yml -f docker-compose.kms.yml \
  --profile kms --profile kms-rotate run --rm kms-rotate
```

The one-shot `kms-rotate` service writes a new KEK, calls
`POST /v1/keys/platform-master-key/rewrap`, and restores the previous KEK if the
call fails. The KMS re-wraps the existing data key under the new KEK, so the
unwrapped key value and the running API are unchanged. Rotating the data key
is different: it requires re-sealing stored values and an API restart.

Endpoints:

- `GET /health/ready`
- `POST /v1/keys/platform-master-key/unwrap` with `Authorization: Bearer <token>`
- `POST /v1/keys/platform-master-key/rewrap` with the same token and an empty body
- `GET /v1/status` with the same token: returns the wrapped-key version and
  truncated SHA-256 fingerprints of the active KEK and data key. It never
  returns key material, so an operator can compare a rotation without reading
  either key.
