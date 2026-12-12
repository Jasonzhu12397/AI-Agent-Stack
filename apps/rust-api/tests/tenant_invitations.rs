use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const TENANT: &str = "invitation-tenant";
const ADMIN_TOKEN: &str = "admin-session-token";
const INVITEE_TOKEN: &str = "invitee-session-token";
const OTHER_TOKEN: &str = "other-session-token";

async fn state() -> (AppState, std::path::PathBuf) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("error")
        .try_init();
    let path =
        std::env::temp_dir().join(format!("rust-invitations-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let config = Config::for_test(
        "127.0.0.1:0".into(),
        url,
        Some("invitation-test-secret".into()),
    );
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) \
         VALUES (?, 'Invitation tenant', 'invitation-tenant', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    for (id, username, email) in [
        (1_i64, "admin@example.com", "admin@example.com"),
        (2_i64, "invitee@example.com", "invitee@example.com"),
        (3_i64, "other@example.com", "other@example.com"),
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
         VALUES ('membership-admin', ?, 1, 'owner', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    for (token, user_id) in [
        (ADMIN_TOKEN, 1_i64),
        (INVITEE_TOKEN, 2_i64),
        (OTHER_TOKEN, 3_i64),
    ] {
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
    (state, path)
}

fn call(_state: &AppState, method: &str, uri: &str, token: &str, body: Value) -> Request<Body> {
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
async fn invitation_is_email_bound_single_use_and_creates_membership() {
    let (state, path) = state().await;
    let create_uri = format!("/api/v1/tenants/{TENANT}/invitations/");
    let accept_uri = "/api/v1/auth/invitations/accept/";

    let response = router(state.clone())
        .oneshot(call(
            &state,
            "POST",
            &create_uri,
            ADMIN_TOKEN,
            json!({"email": "Invitee@Example.com", "role": "member"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = json_body(response).await;
    let token = created["token"].as_str().unwrap().to_string();
    let invitation_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["email"], "invitee@example.com");
    assert!(created["accept_url"].as_str().unwrap().contains(&token));

    let response = router(state.clone())
        .oneshot(call(
            &state,
            "POST",
            accept_uri,
            OTHER_TOKEN,
            json!({"token": token}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let mismatch = json_body(response).await;
    assert_eq!(mismatch["error"]["code"], "INVITATION_EMAIL_MISMATCH");

    let response = router(state.clone())
        .oneshot(call(
            &state,
            "POST",
            accept_uri,
            INVITEE_TOKEN,
            json!({"token": token}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let accepted = json_body(response).await;
    assert_eq!(accepted["tenant_id"], TENANT);
    assert_eq!(accepted["role"], "member");

    let pool = state.identity_pool.as_ref().unwrap();
    let membership: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND user_id = 2 AND role = 'member'",
    )
    .bind(TENANT)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(membership, 1);

    let response = router(state.clone())
        .oneshot(call(
            &state,
            "POST",
            accept_uri,
            INVITEE_TOKEN,
            json!({"token": token}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let reused = json_body(response).await;
    assert_eq!(reused["error"]["code"], "INVITATION_ALREADY_ACCEPTED");

    let response = router(state.clone())
        .oneshot(call(&state, "GET", &create_uri, ADMIN_TOKEN, Value::Null))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let rows = json_body(response).await;
    assert_eq!(rows[0]["status"], "accepted");
    assert_eq!(rows[0]["id"], invitation_id);
    assert!(rows[0].get("token").is_none());

    let revoke_uri = format!("/api/v1/tenants/{TENANT}/invitations/{invitation_id}/");
    let response = router(state.clone())
        .oneshot(call(
            &state,
            "DELETE",
            &revoke_uri,
            ADMIN_TOKEN,
            Value::Null,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);

    drop(state);
    let _ = std::fs::remove_file(path);
}
