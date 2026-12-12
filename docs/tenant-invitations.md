# Tenant invitations

Tenant administrators can invite a person by email without creating an account
for them. The invitation is a one-time link bound to that email address; the
recipient signs in or registers with the same email and the platform adds the
tenant membership.

## Data model

Migration `0038_tenant_invitations` adds `platform_tenant_invitation`.

| Column | Meaning |
|---|---|
| `id` | Invitation UUID returned to administrators |
| `tenant_id` | Target tenant |
| `email` | Lower-cased invited address; acceptance compares the signed-in user's email |
| `role` | `owner`, `admin`, `member` or `viewer` |
| `token_hash` | SHA-256 of the one-time token; the raw token is never stored |
| `created_by` | Administrator user id |
| `created_at`, `expires_at`, `accepted_at` | Epoch seconds; links expire after seven days |
| `accepted_by` | User id that consumed the invitation |

Tokens have the form `inv_` followed by 64 hex characters. The response to the
create call is the only place the raw token appears.

## API

All routes use the normal session cookie or `x-session-token` authentication.
Unsafe cookie requests still require the platform CSRF header.

| Method and path | Purpose |
|---|---|
| `GET /api/v1/tenants/{tenant_id}/invitations/` | List up to 100 invitations with `pending`, `accepted` or `expired` status; never returns tokens |
| `POST /api/v1/tenants/{tenant_id}/invitations/` | Create an invitation from `{"email": "...", "role": "member"}`; returns the raw `token` and `accept_url` once |
| `DELETE /api/v1/tenants/{tenant_id}/invitations/{invitation_id}/` | Revoke a pending invitation; accepted invitations return `409` |
| `POST /api/v1/auth/invitations/accept/` | Consume `{"token": "..."}` for the signed-in user and create the membership |

Creating, listing and revoking requires tenant `owner` or `admin`. Only an
`owner` can create an `owner` invitation. Creating an invitation for an email
that already belongs to a tenant member returns `MEMBERSHIP_EXISTS`; a second
pending link for the same address returns `INVITATION_EXISTS`.

Acceptance errors:

| Code | Status | Meaning |
|---|---|---|
| `INVITATION_TOKEN_INVALID` | 400 | Token is empty, malformed or unknown |
| `INVITATION_EMAIL_MISMATCH` | 403 | Signed-in user's email differs from the invited address |
| `INVITATION_EXPIRED` | 410 | The seven-day window has passed |
| `INVITATION_ALREADY_ACCEPTED` | 409 | The link was already consumed |

## Acceptance flow

1. The administrator creates the invitation and copies the one-time link.
2. The recipient opens `/accept-invitation?token=...`.
3. If signed out, the page links to sign-in with the invitation page as `next`.
   After sign-in the browser returns to the same link and accepts automatically.
4. The API hashes the token, reads the invitation, checks the email, and claims
   the row with `UPDATE ... WHERE accepted_at IS NULL`. Only the request that
   changes the row may insert the membership, so concurrent replicas cannot both
   accept the same token.
5. The membership insert, invitation consumption and audit event commit in one
   transaction.

If the user is already a member, the invitation is still consumed and the
existing membership id is returned. A failed email check or a database error
rolls the transaction back without consuming the token.

## Security properties

- Only a SHA-256 hash of the token is stored; database reads cannot reconstruct
  a usable link.
- The token is bound to one lower-cased email address and to the signed-in
  account's email, so possession of a leaked link is not enough without control
  of that mailbox.
- Links are single-use and expire after seven days.
- Administrators never see raw tokens after creation, and the list endpoint
  omits them.
- Role escalation is checked at creation: a tenant admin cannot mint an owner.
- `tenant.invitation.created`, `tenant.invitation.revoked` and
  `tenant.invitation.accepted` are written to the audit log.

## Delivery boundary

This change implements the invitation link and acceptance workflow. It does not
send the link through SMTP or a transactional email provider. The console shows
the link once for the administrator to copy and send through the organisation's
existing channel. Automated email delivery, invitation reminders and password
reset email remain unimplemented.

## Verification

`apps/rust-api/tests/tenant_invitations.rs` covers:

- creation by a tenant owner and the one-time raw token response;
- rejection when a different email tries to accept (`INVITATION_EMAIL_MISMATCH`);
- acceptance by the invited user and creation of the tenant membership row;
- replay rejection (`INVITATION_ALREADY_ACCEPTED`);
- list output with `accepted` status and no token;
- refusal to revoke an accepted invitation.

The frontend test suite checks the Chinese translations for the new console and
acceptance-page copy. No live email provider or multi-replica PostgreSQL race
test is included.
