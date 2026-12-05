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
