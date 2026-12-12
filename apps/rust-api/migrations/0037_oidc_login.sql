-- 0037_oidc_login
--
-- Authorization-code login needs short-lived, single-use state that is shared
-- by every API replica. Epoch seconds keep the row readable by sqlx::Any on
-- both SQLite and PostgreSQL.
CREATE TABLE IF NOT EXISTS platform_oidc_login (
    "id" VARCHAR(64) NOT NULL PRIMARY KEY,
    "state_hash" VARCHAR(64) NOT NULL UNIQUE,
    "nonce" VARCHAR(128) NOT NULL,
    "verifier" VARCHAR(128) NOT NULL,
    "return_to" VARCHAR(512) NOT NULL,
    "created_at" BIGINT NOT NULL,
    "expires_at" BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS platform_oidc_identity (
    "issuer" VARCHAR(500) NOT NULL,
    "subject" VARCHAR(255) NOT NULL,
    "user_id" BIGINT NOT NULL REFERENCES platform_users(id) ON DELETE CASCADE,
    "email" VARCHAR(254) NOT NULL DEFAULT '',
    "linked_at" BIGINT NOT NULL,
    PRIMARY KEY ("issuer", "subject")
);
