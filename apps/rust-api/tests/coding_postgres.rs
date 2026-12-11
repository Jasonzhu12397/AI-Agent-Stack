//! Exercises the coding workbench against PostgreSQL, where timestamp binds
//! must be cast instead of relying on SQLite's text affinity.

use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};
use tower::ServiceExt;

const SESSION: &str = "coding-postgres-session";
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const PROJECT: &str = "22222222-2222-2222-2222-222222222222";

fn database_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    if !url.starts_with("postgres") {
        return None;
    }
    Some(url)
}

async fn scoped_url(url: &str, schema: &str) -> String {
    sqlx::any::install_default_drivers();
    let admin = AnyPool::connect(url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}options=-c%20search_path%3D{schema}")
}

async fn state(url: String) -> AppState {
    let config = Config::for_test("127.0.0.1:0".into(), url, None);
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.clone().expect("identity pool");
    sqlx::query(
        "INSERT INTO platform_users (id, username, email, is_staff, is_active) \
         VALUES (1, 'coder', 'coder@example.com', FALSE, TRUE)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let hash = session_token_hash(SESSION);
    sqlx::query(
        "INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) \
         VALUES (?, 1, NOW() + INTERVAL '1 day', NOW())",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO platform_session_activity (token_hash, user_id, created_at, last_activity) \
         VALUES (?, 1, NOW(), NOW())",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) \
         VALUES (?, 'Coding Tenant', 'coding-tenant', NOW())",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('coding-membership', ?, 1, 'owner', NOW())",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_project (id, name, slug, tenant_id, created_at) \
         VALUES (?, 'Coding Project', 'coding-project', ?, NOW())",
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
async fn coding_lifecycle_writes_timestamptz_on_postgres() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::ERROR)
        .try_init();
    let Some(url) = database_url() else {
        return;
    };
    let schema = format!("coding_{}", uuid::Uuid::new_v4().simple());
    let state = state(scoped_url(&url, &schema).await).await;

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
    assert_eq!(status, StatusCode::CREATED, "{repository}");
    let repository_id = repository["id"].as_str().unwrap().to_string();
    let runner_token = repository["runner_token"].as_str().unwrap().to_string();

    let (status, run) = request(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/coding/runs/"),
        Some(json!({
            "repository_id": repository_id,
            "objective": "Verify timestamptz writes on PostgreSQL."
        })),
        &[("idempotency-key", "coding-postgres-1")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{run}");
    let run_id = run["id"].as_str().unwrap().to_string();

    let claim = Request::builder()
        .method("POST")
        .uri("/api/v1/coding/runner/claim/")
        .header("x-coding-runner-token", &runner_token)
        .header("x-coding-runner-id", "pi-agent")
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(claim).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let claim: Value = serde_json::from_slice(&bytes).unwrap();
    let run_id = claim["run"]["id"].as_str().unwrap_or(&run_id).to_string();
    assert_eq!(claim["run"]["status"], "running", "{claim}");

    let event = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/coding/runs/{run_id}/events/"))
        .header("x-coding-runner-token", &runner_token)
        .header("x-coding-runner-id", "pi-agent")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"level": "info", "message": "postgres timestamp check"}).to_string(),
        ))
        .unwrap();
    let response = router(state.clone()).oneshot(event).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let pool = state.identity_pool.as_ref().unwrap();
    let row = sqlx::query(
        "SELECT CAST(created_at AS TEXT) AS created_at FROM core_codingrunevent \
         WHERE run_id = ? ORDER BY sequence DESC LIMIT 1",
    )
    .bind(&run_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!row.get::<String, _>("created_at").is_empty());
}
