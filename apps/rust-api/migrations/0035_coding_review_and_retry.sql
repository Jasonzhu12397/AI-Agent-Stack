-- 0035_coding_review_and_retry
--
-- A completed coding run is evidence, not permission to merge. The review
-- columns record the second-person decision, and retry_of links a replacement
-- run to the failed, cancelled or rejected run it supersedes.
ALTER TABLE "core_codingrun" ADD COLUMN "retry_of" TEXT NOT NULL DEFAULT '';
ALTER TABLE "core_codingrun" ADD COLUMN "review_status" TEXT NOT NULL DEFAULT 'pending';
ALTER TABLE "core_codingrun" ADD COLUMN "reviewed_by_id" BIGINT NULL;
ALTER TABLE "core_codingrun" ADD COLUMN "reviewed_at" TIMESTAMPTZ NULL;
ALTER TABLE "core_codingrun" ADD COLUMN "review_note" TEXT NOT NULL DEFAULT '';

CREATE INDEX "core_codingrun_retry_of"
    ON "core_codingrun" ("retry_of");
