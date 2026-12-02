-- In-app notifications that back the notification-delivery preference.
-- Task failures and other platform events land here so the console bell has
-- somewhere real to read from instead of a preference that is merely stored.
CREATE TABLE IF NOT EXISTS core_inboxnotification (
    id TEXT NOT NULL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    project_id TEXT NULL,
    user_id INTEGER NOT NULL,
    kind VARCHAR(40) NOT NULL,
    title VARCHAR(200) NOT NULL,
    body TEXT NOT NULL,
    link TEXT NOT NULL,
    read_at TIMESTAMP NULL,
    created_at TIMESTAMP NOT NULL
);
CREATE INDEX IF NOT EXISTS core_inboxnotification_user_idx
    ON core_inboxnotification (user_id, created_at);
