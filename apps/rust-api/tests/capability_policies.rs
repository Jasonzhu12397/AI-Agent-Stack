use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const TENANT: &str = "policy-tenant";
const OWNER_TOKEN: &str = "policy-owner-token";
const MEMBER_TOKEN: &str = "policy-member-token";

async fn state() -> (AppState, std::path::PathBuf) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("error")
        .try_init();
    let path = std::env::temp_dir().join(format!(
        "rust-capability-policy-{}.sqlite3",
        uuid::Uuid::new_v4()
    ));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let config = Config::for_test(
        "127.0.0.1:0".into(),
        url,
        Some("capability-policy-test-secret".into()),
    );
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) \
         VALUES (?, 'Policy tenant', 'policy-tenant', CURRENT_TIMESTAMP)",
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
         VALUES ('policy-owner', ?, 1, 'owner', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('policy-member', ?, 2, 'member', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    for (token, user_id) in [(OWNER_TOKEN, 1_i64), (MEMBER_TOKEN, 2_i64)] {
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
    for (id, slug) in [
        ("policy-project-a", "project-a"),
        ("policy-project-b", "project-b"),
    ] {
        sqlx::query(
            "INSERT INTO core_project (id, name, slug, created_at, tenant_id) \
             VALUES (?, ?, ?, CURRENT_TIMESTAMP, ?)",
        )
        .bind(id)
        .bind(slug)
        .bind(slug)
        .bind(TENANT)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO core_agentplugindefinition \
         (id, plugin_key, name, description, version, protocol, endpoint_url, auth_required, \
          capabilities, input_schema, output_schema, timeout_seconds, max_concurrency, enabled, \
          created_at, updated_at, created_by_id, tenant_id, manifest, credential_ref) \
         VALUES ('policy-plugin', 'policy-plugin', 'Policy plugin', '', '1.0.0', 'mcp', \
          'https://example.invalid/mcp', 0, '[]', '{}', '{}', 30, 4, 1, \
          CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, 1, ?, '{}', '')",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    (state, path)
}

fn request(method: &str, uri: &str, token: &str, body: Value) -> Request<Body> {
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

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[tokio::test]
async fn capability_policy_round_trips_and_replaces_rules_atomically() {
    let (state, _path) = state().await;
    let uri = format!("/api/v1/tenants/{TENANT}/capability-policy/");

    let response = router(state.clone())
        .oneshot(request("GET", &uri, OWNER_TOKEN, Value::Null))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let initial = json_body(response).await;
    assert_eq!(initial["default_effect"], "allow");
    assert_eq!(initial["rules"].as_array().unwrap().len(), 0);

    let response = router(state.clone())
        .oneshot(request(
            "PUT",
            &uri,
            OWNER_TOKEN,
            json!({
                "default_effect": "deny",
                "rules": [
                    {
                        "project_id": "policy-project-a",
                        "plugin_id": "policy-plugin",
                        "capability": "github.create_issue",
                        "effect": "allow"
                    },
                    {
                        "plugin_id": "policy-plugin",
                        "capability": "github.delete_repo",
                        "effect": "deny"
                    }
                ]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let updated = json_body(response).await;
    assert_eq!(updated["default_effect"], "deny");
    assert_eq!(updated["rules"].as_array().unwrap().len(), 2);

    let response = router(state.clone())
        .oneshot(request("GET", &uri, OWNER_TOKEN, Value::Null))
        .await
        .unwrap();
    let listed = json_body(response).await;
    assert_eq!(listed["default_effect"], "deny");
    assert_eq!(listed["rules"].as_array().unwrap().len(), 2);

    let response = router(state.clone())
        .oneshot(request(
            "PUT",
            &uri,
            OWNER_TOKEN,
            json!({"default_effect": "allow", "rules": []}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = router(state.clone())
        .oneshot(request("GET", &uri, OWNER_TOKEN, Value::Null))
        .await
        .unwrap();
    let cleared = json_body(response).await;
    assert_eq!(cleared["default_effect"], "allow");
    assert_eq!(cleared["rules"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn capability_policy_rejects_invalid_scopes_and_non_admins() {
    let (state, _path) = state().await;
    let uri = format!("/api/v1/tenants/{TENANT}/capability-policy/");

    let response = router(state.clone())
        .oneshot(request("GET", &uri, MEMBER_TOKEN, Value::Null))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = router(state.clone())
        .oneshot(request(
            "POST",
            &format!("/api/v1/tenants/{TENANT}/service-identities/"),
            OWNER_TOKEN,
            json!({"name": "policy-bot", "role": "admin"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let identity = json_body(response).await;
    let service_token = identity["token"].as_str().unwrap().to_string();
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(&uri)
                .header("authorization", format!("Bearer {service_token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"default_effect": "allow", "rules": []}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = json_body(response).await;
    assert_eq!(
        body["error"]["code"],
        "CAPABILITY_POLICY_MANAGEMENT_FORBIDDEN"
    );

    let response = router(state.clone())
        .oneshot(request(
            "PUT",
            &uri,
            OWNER_TOKEN,
            json!({"default_effect": "block", "rules": []}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "CAPABILITY_POLICY_INVALID");

    let response = router(state.clone())
        .oneshot(request(
            "PUT",
            &uri,
            OWNER_TOKEN,
            json!({
                "default_effect": "allow",
                "rules": [{"project_id": "missing-project", "effect": "deny"}]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "CAPABILITY_POLICY_PROJECT_NOT_FOUND");

    let response = router(state.clone())
        .oneshot(request(
            "PUT",
            &uri,
            OWNER_TOKEN,
            json!({
                "default_effect": "allow",
                "rules": [{"plugin_id": "missing-plugin", "effect": "deny"}]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "CAPABILITY_POLICY_PLUGIN_NOT_FOUND");

    let response = router(state.clone())
        .oneshot(request(
            "PUT",
            &uri,
            OWNER_TOKEN,
            json!({
                "default_effect": "allow",
                "rules": [
                    {"capability": "github.delete_repo", "effect": "deny"},
                    {"capability": "github.delete_repo", "effect": "deny"}
                ]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "CAPABILITY_POLICY_INVALID");
}
