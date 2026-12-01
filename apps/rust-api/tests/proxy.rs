use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-proxy-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        url,
        Some("test-secret".into()),
    ))
    .unwrap()
}

#[tokio::test]
async fn native_edge_info_is_served_without_an_upstream() {
    let app = router(state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/edge/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["service"], "rust-api");
}

#[tokio::test]
async fn readiness_reports_native_identity() {
    let app = router(state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/health/ready")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["status"], "ready");
    // The studio prints the engine name, so the probe has to name the dialect
    // it actually opened instead of assuming PostgreSQL.
    assert_eq!(body["database"], "ok");
    assert_eq!(body["database_dialect"], "sqlite");
}

#[tokio::test]
async fn api_root_matches_the_legacy_shape() {
    let app = router(state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["name"], "AI Agent Stack API");
    assert!(body["version"]
        .as_str()
        .is_some_and(|value| !value.is_empty()));
}

#[tokio::test]
async fn metrics_are_scrapable_without_a_session() {
    let app = router(state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("ai_agent_stack_http_requests_total"));
    assert!(text.contains("ai_agent_stack_http_request_duration_milliseconds_mean"));
}
