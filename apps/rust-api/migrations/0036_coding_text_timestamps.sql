-- 0036_coding_text_timestamps
--
-- sqlx::Any cannot decode PostgreSQL TIMESTAMPTZ values, so every coding
-- workbench read failed after the first write. Store the same RFC 3339 strings
-- the rest of the platform uses; the USING clause preserves existing rows and
-- keeps their chronological ordering under text comparison.
ALTER TABLE "core_codingrepository"
    ALTER COLUMN "created_at" TYPE TEXT
        USING to_char("created_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"'),
    ALTER COLUMN "updated_at" TYPE TEXT
        USING to_char("updated_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"');

ALTER TABLE "core_codingrun"
    ALTER COLUMN "lease_expires_at" TYPE TEXT
        USING to_char("lease_expires_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"'),
    ALTER COLUMN "created_at" TYPE TEXT
        USING to_char("created_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"'),
    ALTER COLUMN "started_at" TYPE TEXT
        USING to_char("started_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"'),
    ALTER COLUMN "finished_at" TYPE TEXT
        USING to_char("finished_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"'),
    ALTER COLUMN "updated_at" TYPE TEXT
        USING to_char("updated_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"'),
    ALTER COLUMN "reviewed_at" TYPE TEXT
        USING to_char("reviewed_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"');

ALTER TABLE "core_codingrunevent"
    ALTER COLUMN "created_at" TYPE TEXT
        USING to_char("created_at" AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"');
