-- 0040_capability_policies
--
-- Tenant capability policy adds an explicit deny layer in front of the
-- existing installation grants and high-risk approval flow. A rule may target
-- a project, a plugin and a capability in any combination; an omitted field
-- means "any". Deny rules always win. When the tenant default is deny, at
-- least one matching allow rule is required.
CREATE TABLE IF NOT EXISTS "platform_capability_policy" (
    "tenant_id" TEXT NOT NULL PRIMARY KEY,
    "default_effect" TEXT NOT NULL,
    "updated_by" BIGINT NOT NULL,
    "updated_at" BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS "platform_capability_policy_rule" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "tenant_id" TEXT NOT NULL,
    "project_id" TEXT NULL,
    "plugin_id" TEXT NULL,
    "capability" TEXT NULL,
    "effect" TEXT NOT NULL,
    "created_by" BIGINT NOT NULL,
    "created_at" BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS "platform_capability_policy_rule_tenant"
    ON "platform_capability_policy_rule" ("tenant_id");
