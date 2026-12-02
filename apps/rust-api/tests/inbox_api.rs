use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::inbox_api;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "local-only-change-before-production";
const SESSION: &str = "inbox-session";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-inbox-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.clone().expect("pool");
    sqlx::query(
        "INSERT INTO platform_users (id, username, email, is_staff, is_active) \
         VALUES (1, 'inboxer', 'inbox@example.com', 0, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let hash = session_token_hash(SESSION);
    sqlx::query(
        "INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) \
         VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();
    state
}

async fn call(state: &AppState, method: &str, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(
            "cookie",
            format!(
                "sessionid={SESSION}; csrftoken={}",
                "0123456789abcdef0123456789abcdef"
            ),
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .body(Body::empty())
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

async fn set_preference(state: &AppState, in_app: bool) {
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_userpreference (id, user_id, namespace, \"values\", updated_by_id, updated_at) \
         VALUES ('pref-1', 1, 'notification-delivery', ?, 1, CURRENT_TIMESTAMP)",
    )
    .bind(json!({"in_app": in_app, "email": false, "push": false}).to_string())
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn failures_land_in_the_inbox_and_can_be_read() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let recorded = inbox_api::record(
        pool,
        inbox_api::Notice {
            tenant_id: "tenant-a",
            project_id: Some("project-a"),
            user_id: 1,
            kind: "task.failed",
            title: "workflow run failed",
            body: "The run exceeded its timeout.",
            link: "/workflows?task=t1",
        },
    )
    .await
    .unwrap();
    assert!(recorded);

    let (status, body) = call(&state, "GET", "/api/v1/notifications/inbox/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unread"], 1);
    assert_eq!(body["results"][0]["title"], "workflow run failed");

    let id = body["results"][0]["id"].as_str().unwrap().to_string();
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/notifications/inbox/{id}/read/"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["is_read"], true);

    let (_, body) = call(&state, "GET", "/api/v1/notifications/inbox/").await;
    assert_eq!(body["unread"], 0);
}

#[tokio::test]
async fn disabling_in_app_delivery_skips_the_row() {
    let state = state().await;
    set_preference(&state, false).await;
    let pool = state.identity_pool.as_ref().unwrap();
    let recorded = inbox_api::record(
        pool,
        inbox_api::Notice {
            tenant_id: "tenant-a",
            project_id: None,
            user_id: 1,
            kind: "task.failed",
            title: "quiet",
            body: "",
            link: "/workflows",
        },
    )
    .await
    .unwrap();
    assert!(!recorded);
    let (_, body) = call(&state, "GET", "/api/v1/notifications/inbox/").await;
    assert_eq!(body["unread"], 0);
}

#[tokio::test]
async fn marking_everything_read_is_idempotent() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    for title in ["one", "two"] {
        inbox_api::record(
            pool,
            inbox_api::Notice {
                tenant_id: "t",
                project_id: None,
                user_id: 1,
                kind: "task.failed",
                title,
                body: "",
                link: "/w",
            },
        )
        .await
        .unwrap();
    }
    let (status, body) = call(&state, "POST", "/api/v1/notifications/inbox/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["marked"], 2);
    let (_, body) = call(&state, "GET", "/api/v1/notifications/inbox/").await;
    assert_eq!(body["unread"], 0);
}
