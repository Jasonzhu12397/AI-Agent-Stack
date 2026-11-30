use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "local-only-change-before-production";
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const OWNER_SESSION: &str = "owner-session";
const MEMBER_SESSION: &str = "member-session";

async fn state() -> (AppState, String) {
    let path = std::env::temp_dir().join(format!("rust-budget-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE auth_user (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL, email VARCHAR(254) NOT NULL, is_staff INTEGER NOT NULL, is_active INTEGER NOT NULL)",

        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",

        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type VARCHAR(32) NOT NULL, credential_hash TEXT NOT NULL, PRIMARY KEY (user_id, credential_type))",

        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_tenant (id TEXT PRIMARY KEY, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenanttokenbudget (id INTEGER PRIMARY KEY AUTOINCREMENT, tenant_id TEXT NOT NULL UNIQUE, daily_limit INTEGER NOT NULL, monthly_limit INTEGER NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenanttokenusage (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, status VARCHAR(16) NOT NULL, consumed_tokens INTEGER NOT NULL, reserved_tokens INTEGER NOT NULL, expires_at DATETIME, settled_at DATETIME, updated_at DATETIME, scope_ref VARCHAR(160))",
        "CREATE TABLE core_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, event_type VARCHAR(120) NOT NULL, resource_type VARCHAR(80) NOT NULL, resource_id VARCHAR(64) NOT NULL, outcome VARCHAR(16) NOT NULL, request_id VARCHAR(64) NOT NULL, remote_addr TEXT, user_agent VARCHAR(256) NOT NULL, metadata TEXT NOT NULL, previous_hash VARCHAR(64) NOT NULL, event_hash VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    for (id, username) in [(1, "alice"), (2, "carol")] {
        sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (?, ?, ?, 0, 1)")
            .bind(id).bind(username).bind(format!("{username}@example.com"))
            .execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Acme', 'acme', datetime('now'))")
        .bind(TENANT).execute(&pool).await.unwrap();
    for (user, role) in [(1, "owner"), (2, "member")] {
        sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, ?, ?, datetime('now'))")
            .bind(uuid::Uuid::new_v4().to_string()).bind(TENANT).bind(user).bind(role)
            .execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO core_tenanttokenusage (id, tenant_id, status, consumed_tokens, reserved_tokens, expires_at, settled_at) VALUES (?, ?, 'settled', 100, 0, NULL, datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string()).bind(TENANT)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenanttokenusage (id, tenant_id, status, consumed_tokens, reserved_tokens, expires_at, settled_at) VALUES (?, ?, 'reserved', 0, 50, datetime('now', '+1 hour'), NULL)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(TENANT)
        .execute(&pool).await.unwrap();
    for (session, user) in [(OWNER_SESSION, 1), (MEMBER_SESSION, 2)] {
        let data = session_token_hash(session);
        sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, ?, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(&data).bind(user).execute(&pool).await.unwrap();
    }
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    (AppState::new(config).unwrap(), path.display().to_string())
}

async fn call(state: &AppState, method: &str, session: &str, body: Value) -> (StatusCode, Value) {
    let uri = format!("/api/v1/tenants/{TENANT}/token-budget/");
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("x-session-token", session)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn returns_limits_and_usage_then_updates_them() {
    let (state, _path) = state().await;
    let (status, body) = call(&state, "GET", OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["daily_limit"], 100000);
    assert_eq!(body["monthly_limit"], 1000000);
    assert_eq!(body["daily_used"], 150);
    assert_eq!(body["monthly_used"], 150);

    let (status, body) = call(&state, "PATCH", OWNER_SESSION, json!({"daily_limit": 200})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["daily_limit"], 200);
    assert_eq!(body["monthly_limit"], 1000000);

    let (status, _) = call(&state, "PUT", OWNER_SESSION, json!({"daily_limit": 300})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&state, "PATCH", OWNER_SESSION, json!({"daily_limit": true})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn members_read_but_cannot_update_and_changes_are_audited() {
    let (state, _path) = state().await;
    let (status, body) = call(&state, "GET", MEMBER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["daily_used"], 150);

    let (status, body) = call(&state, "PATCH", MEMBER_SESSION, json!({"daily_limit": 500})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body["detail"].is_string());

    let (status, _) = call(
        &state,
        "PATCH",
        OWNER_SESSION,
        json!({"daily_limit": 500, "monthly_limit": 900}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pool = sqlx::AnyPool::connect(&format!("sqlite://{_path}"))
        .await
        .unwrap();
    let events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_auditevent WHERE event_type = 'token_budget.updated'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 1);
}

#[tokio::test]
async fn concurrent_first_reads_create_only_one_default_budget() {
    let (state, path) = state().await;
    let (first, second) = tokio::join!(
        call(&state, "GET", OWNER_SESSION, json!({})),
        call(&state, "GET", OWNER_SESSION, json!({})),
    );

    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(second.0, StatusCode::OK);

    let pool = sqlx::AnyPool::connect(&format!("sqlite://{path}"))
        .await
        .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM core_tenanttokenbudget WHERE tenant_id = ?")
            .bind(TENANT)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn expires_reservations_that_were_never_settled() {
    let (state, path) = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("INSERT INTO core_tenanttokenusage (id, tenant_id, status, consumed_tokens, reserved_tokens, expires_at, settled_at) VALUES ('stale-reservation', ?, 'reserved', 0, 40, datetime('now', '-1 hour'), NULL)")
        .bind(TENANT)
        .execute(pool)
        .await
        .unwrap();
    let expired = ai_agent_stack_api::token_budget::expire_stale_reservations(pool, false)
        .await
        .unwrap();
    assert_eq!(expired, 1);
    let status: String = sqlx::query_scalar(
        "SELECT status FROM core_tenanttokenusage WHERE id = 'stale-reservation'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(status, "expired");
    let reserved: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM core_tenanttokenusage WHERE status = 'reserved'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(reserved, 1, "the future reservation must stay open");
    let _ = std::fs::remove_file(path);
}
