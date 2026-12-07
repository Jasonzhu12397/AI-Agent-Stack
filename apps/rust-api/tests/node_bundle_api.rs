use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const CSRF: &str = "0123456789abcdef0123456789abcdef";

async fn state(media_root: String) -> AppState {
    let path = std::env::temp_dir().join(format!("rust-bundles-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",
        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type VARCHAR(32) NOT NULL, credential_hash TEXT NOT NULL, PRIMARY KEY (user_id, credential_type))",
        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL)",
        "CREATE TABLE core_projectmembership (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, event_type VARCHAR(64) NOT NULL, resource_type VARCHAR(64) NOT NULL, resource_id TEXT, outcome VARCHAR(16) NOT NULL, request_id VARCHAR(64) NOT NULL, remote_addr VARCHAR(39), user_agent TEXT NOT NULL, metadata TEXT NOT NULL, previous_hash VARCHAR(64), event_hash VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_nodebundle (id VARCHAR(32) PRIMARY KEY, tenant_id VARCHAR(32) NOT NULL, project_id VARCHAR(32) NOT NULL, name VARCHAR(120) NOT NULL, version VARCHAR(40) NOT NULL, sha256 CHAR(64) NOT NULL, size_bytes BIGINT NOT NULL, storage_path VARCHAR(500) NOT NULL, created_by_id BIGINT, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE UNIQUE INDEX core_nodebundle_project_name_version ON core_nodebundle (project_id, name, version)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id) VALUES ('project-1', 'tenant-1')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('m1', 'tenant-1', 1, 'owner', datetime('now'))")
        .execute(&pool).await.unwrap();
    let session = session_token_hash("bundle-session");
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let mut config = Config::for_test("127.0.0.1:0".into(), url, Some("bundle-secret".to_string()));
    config.media_root = media_root;
    AppState::new(config).unwrap()
}

fn archive() -> (Vec<u8>, String) {
    let bytes = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03];
    let digest = hex::encode(Sha256::digest(&bytes));
    (bytes, digest)
}

fn auth(mut request: Request<Body>) -> Request<Body> {
    request.headers_mut().insert(
        "cookie",
        format!("sessionid=bundle-session; csrftoken={CSRF}")
            .parse()
            .unwrap(),
    );
    request.headers_mut().insert(
        "x-csrftoken",
        format!("{}{}", "a".repeat(32), CSRF).parse().unwrap(),
    );
    request
}

async fn body(response: axum::response::Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn uploads_lists_and_serves_a_signed_bundle_ticket() {
    let root = std::env::temp_dir().join(format!("bundle-media-{}", uuid::Uuid::new_v4()));
    let state = state(root.to_string_lossy().to_string()).await;
    let (bytes, digest) = archive();
    let upload = json!({
        "name": "eph-node-files",
        "version": "1.0.0",
        "sha256": digest,
        "archive_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
    });
    let request = auth(
        Request::builder()
            .method("POST")
            .uri("/api/v1/tenants/tenant-1/projects/project-1/node-bundles/")
            .header("content-type", "application/json")
            .body(Body::from(upload.to_string()))
            .unwrap(),
    );
    let (status, created) = body(router(state.clone()).oneshot(request).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    assert_eq!(created["sha256"], digest);

    let request = auth(
        Request::builder()
            .method("GET")
            .uri("/api/v1/tenants/tenant-1/projects/project-1/node-bundles/")
            .body(Body::empty())
            .unwrap(),
    );
    let (status, listed) = body(router(state.clone()).oneshot(request).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["count"], 1);

    let request = auth(
        Request::builder()
            .method("GET")
            .uri("/api/v1/tenants/tenant-1/projects/project-1/node-bundles/lock/")
            .body(Body::empty())
            .unwrap(),
    );
    let (status, lock) = body(router(state.clone()).oneshot(request).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{lock}");
    assert_eq!(lock["format"], "ai-agent-stack-node-image-lock/v1");
    assert_eq!(lock["bundles"].as_array().unwrap().len(), 1);
    assert_eq!(lock["bundles"][0]["sha256"], digest);
    assert_eq!(lock["bundles"][0]["archive"], "eph-node-files-1.0.0.tar.gz");
    let lock_url = lock["bundles"][0]["download_url"].as_str().unwrap();
    let lock_path = lock_url.strip_prefix("http://127.0.0.1:18080").unwrap();
    let request = Request::builder()
        .method("GET")
        .uri(lock_path)
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let locked = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    assert_eq!(locked.as_ref(), bytes.as_slice());

    let request = auth(
        Request::builder()
            .method("POST")
            .uri(format!(
                "/api/v1/tenants/tenant-1/projects/project-1/node-bundles/{id}/ticket/"
            ))
            .body(Body::from("{}"))
            .unwrap(),
    );
    let (status, ticket) = body(router(state.clone()).oneshot(request).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{ticket}");
    let url = ticket["download_url"].as_str().unwrap();
    let path = url.strip_prefix("http://127.0.0.1:18080").unwrap();

    let request = Request::builder()
        .method("GET")
        .uri(path)
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("content-disposition").unwrap(),
        "attachment; filename=\"eph-node-files-1.0.0.tar.gz\""
    );
    let downloaded = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    assert_eq!(downloaded.as_ref(), bytes.as_slice());

    let request = Request::builder()
        .method("GET")
        .uri(path.replace("signature=", "signature=bad"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router(state).oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn rejects_a_digest_that_does_not_match_the_archive() {
    let root = std::env::temp_dir().join(format!("bundle-media-{}", uuid::Uuid::new_v4()));
    let state = state(root.to_string_lossy().to_string()).await;
    let (bytes, _) = archive();
    let upload = json!({
        "name": "target-node-files",
        "version": "1.0.0",
        "sha256": "0".repeat(64),
        "archive_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
    });
    let request = auth(
        Request::builder()
            .method("POST")
            .uri("/api/v1/tenants/tenant-1/projects/project-1/node-bundles/")
            .header("content-type", "application/json")
            .body(Body::from(upload.to_string()))
            .unwrap(),
    );
    let (status, error) = body(router(state).oneshot(request).await.unwrap()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "DIGEST_MISMATCH");
}
