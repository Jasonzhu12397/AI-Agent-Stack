# Tenant Audit Events

## Scope

The platform API stores selected security-sensitive mutations as tenant-scoped append-only audit events. The initial coverage includes:

- Tenant member creation, role changes and removal.
- Agent node enrollment and revocation.
- Agent command queueing, approval requests and approvals.
- Connector approval, installation, installation status changes, connection health checks, connection enable/disable changes and tool execution success/failure.
- Cluster deployment creation, cancellation and Target Agent handoff requests.

The event writer intentionally stores identifiers and bounded operational metadata only. Credential-like keys are removed recursively. It does not store command payloads, model prompts, connector secrets, enrollment tokens or kubeconfig data.

## Integrity model

Each tenant has an independent SHA-256 hash chain. The event hash covers:

- Event and tenant IDs.
- Project and actor IDs.
- Event type, resource type and resource ID.
- Outcome, request ID, remote address and user agent.
- Sanitized metadata.
- Previous event hash and exact event timestamp.

The writer locks the tenant row while selecting the prior hash and appending the next event. This serializes concurrent writers for one tenant in PostgreSQL.

The application model rejects ordinary updates and deletes. Actor, project and tenant references use protected deletion behavior so foreign-key cleanup cannot silently rewrite hashed event identity fields.

## API

- `GET /api/v1/tenants/{tenant_id}/audit-events/?limit=100&offset=0`
- `GET /api/v1/tenants/{tenant_id}/audit-events/verify/`
- `GET /api/v1/tenants/{tenant_id}/audit-events/export/?project_id=...`
- `GET /api/v1/audit-events/global/export/` (platform administrators, tenant-less authentication chain)

The tenant endpoints require an authenticated tenant owner or administrator. The list and export endpoints optionally accept `project_id`, plus `q` (event type, resource type, resource ID or actor name), `outcome`, `from` and `to` (`YYYY-MM-DD`, inclusive). The Audit console exposes these filters with pagination and reuses them for CSV export, so exporting a filtered view does not silently include unrelated events. The verifier walks the tenant chain from its beginning and returns the first invalid event, if any. The export streams RFC 4180-style CSV in chain order (`created_at, id`), quotes fields containing commas, quotes or line breaks, prefixes cells that begin with `=`, `+`, `-`, `@`, tab or carriage return with an apostrophe so spreadsheet formula injection stays inert, and yields one row at a time so request memory stays bounded even for a large chain. There is no 100,000-event rejection cap; long downloads stay subject to the client, proxy and database connection limits. CSV that leaves the API is an export, not a WORM archive.

## External head checkpoints

`tools/audit_anchor.py` captures a signed checkpoint outside the database and later proves the captured prefix still holds its position:

```bash
tools/audit_anchor.py capture \
  --base-url https://console.example.com \
  --scope tenant --tenant-id "$TENANT_ID" \
  --session-token-file /run/secrets/audit-session-token \
  --key-file /run/secrets/audit-anchor-key \
  --output /var/lib/audit-anchors/tenant-checkpoint.json

tools/audit_anchor.py check \
  --checkpoint /var/lib/audit-anchors/tenant-checkpoint.json \
  --session-token-file /run/secrets/audit-session-token \
  --key-file /run/secrets/audit-anchor-key
```

The checkpoint schema is `ai-agent-stack-audit-checkpoint/v1`. It stores the base URL, scope, tenant, verified event count, head hash, capture time and an optional HMAC-SHA256 over canonical JSON. `check` returns `UNCHANGED`, `ADVANCED`, or exit code `2` with one of `TRUNCATED`, `REWRITTEN`, `PREFIX_MISMATCH`, `CHECKPOINT_TAMPERED`, `SIGNING_KEY_REQUIRED`, `CHECKPOINT_UNSIGNED` or `INVALID_CHAIN`. For an advanced chain it looks up the event at the checkpoint's original position and compares hashes, so a rewrite that merely appends events is still detected. Run the check from an independent host or cron job and ship the alert elsewhere; a checkpoint stored only beside the database does not close the trust gap.

## Limitations and production requirements

This is tamper-evident application-level logging, not an external immutable archive. A database administrator able to rewrite every row and recompute the chain can defeat an unanchored hash chain. Deleting the latest tail events is not detectable unless the latest hash is anchored outside the database.

Before production use, add:

1. External periodic head-hash anchoring or signed checkpoints: implemented as `tools/audit_anchor.py`; production still needs a scheduler, off-host storage and alert routing.
2. Independent WORM/object-lock export and retention policy; the CSV export alone does not prevent later rewriting.
3. Coverage for denied operations, authentication events, model/Agent/workflow publishing, connector connection changes and administrative settings.
4. Pagination and verification limits suitable for large tenants.
5. Backup/restore integrity verification and operational alerting.
6. Explicit privacy and retention policy for IP address and user-agent fields.

The UI labels current event coverage and hash-chain limitations rather than claiming complete compliance-grade immutability.
