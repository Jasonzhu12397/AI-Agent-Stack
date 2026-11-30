use sqlx::PgPool;

#[tokio::test]
async fn identity_migration_is_postgres_only_and_preserves_rust_accounts() {
    let database_url = match std::env::var("DATABASE_URL") {
        Ok(url) => url,
        Err(_) => {
            eprintln!("skipping PostgreSQL identity migration test: DATABASE_URL is not set");
            return;
        }
    };
    let pool = PgPool::connect(&database_url)
        .await
        .expect("connect to PostgreSQL");

    sqlx::raw_sql(
        "DROP TABLE IF EXISTS auth_user CASCADE;
         DROP TABLE IF EXISTS platform_user_profiles CASCADE;
         DROP TABLE IF EXISTS platform_session_activity CASCADE;
         DROP TABLE IF EXISTS rust_sessions CASCADE;
         DROP TABLE IF EXISTS platform_credentials CASCADE;
         DROP TABLE IF EXISTS platform_users CASCADE;",
    )
    .execute(&pool)
    .await
    .expect("reset isolated migration test schema");

    sqlx::raw_sql(include_str!("../migrations/0001_rust_sessions.sql"))
        .execute(&pool)
        .await
        .expect("create Rust identity tables");
    sqlx::raw_sql(
        "INSERT INTO platform_users (id, username) VALUES (42, 'existing-rust-user');
         INSERT INTO platform_credentials (user_id, credential_type, credential_hash)
         VALUES (42, 'password', 'existing-hash');",
    )
    .execute(&pool)
    .await
    .expect("seed an existing Rust-owned account");

    sqlx::raw_sql(include_str!("../migrations/0002_platform_identity.sql"))
        .execute(&pool)
        .await
        .expect("apply Rust identity activity schema");
    sqlx::raw_sql(include_str!(
        "../migrations/0003_platform_user_profiles.sql"
    ))
    .execute(&pool)
    .await
    .expect("create Rust-owned user profiles");

    let account: (i64, String, String) = sqlx::query_as(
        "SELECT users.id, users.username, credentials.credential_hash
         FROM platform_users users
         JOIN platform_credentials credentials ON credentials.user_id = users.id
         WHERE users.username = 'existing-rust-user'
           AND credentials.credential_type = 'password'",
    )
    .fetch_one(&pool)
    .await
    .expect("existing Rust account must survive the migration");
    assert_eq!(account.0, 42);
    assert_eq!(account.2, "existing-hash");

    let legacy_table: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('public.auth_user')::text")
            .fetch_one(&pool)
            .await
            .expect("inspect legacy table presence");
    assert_eq!(
        legacy_table, None,
        "identity migration must not create auth_user"
    );
}
