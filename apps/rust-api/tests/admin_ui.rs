use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

const STAFF_SESSION: &str = "admin-staff";
const USER_SESSION: &str = "admin-user";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-admin-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",
        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type VARCHAR(32) NOT NULL, credential_hash TEXT NOT NULL, PRIMARY KEY (user_id, credential_type))",
        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_demorecord (id TEXT PRIMARY KEY, name VARCHAR(80) NOT NULL, secret VARCHAR(80) NOT NULL, note VARCHAR(200) NOT NULL)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE rust_admin_grant (user_id INTEGER NOT NULL, table_name VARCHAR(128) NOT NULL, can_view INTEGER NOT NULL DEFAULT 0, can_change INTEGER NOT NULL DEFAULT 0, can_delete INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (user_id, table_name))",
        "CREATE TABLE core_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, event_type VARCHAR(80) NOT NULL, resource_type VARCHAR(80) NOT NULL, resource_id VARCHAR(160) NOT NULL, outcome VARCHAR(16) NOT NULL, request_id VARCHAR(64) NOT NULL, remote_addr VARCHAR(64), user_agent VARCHAR(300) NOT NULL, metadata TEXT NOT NULL, previous_hash VARCHAR(64) NOT NULL, event_hash VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 1, 1), (2, 'bob', 'bob@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    // Migration 0008 seeds this wildcard for staff that existed before the
    // least-privilege switch; a newly created staff account starts with none.
    sqlx::query("INSERT INTO rust_admin_grant (user_id, table_name, can_view, can_change, can_delete) VALUES (1, '*', 1, 1, 1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_demorecord (id, name, secret, note) VALUES ('rec-1', 'first', 'super-secret', 'hello')")
        .execute(&pool)
        .await
        .unwrap();
    for (session, user_id) in [(STAFF_SESSION, 1_i64), (USER_SESSION, 2_i64)] {
        let hash = session_token_hash(session);
        sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, ?, datetime('now', '+1 day'), datetime('now'))")
            .bind(&hash)
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO platform_session_activity (token_hash, user_id, created_at, last_activity) VALUES (?, ?, datetime('now'), datetime('now'))")
            .bind(&hash)
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, None);
    AppState::new(config).unwrap()
}

async fn call(
    state: &AppState,
    session: &str,
    method: &str,
    uri: &str,
    form: Option<String>,
) -> (StatusCode, String, Option<String>) {
    let mut builder = Request::builder().method(method).uri(uri).header(
        "cookie",
        format!("sessionid={session}; csrftoken={}", "a".repeat(32)),
    );
    let body = match form {
        Some(form) => {
            builder = builder.header("content-type", "application/x-www-form-urlencoded");
            Body::from(form)
        }
        None => Body::empty(),
    };
    let response = router(state.clone())
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .map(|value| value.to_str().unwrap().to_owned());
    let body = axum::body::to_bytes(response.into_body(), 4 << 20)
        .await
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&body).into_owned(),
        location,
    )
}

