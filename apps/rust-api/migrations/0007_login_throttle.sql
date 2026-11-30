-- Shared password-login throttle. Rows are keyed by client IP or normalised
-- username and survive process restarts, so replicas enforce one budget.
CREATE TABLE IF NOT EXISTS rust_login_throttle (
    key VARCHAR(200) NOT NULL PRIMARY KEY,
    failures INTEGER NOT NULL DEFAULT 0,
    reset_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL
);
