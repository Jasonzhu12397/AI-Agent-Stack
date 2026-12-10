-- 0034_coding_workbench
--
-- Qoderwork is an external desktop product, so the platform cannot remove it by
-- deleting source code. This schema adds the internal control plane that replaces
-- its coding session lifecycle: repositories own a scoped runner token, users
-- queue coding runs, and an external runner (Pi agent) claims, logs and completes
-- them. Repository credentials never enter this table; only the SHA-256 hash of a
-- runner token is stored.
CREATE TABLE "core_codingrepository" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "tenant_id" TEXT NOT NULL,
    "project_id" TEXT NOT NULL,
    "name" TEXT NOT NULL,
    "remote_url" TEXT NOT NULL,
    "default_branch" TEXT NOT NULL,
    "runner_token_hash" TEXT NOT NULL UNIQUE,
    "created_by_id" BIGINT NOT NULL,
    "created_at" TIMESTAMPTZ NOT NULL,
    "updated_at" TIMESTAMPTZ NOT NULL,
    CONSTRAINT "core_codingrepository_name" UNIQUE ("project_id", "name")
);

CREATE INDEX "core_codingrepository_project"
    ON "core_codingrepository" ("tenant_id", "project_id");

CREATE TABLE "core_codingrun" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "tenant_id" TEXT NOT NULL,
    "project_id" TEXT NOT NULL,
    "repository_id" TEXT NOT NULL,
    "created_by_id" BIGINT NOT NULL,
    "objective" TEXT NOT NULL,
    "base_branch" TEXT NOT NULL,
    "status" TEXT NOT NULL,
    "idempotency_key" TEXT NOT NULL,
    "runner_id" TEXT NOT NULL DEFAULT '',
    "lease_expires_at" TIMESTAMPTZ NULL,
    "commit_sha" TEXT NOT NULL DEFAULT '',
    "pull_request_url" TEXT NOT NULL DEFAULT '',
    "diff" TEXT NOT NULL DEFAULT '',
    "test_report" TEXT NOT NULL DEFAULT '',
    "error" TEXT NOT NULL DEFAULT '',
    "created_at" TIMESTAMPTZ NOT NULL,
    "started_at" TIMESTAMPTZ NULL,
    "finished_at" TIMESTAMPTZ NULL,
    "updated_at" TIMESTAMPTZ NOT NULL,
    CONSTRAINT "core_codingrun_idempotency" UNIQUE ("project_id", "idempotency_key")
);

CREATE INDEX "core_codingrun_project_status"
    ON "core_codingrun" ("tenant_id", "project_id", "status", "created_at");

CREATE INDEX "core_codingrun_repository_status"
    ON "core_codingrun" ("repository_id", "status", "created_at");

CREATE TABLE "core_codingrunevent" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "run_id" TEXT NOT NULL,
    "tenant_id" TEXT NOT NULL,
    "project_id" TEXT NOT NULL,
    "sequence" BIGINT NOT NULL,
    "level" TEXT NOT NULL,
    "message" TEXT NOT NULL,
    "payload" TEXT NOT NULL DEFAULT '',
    "created_at" TIMESTAMPTZ NOT NULL
);

CREATE INDEX "core_codingrunevent_run"
    ON "core_codingrunevent" ("run_id", "created_at");
