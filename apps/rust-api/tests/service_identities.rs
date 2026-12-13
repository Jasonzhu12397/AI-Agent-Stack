use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const TENANT: &str = "service-identity-tenant";
const ADMIN_TOKEN: &str = "service-admin-token";
const MEMBER_TOKEN: &str = "service-member-token";

async fn state() -> (AppState, std::path::PathBuf) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("error")
        .try_init();
    let path = std::env::temp_dir().join(format!(
        "rust-service-identities-{}.sqlite3",
        uuid::Uuid::new_v4()
    ));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let config = Config::for_test(
        "127.0.0.1:0".into(),
        url,
        Some("service-identity-test-secret".into()),
    );
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) \
         VALUES (?, 'Service tenant', 'service-identity-tenant', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    for (id, username, email) in [
        (1_i64, "owner@example.com", "owner@example.com"),
        (2_i64, "member@example.com", "member@example.com"),
    ] {
        sqlx::query(
            "INSERT INTO platform_users (id, username, email, is_active) VALUES (?, ?, ?, 1)",
        )
        .bind(id)
        .bind(username)
        .bind(email)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('service-membership-owner', ?, 1, 'owner', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('service-membership-member', ?, 2, 'member', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    for (token, user_id) in [(ADMIN_TOKEN, 1_i64), (MEMBER_TOKEN, 2_i64)] {
        sqlx::query(
            "INSERT INTO rust_sessions (token_hash, user_id, expires_at) \
             VALUES (?, ?, datetime('now', '+1 day'))",
        )
        .bind(session_token_hash(token))
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO platform_session_activity (token_hash, user_id) VALUES (?, ?)")
            .bind(session_token_hash(token))
            .bind(user_id)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO core_project (id, name, slug, created_at, tenant_id) \
         VALUES ('service-project', 'Service project', 'service-project', CURRENT_TIMESTAMP, ?)",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    (state, path)
}

fn session_request(method: &str, uri: &str, token: &str, body: Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-session-token", token)
        .header("content-type", "application/json");
    if method == "GET" {
        builder = builder.header("content-length", "0");
    }
    builder
        .body(Body::from(if method == "GET" {
            Vec::new()
        } else {
            body.to_string().into_bytes()
        }))
        .unwrap()
}

fn bearer_json_request(method: &str, uri: &str, token: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string().into_bytes()))
        .unwrap()
}

fn bearer_request(method: &str, uri: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap()
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[tokio::test]
async fn service_identity_lifecycle_rotates_and_revokes_tokens() {
    let (state, _path) = state().await;
    let base = format!("/api/v1/tenants/{TENANT}/service-identities/");
    let response = router(state.clone())
        .oneshot(session_request(
            "POST",
            &base,
            ADMIN_TOKEN,
            json!({
                "name": "ci-runner",
                "role": "admin",
                "expires_in_days": 30,
                "project_grants": [{"project_id": "service-project", "role": "admin"}]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = json_body(response).await;
    let identity_id = created["id"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("svc_"));
    assert_eq!(created["status"], "active");
    assert_eq!(created["project_grants"][0]["role"], "admin");

    let members = format!("/api/v1/tenants/{TENANT}/members/");
    let response = router(state.clone())
        .oneshot(bearer_request("GET", &members, &token))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let list = router(state.clone())
        .oneshot(session_request("GET", &base, ADMIN_TOKEN, Value::Null))
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let listed = json_body(list).await;
    assert_eq!(listed[0]["name"], "ci-runner");
    assert!(listed[0].get("token").is_none());

    let response = router(state.clone())
        .oneshot(bearer_json_request(
            "POST",
            &base,
            &token,
            json!({"name": "token-minted-peer", "role": "viewer"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let denied = json_body(response).await;
    assert_eq!(
        denied["error"]["code"],
        "SERVICE_IDENTITY_MANAGEMENT_FORBIDDEN"
    );

    let rotate = format!("{base}{identity_id}/rotate/");
    let response = router(state.clone())
        .oneshot(session_request("POST", &rotate, ADMIN_TOKEN, json!({})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let rotated = json_body(response).await;
    let next_token = rotated["token"].as_str().unwrap().to_string();
    assert_ne!(next_token, token);

    let response = router(state.clone())
        .oneshot(bearer_request("GET", &members, &token))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = router(state.clone())
        .oneshot(bearer_request("GET", &members, &next_token))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let identity = format!("{base}{identity_id}/");
    let response = router(state.clone())
        .oneshot(session_request(
            "PATCH",
            &identity,
            ADMIN_TOKEN,
            json!({"role": "viewer", "project_grants": []}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let updated = json_body(response).await;
    assert_eq!(updated["role"], "viewer");
    assert_eq!(updated["project_grants"].as_array().unwrap().len(), 0);

    let response = router(state.clone())
        .oneshot(session_request(
            "DELETE",
            &identity,
            ADMIN_TOKEN,
            Value::Null,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let response = router(state.clone())
        .oneshot(bearer_request("GET", &members, &next_token))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let list = router(state.clone())
        .oneshot(session_request("GET", &base, ADMIN_TOKEN, Value::Null))
        .await
        .unwrap();
    let listed = json_body(list).await;
    assert_eq!(listed[0]["status"], "revoked");
}

#[tokio::test]
async fn service_identity_rejects_owner_role_and_foreign_projects() {
    let (state, _path) = state().await;
    let base = format!("/api/v1/tenants/{TENANT}/service-identities/");
    let response = router(state.clone())
        .oneshot(session_request(
            "POST",
            &base,
            ADMIN_TOKEN,
            json!({"name": "owner-like", "role": "owner"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "SERVICE_IDENTITY_ROLE_INVALID");

    let response = router(state.clone())
        .oneshot(session_request(
            "POST",
            &base,
            ADMIN_TOKEN,
            json!({
                "name": "foreign-project",
                "project_grants": [{"project_id": "missing-project", "role": "viewer"}]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "SERVICE_IDENTITY_PROJECT_NOT_FOUND");

    let response = router(state.clone())
        .oneshot(session_request("GET", &base, MEMBER_TOKEN, Value::Null))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}
