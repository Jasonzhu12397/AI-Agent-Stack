# OpenID Connect SSO

The console and API support an OpenID Connect authorization-code flow with
PKCE. Password login remains available; OIDC is additive and disabled unless
all four required settings are present.

## Configuration

| Variable | Required | Meaning |
|---|---|---|
| `OIDC_ISSUER` | yes | Issuer base URL. Discovery is fetched from `<issuer>/.well-known/openid-configuration` and the returned `issuer` must match exactly. |
| `OIDC_CLIENT_ID` | yes | Client identifier registered at the provider. |
| `OIDC_CLIENT_SECRET` | yes | Client secret. It is sent only in the token-endpoint form body. |
| `OIDC_REDIRECT_URI` | yes | Absolute callback URL, normally `https://<host>/api/v1/auth/oidc/callback/`. |
| `OIDC_SCOPES` | no | Space-separated scopes; defaults to `openid email profile` and must include `openid`. |
| `OIDC_ALLOW_HTTP` | no | Test-only escape hatch. HTTP is accepted only for a loopback issuer/callback, and is refused when `APP_ENV=production`. |

The provider must return a verified email claim and an RS256-signed ID token.
The platform does not auto-provision accounts: after token verification, the
subject is linked to an existing active user whose email matches
case-insensitively. If no active user matches, login is refused with
`OIDC_ACCOUNT_NOT_PROVISIONED`; if several users share the email, it is refused
as ambiguous. The link is persisted as `(issuer, subject) -> user_id`, so later
email changes at the provider do not silently switch accounts.

## Flow

1. `GET /api/v1/auth/oidc/status/` reports whether SSO is enabled.
2. `GET /api/v1/auth/oidc/start/?next=/workflows` creates a random state, nonce
   and PKCE verifier, stores only a SHA-256 of the state in
   `platform_oidc_login`, sets an HttpOnly `oidc_state` cookie, and redirects
   to the discovered authorization endpoint.
3. `GET /api/v1/auth/oidc/callback/` requires the query state to equal the
   cookie and consumes the database row atomically. A replayed or expired
   state is refused. It then exchanges the code (with the PKCE verifier), verifies
   the ID token against the provider JWKS, resolves the account and issues the
   same durable session used by password login.

Discovery is cached for ten minutes per issuer. JWKS is fetched for each
callback so a rotated signing key is picked up immediately. All discovery,
token and JWKS requests use the shared public-target policy: HTTPS (except the
explicit loopback test mode), no credentials or fragments, no redirects, no
proxy, pinned validated addresses and bounded response bodies.

## Security properties

- Login CSRF is blocked by binding the random state to both a one-time database
  row and an HttpOnly browser cookie.
- State rows expire after ten minutes and are deleted on first use.
- ID tokens require `alg=RS256`, a known `kid`, issuer, audience/azp, expiry,
  issuance time and nonce checks.
- Email must be present and `email_verified=true`.
- Session issuance goes through `auth::issue_session`, so SSO logins are audited
  and revocable exactly like password logins.
- The callback never reflects provider error descriptions to the browser; details
  are logged and a generic error is returned.

## Verification

Unit tests cover claim validation, RS256 signature verification, JWK parsing,
single-use state consumption and idempotent account linking against SQLite. A
live provider round trip is not part of this deployment's test environment.
