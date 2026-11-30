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
const SESSION: &str = "owner-session";
const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-registry-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",
        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_tenant (id TEXT PRIMARY KEY, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_projectmembership (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_registryimage (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, name VARCHAR(200) NOT NULL, category VARCHAR(32) NOT NULL, source_repository VARCHAR(200) NOT NULL, build_ref VARCHAR(200) NOT NULL, digest VARCHAR(80) NOT NULL, size_bytes INTEGER NOT NULL, status VARCHAR(16) NOT NULL, stage VARCHAR(16) NOT NULL, scan_status VARCHAR(16) NOT NULL, scan_findings INTEGER NOT NULL DEFAULT 0, sbom_ref VARCHAR(200) NOT NULL DEFAULT '', signed INTEGER NOT NULL DEFAULT 0, promoted_at DATETIME, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_registryevent (id TEXT PRIMARY KEY, image_id TEXT NOT NULL, action VARCHAR(32) NOT NULL, detail TEXT NOT NULL, created_at DATETIME NOT NULL, actor_id INTEGER NOT NULL)",
        "CREATE TABLE platform_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, action VARCHAR(120) NOT NULL, target_ref VARCHAR(200) NOT NULL, metadata TEXT NOT NULL, created_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (2, 'viewer', 'viewer@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Acme', 'acme', datetime('now'))")
        .bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('tm1', ?, 1, 'owner', datetime('now'))")
        .bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id, name, slug, created_at) VALUES (?, ?, 'Console', 'console', datetime('now'))")
        .bind(PROJECT).bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES ('pm1', ?, 1, 'editor', datetime('now'))")
        .bind(PROJECT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('tm2', ?, 2, 'member', datetime('now'))")
        .bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES ('pm2', ?, 2, 'viewer', datetime('now'))")
        .bind(PROJECT).execute(&pool).await.unwrap();
    let data = session_token_hash(SESSION);
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)")
        .bind(&data).execute(&pool).await.unwrap();
    let viewer = session_token_hash("viewer-session");
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 2, datetime('now', '+1 day'), CURRENT_TIMESTAMP)")
        .bind(&viewer).execute(&pool).await.unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    AppState::new(config).unwrap()
}

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_as(state, SESSION, method, uri, body).await
}

async fn call_as(
    state: &AppState,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-session-token", token);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder
        .body(match body {
            Some(value) => Body::from(serde_json::to_vec(&value).unwrap()),
            None => Body::empty(),
        })
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn base(path: &str) -> String {
    format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/registry/{path}")
}

#[tokio::test]
async fn rejects_invalid_digest_and_duplicates() {
    let state = state().await;
    let (status, payload) = call(
        &state,
        "POST",
        &base("images/"),
        Some(json!({"name": "Demo", "category": "platform", "digest": "sha256:abc"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(payload["error"]["code"], "REGISTRY_DIGEST_REQUIRED");

    let body = json!({"name": "Demo", "category": "platform", "digest": DIGEST});
    let (status, payload) = call(&state, "POST", &base("images/"), Some(body.clone())).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(payload["status"], "scanning");
    assert_eq!(payload["stage"], "dev");
    assert_eq!(payload["scan_status"], "pending");

    let (status, payload) = call(&state, "POST", &base("images/"), Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(payload["error"]["code"], "REGISTRY_IMAGE_EXISTS");

    let (status, payload) = call(&state, "GET", &base("summary/"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["total"], 1);
}

#[tokio::test]
async fn enforces_scan_sign_and_promotion_order() {
    let state = state().await;
    let (status, payload) = call(
        &state,
        "POST",
        &base("images/"),
        Some(json!({"name": "Demo", "category": "platform", "digest": DIGEST})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = payload["id"].as_str().unwrap().to_string();

    let (status, payload) = call(
        &state,
        "POST",
        &base(&format!("images/{id}/sign/")),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(payload["error"]["code"], "REGISTRY_SIGN_REQUIRES_SCAN");

    let (status, payload) = call(
        &state,
        "POST",
        &base(&format!("images/{id}/scan/")),
        Some(json!({"scan_status": "passed", "findings": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payload["status"], "ready");
    assert_eq!(payload["scan_status"], "passed");

    let (status, payload) = call(
        &state,
        "POST",
        &base(&format!("images/{id}/promote/")),
        Some(json!({"stage": "production"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(payload["error"]["code"], "REGISTRY_PROMOTION_ORDER");

    let (status, _) = call(
        &state,
        "POST",
        &base(&format!("images/{id}/promote/")),
        Some(json!({"stage": "staging"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, payload) = call(
        &state,
        "POST",
        &base(&format!("images/{id}/promote/")),
        Some(json!({"stage": "production"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(payload["error"]["code"], "REGISTRY_SIGNATURE_REQUIRED");

    let (status, _) = call(
        &state,
        "POST",
        &base(&format!("images/{id}/sign/")),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, payload) = call(
        &state,
        "POST",
        &base(&format!("images/{id}/promote/")),
        Some(json!({"stage": "production"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "payload={payload}");
    assert_eq!(payload["stage"], "production");

    let (status, payload) = call(&state, "GET", &base(&format!("images/{id}/events/")), None).await;
    assert_eq!(status, StatusCode::OK);
    let actions: Vec<String> = payload["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(actions.contains(&"registered".to_string()));
    assert!(actions.contains(&"scanned".to_string()));
    assert!(actions.contains(&"signed".to_string()));
    assert!(actions.contains(&"promoted".to_string()));
}

#[tokio::test]
async fn project_viewers_cannot_mutate_registry_images() {
    let state = state().await;
    let (status, payload) = call_as(&state, "viewer-session", "GET", &base("images/"), None).await;
    assert_eq!(status, StatusCode::OK, "{payload}");

    let (status, payload) = call_as(
        &state,
        "viewer-session",
        "POST",
        &base("images/"),
        Some(json!({"name": "Viewer", "category": "platform", "digest": DIGEST})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{payload}");
    assert_eq!(payload["error"]["code"], "PERMISSION_DENIED");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM core_registryimage")
        .fetch_one(state.identity_pool.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(count, 0);
}
