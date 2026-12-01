use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::path::PathBuf;
use tower::ServiceExt;

/// Builds a throwaway bundle that looks like `apps/web-studio/dist`.
fn bundle() -> PathBuf {
    let root = std::env::temp_dir().join(format!("static-bundle-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("assets")).unwrap();
    std::fs::write(
        root.join("index.html"),
        "<!doctype html><title>Studio</title>",
    )
    .unwrap();
    std::fs::write(root.join("assets/app-abc123.js"), "console.log('studio')").unwrap();
    std::fs::write(root.join("assets/app-abc123.css"), ".studio{}").unwrap();
    root
}

fn state(root: PathBuf) -> AppState {
    let mut config = Config::for_test("127.0.0.1:0".into(), "sqlite::memory:".into(), None);
    config.static_dir = Some(root.to_string_lossy().to_string());
    AppState::new(config).unwrap()
}

async fn get(state: &AppState, uri: &str) -> (StatusCode, String, String, String) {
    let response = router(state.clone())
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let cache = response
        .headers()
        .get(axum::http::header::CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    (
        status,
        content_type,
        cache,
        String::from_utf8_lossy(&body).to_string(),
    )
}

#[tokio::test]
async fn serves_the_built_studio_and_keeps_the_api_json_shaped() {
    let root = bundle();
    let state = state(root.clone());

    let (status, content_type, cache, body) = get(&state, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert_eq!(cache, "no-cache");
    assert!(body.contains("Studio"));

    // A client-side route must hand back the entry document, not a 404 page
    // rendered by the API.
    let (status, content_type, _, body) = get(&state, "/scheduled").await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/html"));
    assert!(body.contains("Studio"));

    let (status, content_type, cache, body) = get(&state, "/assets/app-abc123.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        content_type.starts_with("text/javascript"),
        "{content_type}"
    );
    assert_eq!(cache, "public, max-age=31536000, immutable");
    assert!(body.contains("console.log"));

    let (status, content_type, cache, _) = get(&state, "/assets/app-abc123.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/css"));
    assert_eq!(cache, "public, max-age=31536000, immutable");

    // Unknown API paths keep the JSON 404 contract even with a bundle mounted.
    let (status, content_type, _, body) = get(&state, "/api/v1/does-not-exist/").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    assert!(body.contains("ROUTE_NOT_IMPLEMENTED"), "{body}");

    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test]
async fn a_missing_bundle_reports_itself_instead_of_failing_silently() {
    let root = std::env::temp_dir().join(format!("static-empty-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let state = state(root.clone());

    let (status, content_type, _, body) = get(&state, "/").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(content_type.starts_with("application/json"));
    assert!(body.contains("STATIC_BUNDLE_MISSING"), "{body}");

    std::fs::remove_dir_all(&root).ok();
}
