-- 0038_tenant_invitations
--
-- Tenant invitations are token links bound to one invited email address.
-- Only the SHA-256 hash of the token is stored, the row is single-use and
-- expires, and acceptance inserts the ordinary tenant membership row.
CREATE TABLE IF NOT EXISTS "platform_tenant_invitation" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "tenant_id" TEXT NOT NULL,
    "email" TEXT NOT NULL,
    "role" TEXT NOT NULL,
    "token_hash" CHAR(64) NOT NULL UNIQUE,
    "created_by" BIGINT NOT NULL,
    "created_at" BIGINT NOT NULL,
    "expires_at" BIGINT NOT NULL,
    "accepted_at" BIGINT NULL,
    "accepted_by" BIGINT NULL
);

CREATE INDEX IF NOT EXISTS "platform_tenant_invitation_tenant"
    ON "platform_tenant_invitation" ("tenant_id", "accepted_at", "expires_at");

CREATE INDEX IF NOT EXISTS "platform_tenant_invitation_email"
    ON "platform_tenant_invitation" ("tenant_id", "email");
