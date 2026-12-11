use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

async fn state() -> AppState {
    let path =
        std::env::temp_dir().join(format!("rust-csrf-guard-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    sqlx::any::install_default_drivers();
    let url = format!("sqlite://{}", path.display());
    let config = Config::for_test("127.0.0.1:0".into(), url, Some("secret".to_string()));
    AppState::new(config).unwrap()
}

async fn post(state: &AppState, csrf: Option<&str>) -> StatusCode {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/v1/tenants/tenant/projects/project/workflows/")
        .header(
            "cookie",
            format!("sessionid={}; csrftoken={}", "s".repeat(32), "a".repeat(32)),
        )
        .header("content-type", "application/json");
    if let Some(token) = csrf {
        builder = builder.header("x-csrftoken", token);
    }
    let response = router(state.clone())
        .oneshot(builder.body(Body::from("{}")).unwrap())
        .await
        .unwrap();
    response.status()
}

#[tokio::test]
async fn a_cookie_session_write_without_the_header_is_refused() {
    let state = state().await;
    assert_eq!(post(&state, None).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_valid_masked_token_passes_the_guard() {
    let state = state().await;
    let secret = "a".repeat(32);
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/auth/csrf/")
        .header("cookie", format!("csrftoken={secret}"))
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let token = value["csrf_token"].as_str().unwrap();
    let builder = Request::builder()
        .method("POST")
        .uri("/api/v1/tenants/tenant/projects/project/workflows/")
        .header(
            "cookie",
            format!("sessionid={}; csrftoken={secret}", "s".repeat(32)),
        )
        .header("x-csrftoken", token)
        .header("content-type", "application/json");
    let status = router(state)
        .oneshot(builder.body(Body::from("{}")).unwrap())
        .await
        .unwrap()
        .status();
    assert_ne!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_bearer_write_without_a_session_cookie_is_not_a_csrf_candidate() {
    let state = state().await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/coding/runner/claim/")
        .header("authorization", "Bearer cw_token")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_ne!(response.status(), StatusCode::FORBIDDEN);
}
