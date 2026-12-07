-- 0033_plugin_concurrency
--
-- `max_concurrency` must bound one plugin across every API replica, not once
-- per process. Each invocation takes a short lease in the shared database; the
-- lease expires if the replica crashes, so a dead process cannot hold a slot
-- forever.
CREATE TABLE "core_pluginconcurrency" (
    "plugin_id" TEXT NOT NULL PRIMARY KEY,
    "tenant_id" TEXT NOT NULL,
    "updated_at" TIMESTAMPTZ NOT NULL
);

CREATE TABLE "core_plugincapacitylease" (
    "lease_id" TEXT NOT NULL PRIMARY KEY,
    "plugin_id" TEXT NOT NULL,
    "expires_at" TIMESTAMPTZ NOT NULL,
    "created_at" TIMESTAMPTZ NOT NULL
);

CREATE INDEX "core_plugincapacitylease_plugin_id"
    ON "core_plugincapacitylease" ("plugin_id");