#[tokio::test]
async fn redirects_anonymous_and_forbids_non_staff() {
    let state = state().await;
    let (status, _, location) = call(&state, "", "GET", "/admin/", None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/login"));
    let (status, _, _) = call(&state, USER_SESSION, "GET", "/admin/", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn lists_masks_and_edits_records() {
    let state = state().await;
    let (status, body, _) = call(
        &state,
        STAFF_SESSION,
        "GET",
        "/admin/core_demorecord/",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("first"));
    assert!(body.contains("[redacted]"));
    assert!(!body.contains("super-secret"));

    let (status, _, location) = call(
        &state,
        STAFF_SESSION,
        "POST",
        "/admin/core_demorecord/rec-1/",
        Some(format!(
            "csrfmiddlewaretoken={}&name=updated&note=changed",
            "a".repeat(64)
        )),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/admin/core_demorecord/rec-1/"),);

    let pool = state.identity_pool.as_ref().unwrap();
    let row: (String, String, String) =
        sqlx::query_as("SELECT name, secret, note FROM core_demorecord WHERE id = 'rec-1'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        row,
        ("updated".into(), "super-secret".into(), "changed".into())
    );
    let (status, detail, _) = call(
        &state,
        STAFF_SESSION,
        "GET",
        "/admin/core_demorecord/rec-1/",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(detail.contains("admin.record.changed"));
    assert!(detail.contains("History"));

    let (status, csv, _) = call(
        &state,
        STAFF_SESSION,
        "GET",
        "/admin/core_demorecord/export/",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.starts_with("id,name,secret,note"));
    assert!(csv.contains("[redacted]"));
    assert!(!csv.contains("super-secret"));

    let audit: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM core_auditevent WHERE event_type = 'admin.record.changed'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(audit.0, 1);
}

#[tokio::test]
async fn hides_sensitive_tables_and_deletes_records() {
    let state = state().await;
    let (status, _, _) = call(
        &state,
        STAFF_SESSION,
        "GET",
        "/admin/platform_credentials/",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = call(
        &state,
        STAFF_SESSION,
        "POST",
        "/admin/core_demorecord/rec-1/",
        Some(format!(
            "csrfmiddlewaretoken={}&action=delete",
            "a".repeat(64)
        )),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let pool = state.identity_pool.as_ref().unwrap();
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM core_demorecord")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count.0, 0);
}

#[tokio::test]
async fn rejects_writes_without_csrf_and_deletes_in_bulk() {
    let state = state().await;
    let (status, _, _) = call(
        &state,
        STAFF_SESSION,
        "POST",
        "/admin/core_demorecord/rec-1/",
        Some("name=hijacked".into()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, location) = call(
        &state,
        STAFF_SESSION,
        "POST",
        "/admin/core_demorecord/",
        Some(format!(
            "csrfmiddlewaretoken={}&action=delete_selected&ids=rec-1",
            "a".repeat(64)
        )),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/admin/core_demorecord/"));
    let pool = state.identity_pool.as_ref().unwrap();
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM core_demorecord")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count.0, 0);
}

#[tokio::test]
async fn per_table_grants_narrow_and_block_writes() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("DELETE FROM rust_admin_grant WHERE user_id = 1")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO rust_admin_grant (user_id, table_name, can_view, can_change, can_delete) VALUES (1, 'core_demorecord', 1, 0, 0), (1, 'core_tenantmembership', 1, 1, 0)")
        .execute(pool)
        .await
        .unwrap();

    let (status, body, _) = call(
        &state,
        STAFF_SESSION,
        "GET",
        "/admin/core_demorecord/",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("first"));

    let (status, body, _) = call(
        &state,
        STAFF_SESSION,
        "GET",
        "/admin/core_auditevent/",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body, _) = call(
        &state,
        STAFF_SESSION,
        "POST",
        "/admin/core_demorecord/rec-1/",
        Some(format!(
            "csrfmiddlewaretoken={}&name=nope&note=nope",
            "a".repeat(64)
        )),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body, _) = call(
        &state,
        STAFF_SESSION,
        "POST",
        "/admin/core_demorecord/",
        Some(format!(
            "csrfmiddlewaretoken={}&action=delete_selected&ids=rec-1",
            "a".repeat(64)
        )),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body, _) = call(&state, STAFF_SESSION, "GET", "/admin/permissions/", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn unrestricted_staff_can_grant_permissions() {
    let state = state().await;
    let (status, body, _) = call(&state, STAFF_SESSION, "GET", "/admin/permissions/", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("core_demorecord"));

    let (status, _, location) = call(
        &state,
        STAFF_SESSION,
        "POST",
        "/admin/permissions/",
        Some(format!(
            "csrfmiddlewaretoken={}&username=alice&table=core_demorecord&view=1",
            "a".repeat(64)
        )),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location.as_deref(), Some("/admin/permissions/"));
    let pool = state.identity_pool.as_ref().unwrap();
    let row: (i64, i64, i64) = sqlx::query_as(
        "SELECT can_view, can_change, can_delete FROM rust_admin_grant WHERE user_id = 1 AND table_name = 'core_demorecord'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(row, (1, 0, 0));
}

#[tokio::test]
async fn change_permission_without_delete_cannot_delete_record() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("DELETE FROM rust_admin_grant WHERE user_id = 1")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO rust_admin_grant (user_id, table_name, can_view, can_change, can_delete) VALUES (1, 'core_demorecord', 1, 1, 0)")
        .execute(pool)
        .await
        .unwrap();

    let (status, body, _) = call(
        &state,
        STAFF_SESSION,
        "POST",
        "/admin/core_demorecord/rec-1/",
        Some(format!(
            "csrfmiddlewaretoken={}&action=delete",
            "a".repeat(64)
        )),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM core_demorecord")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn grant_store_failure_denies_access_instead_of_widening_it() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("INSERT INTO rust_admin_grant (user_id, table_name, can_view, can_change, can_delete) VALUES (1, 'core_demorecord', 1, 1, 1)")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DROP TABLE rust_admin_grant")
        .execute(pool)
        .await
        .unwrap();

    let (status, body, _) = call(
        &state,
        STAFF_SESSION,
        "GET",
        "/admin/core_demorecord/",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(!body.contains("first"));
}

#[tokio::test]
async fn staff_without_grants_is_denied_admin_tables() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("DELETE FROM rust_admin_grant WHERE user_id = 1")
        .execute(pool)
        .await
        .unwrap();
    let (status, body, _) = call(
        &state,
        STAFF_SESSION,
        "GET",
        "/admin/core_demorecord/",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains("super-secret"));
}
