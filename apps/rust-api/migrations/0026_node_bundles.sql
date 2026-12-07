-- 0026_node_bundles
--
-- A reviewed node-files bundle is uploaded once, pinned by digest, and handed
-- to an EPH or Target Agent through a short-lived signed download ticket.
CREATE TABLE "core_nodebundle" (
    "id" varchar(32) PRIMARY KEY,
    "tenant_id" varchar(32) NOT NULL,
    "project_id" varchar(32) NOT NULL,
    "name" varchar(120) NOT NULL,
    "version" varchar(40) NOT NULL,
    "sha256" char(64) NOT NULL,
    "size_bytes" bigint NOT NULL,
    "storage_path" varchar(500) NOT NULL,
    "created_by_id" bigint,
    "created_at" TIMESTAMP NOT NULL,
    "updated_at" TIMESTAMP NOT NULL
);
CREATE UNIQUE INDEX "core_nodebundle_project_name_version"
    ON "core_nodebundle" ("project_id", "name", "version");
