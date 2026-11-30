-- Rust-only identity bootstrap. Legacy Django account tables are never read.
CREATE TABLE IF NOT EXISTS platform_session_activity (
    token_hash CHAR(64) PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES platform_users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    last_activity TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    revoked_at TIMESTAMPTZ NULL
);

CREATE INDEX IF NOT EXISTS platform_session_activity_user_idx
    ON platform_session_activity (user_id, last_activity);
