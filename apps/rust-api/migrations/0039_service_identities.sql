-- 0039_service_identities
--
-- A service identity is a non-interactive platform user that owns one bearer
-- token. The token is stored only as a SHA-256 hash. Existing tenant and
-- project membership tables remain the authorization source of truth, so the
-- identity can never exceed the memberships granted to its user row.
CREATE TABLE IF NOT EXISTS "platform_service_identity" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "tenant_id" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "user_id" BIGINT NOT NULL UNIQUE,
    "role" TEXT NOT NULL,
    "token_hash" CHAR(64) NOT NULL UNIQUE,
    "created_by" BIGINT NOT NULL,
    "created_at" BIGINT NOT NULL,
    "updated_at" BIGINT NOT NULL,
    "expires_at" BIGINT NULL,
    "revoked_at" BIGINT NULL,
    "last_used_at" BIGINT NULL
);

CREATE INDEX IF NOT EXISTS "platform_service_identity_tenant"
    ON "platform_service_identity" ("tenant_id", "revoked_at");
