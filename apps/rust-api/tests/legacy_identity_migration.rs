use ai_agent_stack_api::legacy_identity::migrate;
use sqlx::{AnyPool, Row};

async fn sqlite_pool(prefix: &str) -> (std::path::PathBuf, AnyPool) {
    sqlx::any::install_default_drivers();
    let path = std::env::temp_dir().join(format!("{prefix}-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let pool = AnyPool::connect(&url).await.unwrap();
    (path, pool)
}

async fn source_database() -> std::path::PathBuf {
    let (path, pool) = sqlite_pool("legacy-source").await;
    for statement in [
        "CREATE TABLE auth_user (id INTEGER PRIMARY KEY, username TEXT NOT NULL, email TEXT NOT NULL, \
         first_name TEXT NOT NULL, last_name TEXT NOT NULL, is_active INTEGER NOT NULL, \
         is_staff INTEGER NOT NULL, is_superuser INTEGER NOT NULL, last_login TEXT, \
         date_joined TEXT NOT NULL, password TEXT NOT NULL)",
        "INSERT INTO auth_user (id, username, email, first_name, last_name, is_active, is_staff, \
         is_superuser, last_login, date_joined, password) VALUES \
         (42, 'alice', 'alice@example.com', 'Alice', 'A', 1, 0, 0, NULL, '2024-01-01 00:00:00', \
          'pbkdf2_sha256$390000$c2FsdA==$aGFzaA==')",
        "INSERT INTO auth_user (id, username, email, first_name, last_name, is_active, is_staff, \
         is_superuser, last_login, date_joined, password) VALUES \
         (43, 'bob', 'bob@example.com', 'Bob', 'B', 1, 1, 0, NULL, '2024-01-02 00:00:00', \
          'pbkdf2_sha256$390000$c2FsdA==$aGFzaA==')",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    pool.close().await;
    path
}

async fn target_database() -> AnyPool {
    let (_path, pool) = sqlite_pool("legacy-target").await;
    for statement in [
        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE, \
         email TEXT NOT NULL DEFAULT '', first_name TEXT NOT NULL DEFAULT '', \
         last_name TEXT NOT NULL DEFAULT '', is_active INTEGER NOT NULL DEFAULT 1, \
         is_staff INTEGER NOT NULL DEFAULT 0, is_superuser INTEGER NOT NULL DEFAULT 0, \
         last_login TEXT, date_joined TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL)",
        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type TEXT NOT NULL, \
         credential_hash TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, \
         PRIMARY KEY (user_id, credential_type))",
        "CREATE TABLE rust_admin_grant (user_id INTEGER NOT NULL, table_name TEXT NOT NULL, \
         can_view INTEGER NOT NULL DEFAULT 0, can_change INTEGER NOT NULL DEFAULT 0, \
         can_delete INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (user_id, table_name))",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    pool
}

#[tokio::test]
async fn imports_legacy_accounts_idempotently_and_preserves_rust_passwords() {
    let source = source_database().await;
    let target = target_database().await;
    let report = migrate(source.to_str().unwrap(), &target, false)
        .await
        .unwrap();
    assert_eq!(report["imported"], 2);
    assert_eq!(report["credentials"], 2);
    let ids: Vec<i64> = sqlx::query("SELECT id FROM platform_users ORDER BY id")
        .fetch_all(&target)
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get("id").unwrap())
        .collect();
    assert_eq!(ids, vec![42, 43]);
    let admin: i64 = sqlx::query("SELECT is_staff FROM platform_users WHERE username = 'bob'")
        .fetch_one(&target)
        .await
        .unwrap()
        .try_get("is_staff")
        .unwrap();
    assert_eq!(admin, 1);
    let staff_grants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rust_admin_grant WHERE user_id = 43 AND table_name = '*'",
    )
    .fetch_one(&target)
    .await
    .unwrap();
    assert_eq!(staff_grants, 1);
    let non_staff_grants: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM rust_admin_grant WHERE user_id = 42")
            .fetch_one(&target)
            .await
            .unwrap();
    assert_eq!(non_staff_grants, 0);

    sqlx::query(
        "UPDATE platform_credentials SET credential_hash = 'rust-rotated' WHERE user_id = 42",
    )
    .execute(&target)
    .await
    .unwrap();
    let second = migrate(source.to_str().unwrap(), &target, false)
        .await
        .unwrap();
    assert_eq!(second["imported"], 0);
    assert_eq!(second["updated"], 2);
    assert_eq!(second["credentials"], 0);
    let hash: String =
        sqlx::query("SELECT credential_hash FROM platform_credentials WHERE user_id = 42")
            .fetch_one(&target)
            .await
            .unwrap()
            .try_get("credential_hash")
            .unwrap();
    assert_eq!(hash, "rust-rotated");
    let staff_grants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rust_admin_grant WHERE user_id = 43 AND table_name = '*'",
    )
    .fetch_one(&target)
    .await
    .unwrap();
    assert_eq!(staff_grants, 1);
}

#[tokio::test]
async fn rejects_a_source_without_auth_user() {
    let (path, pool) = sqlite_pool("legacy-empty").await;
    let target = target_database().await;
    pool.close().await;
    let error = migrate(path.to_str().unwrap(), &target, false)
        .await
        .unwrap_err();
    assert!(error.contains("auth_user"));
}
