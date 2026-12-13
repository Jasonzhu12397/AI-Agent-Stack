# Service identities

Service identities are non-interactive credentials for CI pipelines, automation
scripts and external agents that must call the platform API without a browser
session. An identity is a tenant-scoped row in `platform_service_identity`
backed by a shadow `platform_users` row, so tenant and project authorization
continues to use `core_tenantmembership` and `core_projectmembership` rather
than a second permission system.

## Token lifecycle

- The API returns a token only from `POST .../service-identities/` and
  `POST .../{id}/rotate/`. The token has the form `svc_` followed by 64 hex
  characters and is stored only as a SHA-256 hash. It cannot be recovered from
  the database.
- Creating an identity accepts `name`, `role` (`admin`, `member` or `viewer`),
  optional `expires_in_days` (1-3650) and optional `project_grants` (at most 20,
  each with a project in the same tenant and a project role). `owner` is
  rejected so automation cannot interfere with last-owner protection.
- `POST .../{id}/rotate/` replaces the hash in place. The previous token stops
  working immediately; the replacement is returned once.
- `DELETE .../{id}/` marks the identity revoked, deactivates the shadow user,
  removes its tenant and project memberships and records an audit event. The
  operation is idempotent and returns `204` when the identity is already
  revoked.
- `PATCH .../{id}/` changes the tenant role and optionally replaces all project
  grants. Revoked or expired identities cannot be changed or rotated.

## Authentication

`Authorization: Bearer svc_...` is recognized centrally before browser session
tokens. The lookup rejects unknown hashes, revoked identities, expired
identities and inactive users. Successful requests refresh `last_used_at` at
most once per 60 seconds. The request then proceeds as an ordinary
`SessionUser`, so every existing tenant/project guard and audit path applies.

Browser sessions use `x-session-token` and are never accepted as service
tokens. Service tokens sent through `x-session-token` are ignored.

## Administration API

All endpoints require a human owner or admin of the target tenant. A service
identity token, even with the `admin` tenant role, cannot create, change, rotate
or revoke another service identity; that prevents automation from minting its
own credentials or expanding its own privileges.

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/api/v1/tenants/{tenant_id}/service-identities/` | List identities with derived status, grants and last use; never returns tokens |
| `POST` | `/api/v1/tenants/{tenant_id}/service-identities/` | Create an identity and return its one-time token |
| `PATCH` | `/api/v1/tenants/{tenant_id}/service-identities/{id}/` | Change tenant role and/or project grants |
| `POST` | `/api/v1/tenants/{tenant_id}/service-identities/{id}/rotate/` | Rotate the token |
| `DELETE` | `/api/v1/tenants/{tenant_id}/service-identities/{id}/` | Revoke the identity and its memberships |

The organization console exposes the same lifecycle and shows a newly created
or rotated token once, with a manual copy fallback when the clipboard API is
unavailable.

## Operational notes

- Treat the token as a secret. Store it in the CI secret store, never in source
  control or build logs.
- Prefer the narrowest tenant role and explicit project grants. A `viewer`
  identity can read but not mutate tenant resources.
- Set an expiry for temporary automation. Expired identities return
  `401` and must be replaced, not revived.
- Revocation is permanent. Create a new identity rather than reusing the name
  when a credential is compromised.
