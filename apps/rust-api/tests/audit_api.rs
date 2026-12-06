use ai_agent_stack_api::audit::{record_event, AuditEvent};
use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "local-only-change-before-production";
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const PROJECT: &str = "22222222-2222-2222-2222-222222222222";
const OWNER_SESSION: &str = "owner-session";
const MEMBER_SESSION: &str = "member-session";
const STAFF_SESSION: &str = "staff-session";

async fn state() -> (AppState, String) {
    let path = std::env::temp_dir().join(format!("rust-audit-{}.sqlite3", uuid::Uuid::new_v4()));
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
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, event_type VARCHAR(120) NOT NULL, resource_type VARCHAR(80) NOT NULL, resource_id VARCHAR(64) NOT NULL, outcome VARCHAR(16) NOT NULL, request_id VARCHAR(64) NOT NULL, remote_addr TEXT, user_agent VARCHAR(256) NOT NULL, metadata TEXT NOT NULL, previous_hash VARCHAR(64) NOT NULL, event_hash VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    for (id, username, staff) in [(1, "alice", 0), (2, "carol", 0), (3, "root", 1)] {
        sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (?, ?, ?, ?, 1)")
            .bind(id)
            .bind(username)
            .bind(format!("{username}@example.com"))
            .bind(staff)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Acme', 'acme', datetime('now'))")
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    for (user, role) in [(1, "owner"), (2, "member")] {
        sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, ?, ?, datetime('now'))")
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(TENANT)
            .bind(user)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO core_project (id, tenant_id, name, slug, created_at) VALUES (?, ?, 'Console', 'console', datetime('now'))")
        .bind(PROJECT)
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    for (session, user) in [(OWNER_SESSION, 1), (MEMBER_SESSION, 2), (STAFF_SESSION, 3)] {
        let data = session_token_hash(session);
        sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, ?, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(&data).bind(user).execute(&pool).await.unwrap();
    }
    for event_type in ["tenant.created", "project.created"] {
        record_event(
            &pool,
            &url,
            AuditEvent {
                tenant_id: Some(TENANT),
                project_id: Some(PROJECT),
                event_type,
                resource_type: "tenant",
                resource_id: TENANT,
                outcome: "success",
                actor_id: Some(1),
                request_id: "req-1",
                remote_addr: None,
                user_agent: "test",
                metadata: json!({"name": "Acme", "nested": {"b": 2, "a": 1}}),
            },
        )
        .await
        .unwrap();
    }
    record_event(
        &pool,
        &url,
        AuditEvent {
            tenant_id: None,
            project_id: None,
            event_type: "auth.login.succeeded",
            resource_type: "session",
            resource_id: "",
            outcome: "success",
            actor_id: Some(3),
            request_id: "",
            remote_addr: None,
            user_agent: "test",
            metadata: json!({"reason": "authenticated"}),
        },
    )
    .await
    .unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    (AppState::new(config).unwrap(), path.display().to_string())
}

async fn get_bytes(state: &AppState, uri: &str, session: &str) -> (StatusCode, String, Vec<u8>) {
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("cookie", format!("sessionid={session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, content_type, bytes)
}

async fn get(state: &AppState, uri: &str, session: &str) -> (StatusCode, Value) {
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("cookie", format!("sessionid={session}"))
                .body(Body::empty())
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
async fn lists_and_verifies_the_tenant_hash_chain() {
    let (state, _path) = state().await;
    let uri = format!("/api/v1/tenants/{TENANT}/audit-events/");
    let (status, body) = get(&state, &uri, OWNER_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);
    assert_eq!(body["results"][0]["event_type"], "project.created");
    assert_eq!(body["results"][0]["metadata"]["nested"]["a"], 1);

    let (status, body) = get(&state, &format!("{uri}verify/"), OWNER_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], true);
    assert_eq!(body["verified_count"], 2);

    let (status, body) = get(&state, &uri, MEMBER_SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body["detail"].is_string());
}

#[tokio::test]
async fn detects_tampering_and_protects_the_global_chain() {
    let (state, path) = state().await;
    let pool = sqlx::AnyPool::connect(&format!("sqlite://{path}"))
        .await
        .unwrap();
    sqlx::query("UPDATE core_auditevent SET metadata = ? WHERE event_type = 'project.created'")
        .bind(r#"{"name":"Tampered"}"#)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = get(
        &state,
        &format!("/api/v1/tenants/{TENANT}/audit-events/verify/"),
        OWNER_SESSION,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], false);
    assert!(body["invalid_event_id"].is_string());

    let (status, body) = get(&state, "/api/v1/audit-events/global/", STAFF_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);

    let (status, body) = get(
        &state,
        "/api/v1/audit-events/global/?q=login&outcome=success",
        STAFF_SESSION,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    let (status, body) = get(
        &state,
        "/api/v1/audit-events/global/?q=login&outcome=denied",
        STAFF_SESSION,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    let (status, _) = get(&state, "/api/v1/audit-events/global/", OWNER_SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = get(&state, "/api/v1/audit-events/global/verify/", STAFF_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], true);
}

#[tokio::test]
async fn exports_the_tenant_audit_chain_as_escaped_csv() {
    let (state, _path) = state().await;
    let uri = format!("/api/v1/tenants/{TENANT}/audit-events/export/");
    let (status, content_type, bytes) = get_bytes(&state, &uri, OWNER_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/csv"));
    let csv = String::from_utf8(bytes).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 3, "{csv}");
    assert!(lines[0].starts_with("created_at,id,actor_id,actor_username,event_type"));
    assert!(lines[1].contains("tenant.created"));
    assert!(lines[2].contains("project.created"));
    assert!(lines[1].contains(r#""{""name"":""Acme"","#));

    let (status, _content_type, bytes) =
        get_bytes(&state, &format!("{uri}?q=project"), OWNER_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    let csv = String::from_utf8(bytes).unwrap();
    assert_eq!(csv.lines().count(), 2, "{csv}");
    assert!(csv.contains("project.created"));

    let (status, content_type, bytes) = get_bytes(&state, &uri, MEMBER_SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(content_type.starts_with("application/json"));
    assert!(String::from_utf8(bytes).unwrap().contains("audit events"));
}

#[tokio::test]
async fn exports_the_global_authentication_chain_for_platform_staff_only() {
    let (state, _path) = state().await;
    let uri = "/api/v1/audit-events/global/export/";
    let (status, _content_type, _bytes) = get_bytes(&state, uri, OWNER_SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, content_type, bytes) = get_bytes(&state, uri, STAFF_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/csv"));
    let csv = String::from_utf8(bytes).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 2, "{csv}");
    assert!(lines[1].contains("auth.login.succeeded"));

    let (status, _content_type, bytes) =
        get_bytes(&state, &format!("{uri}?q=project"), STAFF_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    let csv = String::from_utf8(bytes).unwrap();
    assert_eq!(csv.lines().count(), 1, "{csv}");

    let (status, body) = get(
        &state,
        "/api/v1/audit-events/global/?from=2099-01-01&to=2099-01-02",
        STAFF_SESSION,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn filters_audit_events_by_text_outcome_and_date() {
    let (state, _path) = state().await;
    let base = format!("/api/v1/tenants/{TENANT}/audit-events/");
    let today = chrono::Utc::now().date_naive().to_string();

    let (status, body) = get(&state, &format!("{base}?q=project"), OWNER_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["results"][0]["event_type"], "project.created");

    let (status, body) = get(&state, &format!("{base}?outcome=success"), OWNER_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);

    let (status, body) = get(
        &state,
        &format!("{base}?from={today}&to={today}"),
        OWNER_SESSION,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);

    let (status, body) = get(&state, &format!("{base}?q=absent"), OWNER_SESSION).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, body) = get(
        &state,
        &format!("{base}?from=2026-12-08&to=2026-12-01"),
        OWNER_SESSION,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["detail"].is_string());
}
