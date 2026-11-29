-- Rust-native admin permissions. A staff user with no rows keeps the legacy
-- full-access behaviour; once any row exists, only listed tables are visible
-- and a "*" row grants every table. This replaces Django's per-model
-- auth_permission rows without depending on the retired ORM schema.
CREATE TABLE IF NOT EXISTS rust_admin_grant (
    user_id INTEGER NOT NULL,
    table_name VARCHAR(128) NOT NULL,
    can_view INTEGER NOT NULL DEFAULT 0,
    can_change INTEGER NOT NULL DEFAULT 0,
    can_delete INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, table_name)
);
