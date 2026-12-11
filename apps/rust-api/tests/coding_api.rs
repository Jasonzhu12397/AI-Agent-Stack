use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const SESSION: &str = "coding-session";
const TENANT: &str = "coding-tenant";
const PROJECT: &str = "coding-project";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-coding-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let config = Config::for_test("127.0.0.1:0".into(), url, None);
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.clone().expect("identity pool");
    sqlx::query(
        "INSERT INTO platform_users (id, username, email, is_staff, is_active) \
         VALUES (1, 'coder', 'coder@example.com', 0, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let hash = session_token_hash(SESSION);
    sqlx::query(
        "INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) \
         VALUES (?, 1, datetime('now', '+1 day'), datetime('now'))",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO platform_session_activity (token_hash, user_id, created_at, last_activity) \
         VALUES (?, 1, datetime('now'), datetime('now'))",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) \
         VALUES (?, 'Coding Tenant', 'coding-tenant', datetime('now'))",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('coding-membership', ?, 1, 'owner', datetime('now'))",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_project (id, name, slug, tenant_id, created_at) \
         VALUES (?, 'Coding Project', 'coding-project', ?, datetime('now'))",
    )
    .bind(PROJECT)
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    state
}

async fn request(
    state: &AppState,
    method: &str,
    path: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(
            "cookie",
            format!("sessionid={SESSION}; csrftoken=0123456789abcdef0123456789abcdef"),
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        );
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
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

#[tokio::test]
async fn coding_run_lifecycle_claims_logs_and_completes() {
    let state = state().await;
    let (status, repository) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/"),
        Some(json!({
            "name": "AI Agent Stack",
            "remote_url": "https://github.com/Jasonzhu12397/AI-Agent-Stack.git",
            "default_branch": "main"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let repository_id = repository["id"].as_str().unwrap().to_string();
    let runner_token = repository["runner_token"].as_str().unwrap().to_string();
    assert!(runner_token.starts_with("cw_"));

    let (status, run) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/runs/"),
        Some(json!({
            "repository_id": repository_id,
            "objective": "Replace Qoderwork with the internal coding workbench."
        })),
        &[("idempotency-key", "coding-run-1")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let run_id = run["id"].as_str().unwrap().to_string();
    assert_eq!(run["status"], "queued");

    let claim = Request::builder()
        .method("POST")
        .uri("/api/v1/coding/runner/claim/")
        .header("x-coding-runner-token", &runner_token)
        .header("x-coding-runner-id", "pi-agent")
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(claim).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let claim: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(claim["run"]["status"], "running");
    assert_eq!(claim["run"]["runner_id"], "pi-agent");
    assert_eq!(
        claim["repository"]["remote_url"],
        "https://github.com/Jasonzhu12397/AI-Agent-Stack.git"
    );

    let (status, _) = request_raw_with_token(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/events/"),
        Some(json!({"level": "info", "message": "Tests started."})),
        &runner_token,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, completed) = request_raw_with_token(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/complete/"),
        Some(json!({
            "status": "succeeded",
            "diff": "diff --git a/a b/a",
            "test_report": "cargo test: 564 passed",
            "commit_sha": "d62913a1",
            "pull_request_url": "https://github.com/Jasonzhu12397/AI-Agent-Stack/pull/1"
        })),
        &runner_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(completed["status"], "succeeded");
    assert_eq!(completed["commit_sha"], "d62913a1");

    let (status, events) = request(
        &state,
        "GET",
        &format!("/api/v1/coding/runs/{run_id}/events/"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(events["count"], 3);
    assert_eq!(events["results"][1]["message"], "Tests started.");

    let (status, fetched) = request(
        &state,
        "GET",
        &format!("/api/v1/coding/runs/{run_id}/"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["status"], "succeeded");
    assert_eq!(fetched["review_status"], "pending");

    let (status, reviewed) = request(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/review/"),
        Some(json!({"decision": "approve", "note": "Tests and diff reviewed."})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reviewed["review_status"], "approved");
    assert_eq!(reviewed["review_note"], "Tests and diff reviewed.");

    let (status, _) = request(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/review/"),
        Some(json!({"decision": "reject"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, listed) = request(
        &state,
        "GET",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/runs/"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["results"][0]["diff"], "");
    assert_eq!(listed["results"][0]["review_status"], "approved");
}

async fn claim_and_complete(
    state: &AppState,
    token: &str,
    run_id: &str,
    status: &str,
) -> (StatusCode, Value) {
    let claim = Request::builder()
        .method("POST")
        .uri("/api/v1/coding/runner/claim/")
        .header("x-coding-runner-token", token)
        .header("x-coding-runner-id", "pi-agent")
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(claim).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    request_raw_with_token(
        state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/complete/"),
        Some(json!({
            "status": status,
            "diff": "diff --git a/a b/a",
            "test_report": "cargo test: failed",
            "error": if status == "failed" { "test failed" } else { "" }
        })),
        token,
    )
    .await
}

#[tokio::test]
async fn a_rejected_run_can_be_retried_once() {
    let state = state().await;
    let (status, repository) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/"),
        Some(json!({
            "name": "Retryable",
            "remote_url": "https://github.com/example/retryable.git"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let repository_id = repository["id"].as_str().unwrap().to_string();
    let token = repository["runner_token"].as_str().unwrap().to_string();
    let path = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/runs/");
    let (status, run) = request(
        &state,
        "POST",
        &path,
        Some(json!({"repository_id": repository_id, "objective": "Retry me."})),
        &[("idempotency-key", "retry-source")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let run_id = run["id"].as_str().unwrap().to_string();
    let (status, completed) = claim_and_complete(&state, &token, &run_id, "failed").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(completed["status"], "failed");

    let (status, retried) = request(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/retry/"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(retried["status"], "queued");
    assert_eq!(retried["retry_of"], run_id);
    assert_eq!(retried["objective"], "Retry me.");

    let (status, again) = request(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/retry/"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["id"], retried["id"]);
}

#[tokio::test]
async fn a_rejected_run_is_retryable_but_approved_run_is_not() {
    let state = state().await;
    let (status, repository) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/"),
        Some(json!({
            "name": "Review",
            "remote_url": "https://github.com/example/review.git"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let repository_id = repository["id"].as_str().unwrap().to_string();
    let token = repository["runner_token"].as_str().unwrap().to_string();
    let path = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/runs/");
    let (status, run) = request(
        &state,
        "POST",
        &path,
        Some(json!({"repository_id": repository_id, "objective": "Review me."})),
        &[("idempotency-key", "review-source")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let run_id = run["id"].as_str().unwrap().to_string();
    let (status, _) = claim_and_complete(&state, &token, &run_id, "succeeded").await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = request(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/retry/"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, reviewed) = request(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/review/"),
        Some(json!({"decision": "reject", "note": "Regenerate the migration."})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reviewed["review_status"], "rejected");

    let (status, retried) = request(
        &state,
        "POST",
        &format!("/api/v1/coding/runs/{run_id}/retry/"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(retried["retry_of"], run_id);
}

async fn request_raw_with_token(
    state: &AppState,
    method: &str,
    path: &str,
    body: Option<Value>,
    token: &str,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header("x-coding-runner-token", token)
        .header("x-coding-runner-id", "pi-agent");
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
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

#[tokio::test]
async fn runner_token_is_required_and_scoped_to_its_repository() {
    let state = state().await;
    let (status, first) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/"),
        Some(json!({
            "name": "First",
            "remote_url": "https://github.com/example/first.git"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let first_id = first["id"].as_str().unwrap().to_string();
    let _first_token = first["runner_token"].as_str().unwrap().to_string();
    let (status, second) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/"),
        Some(json!({
            "name": "Second",
            "remote_url": "https://github.com/example/second.git"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let second_token = second["runner_token"].as_str().unwrap().to_string();
    let second_id = second["id"].as_str().unwrap().to_string();

    let (status, _) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/runs/"),
        Some(json!({
            "repository_id": first_id,
            "objective": "Work on the first repository."
        })),
        &[("idempotency-key", "scoped-run")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let claim = Request::builder()
        .method("POST")
        .uri("/api/v1/coding/runner/claim/")
        .header("x-coding-runner-token", &second_token)
        .header("x-coding-runner-id", "second-runner")
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(claim).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let claim = Request::builder()
        .method("POST")
        .uri("/api/v1/coding/runner/claim/")
        .header("x-coding-runner-token", "cw_wrong")
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(claim).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(second_id.len(), 36);
}

#[tokio::test]
async fn repository_url_and_idempotency_are_validated() {
    let state = state().await;
    let (status, _) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/"),
        Some(json!({
            "name": "Insecure",
            "remote_url": "http://example.com/repo.git"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, repository) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/"),
        Some(json!({
            "name": "Stable",
            "remote_url": "https://github.com/example/stable.git"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let repository_id = repository["id"].as_str().unwrap().to_string();

    let path = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/runs/");
    let (status, _) = request(
        &state,
        "POST",
        &path,
        Some(json!({"repository_id": repository_id, "objective": "One."})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, first) = request(
        &state,
        "POST",
        &path,
        Some(json!({"repository_id": repository_id, "objective": "One."})),
        &[("idempotency-key", "same-key")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, repeated) = request(
        &state,
        "POST",
        &path,
        Some(json!({"repository_id": repository_id, "objective": "One."})),
        &[("idempotency-key", "same-key")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["id"], repeated["id"]);
    let (status, _) = request(
        &state,
        "POST",
        &path,
        Some(json!({"repository_id": repository_id, "objective": "Different."})),
        &[("idempotency-key", "same-key")],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn rotating_the_runner_token_revokes_the_previous_runner() {
    let state = state().await;
    let (status, repository) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/"),
        Some(json!({
            "name": "Rotating",
            "remote_url": "https://github.com/example/rotating.git"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let repository_id = repository["id"].as_str().unwrap().to_string();
    let old_token = repository["runner_token"].as_str().unwrap().to_string();
    request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/runs/"),
        Some(json!({
            "repository_id": repository_id,
            "objective": "Rotate the token."
        })),
        &[("idempotency-key", "rotate-run")],
    )
    .await;

    let (status, rotated) = request(
        &state,
        "POST",
        &format!(
            "/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/repositories/{repository_id}/rotate-token/"
        ),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let new_token = rotated["runner_token"].as_str().unwrap().to_string();
    assert_ne!(old_token, new_token);

    let claim = Request::builder()
        .method("POST")
        .uri("/api/v1/coding/runner/claim/")
        .header("x-coding-runner-token", &old_token)
        .header("x-coding-runner-id", "old-runner")
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(claim).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let claim = Request::builder()
        .method("POST")
        .uri("/api/v1/coding/runner/claim/")
        .header("x-coding-runner-token", &new_token)
        .header("x-coding-runner-id", "new-runner")
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(claim).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}
