use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-mcp-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE auth_user (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL, email VARCHAR(254) NOT NULL, is_staff INTEGER NOT NULL, is_active INTEGER NOT NULL)",

        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",

        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type VARCHAR(32) NOT NULL, credential_hash TEXT NOT NULL, PRIMARY KEY (user_id, credential_type))",

        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL)",
        "CREATE TABLE core_projectmembership (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_task (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, task_type VARCHAR(120) NOT NULL, payload TEXT NOT NULL, result TEXT, error TEXT, status VARCHAR(24) NOT NULL, idempotency_key VARCHAR(128) NOT NULL, attempts INTEGER NOT NULL, max_attempts INTEGER NOT NULL, available_at DATETIME NOT NULL, lease_owner VARCHAR(120), lease_token TEXT, lease_expires_at DATETIME, heartbeat_at DATETIME, cancel_requested_at DATETIME, started_at DATETIME, finished_at DATETIME, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, UNIQUE (tenant_id, idempotency_key))",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 0, 1)").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('m1', 'tenant', 1, 'owner', datetime('now'))").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id) VALUES ('project', 'tenant')")
        .execute(&pool)
        .await
        .unwrap();
    let session = session_token_hash("session-1");
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(session).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (2, 'bob', 'bob@example.com', 0, 1)").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('m2', 'tenant', 2, 'viewer', datetime('now'))").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES ('pm2', 'project', 2, 'viewer', datetime('now'))").execute(&pool).await.unwrap();
    let viewer = session_token_hash("viewer-session");
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 2, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(viewer).execute(&pool).await.unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some("secret".to_string()));
    AppState::new(config).unwrap()
}

async fn rpc(state: &AppState, payload: Value) -> (StatusCode, Value) {
    rpc_as(state, "session-1", payload).await
}

async fn rpc_as(state: &AppState, session: &str, payload: Value) -> (StatusCode, Value) {
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/tenants/tenant/projects/project/mcp/")
                .header(
                    "cookie",
                    format!("sessionid={session}; csrftoken=0123456789abcdef0123456789abcdef"),
                )
                .header(
                    "x-csrftoken",
                    format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
                )
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn initializes_and_lists_tools() {
    let state = state().await;
    let (status, body) = rpc(&state, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["serverInfo"]["name"], "ai-agent-stack");
    let (status, body) = rpc(
        &state,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 9);
}

#[tokio::test]
async fn creates_and_lists_task_through_mcp() {
    let state = state().await;
    let (status, body) = rpc(&state, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "platform_create_task", "arguments": {"task_type": "demo.echo", "payload": {"message": "hi"}, "idempotency_key": "mcp-key-1"}}})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let structured = &body["result"]["structuredContent"];
    assert_eq!(structured["created"], true, "{body}");
    assert_eq!(structured["task"]["status"], "queued");
    let (status, body) = rpc(&state, json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "platform_list_tasks", "arguments": {"limit": 10}}})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["result"]["structuredContent"]["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (_, body) = rpc(&state, json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "platform_get_task", "arguments": {"task_id": structured["task"]["id"]}}})).await;
    assert_eq!(
        body["result"]["structuredContent"]["task"]["payload"]["message"],
        "hi"
    );
}

#[tokio::test]
async fn accepts_a_single_request_batch() {
    let state = state().await;
    let (status, body) = rpc(
        &state,
        json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let responses = body.as_array().unwrap();
    assert_eq!(responses.len(), 1, "{body}");
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"], json!({}));
}

#[tokio::test]
async fn read_only_project_viewers_cannot_use_the_mcp_endpoint() {
    let state = state().await;
    let payload = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list"});
    let (status, body) = rpc_as(&state, "viewer-session", payload.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = rpc_as(&state, "session-1", payload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 9);
}

#[tokio::test]
async fn batch_requests_return_one_response_per_request_and_skip_notifications() {
    let state = state().await;
    let (status, body) = rpc(
        &state,
        json!([
            {"jsonrpc": "2.0", "id": 11, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 12, "method": "tools/list"}
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let responses = body.as_array().unwrap();
    assert_eq!(responses.len(), 2, "{body}");
    assert_eq!(responses[0]["id"], 11);
    assert_eq!(responses[1]["id"], 12);
    assert!(responses.iter().all(|item| item.get("error").is_none()));
}

#[tokio::test]
async fn empty_or_oversized_batches_are_rejected() {
    let state = state().await;
    let (status, body) = rpc(&state, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], -32600);

    let oversized = (0..51)
        .map(|index| json!({"jsonrpc": "2.0", "id": index, "method": "ping"}))
        .collect::<Vec<_>>();
    let (status, body) = rpc(&state, Value::Array(oversized)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], -32600);
}

#[tokio::test]
async fn batch_isolates_a_bad_member_while_others_succeed() {
    let state = state().await;
    let (status, body) = rpc(
        &state,
        json!([
            {"jsonrpc": "2.0", "id": 21, "method": "ping"},
            {"jsonrpc": "2.0", "id": 22, "method": "not-a-method"},
            7
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let responses = body.as_array().unwrap();
    assert_eq!(responses.len(), 3, "{body}");
    assert_eq!(responses[0]["id"], 21);
    assert_eq!(responses[1]["id"], 22);
    assert_eq!(responses[1]["error"]["code"], -32601);
    assert_eq!(responses[2]["error"]["code"], -32600);
}

#[tokio::test]
async fn delegates_through_mcp_and_reports_no_registered_agent() {
    let state = state().await;
    let (status, body) = rpc(
        &state,
        json!({"jsonrpc": "2.0", "id": 31, "method": "tools/call", "params": {"name": "platform_delegate_external_agent", "arguments": {"prompt": "hello", "idempotency_key": "mcp-delegate-1"}}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], -32000, "{body}");
    assert_eq!(body["error"]["data"]["code"], "NO_EXTERNAL_AGENT", "{body}");
}

#[tokio::test]
async fn delegate_requires_prompt_and_idempotency_key() {
    let state = state().await;
    let (status, body) = rpc(
        &state,
        json!({"jsonrpc": "2.0", "id": 32, "method": "tools/call", "params": {"name": "platform_delegate_external_agent", "arguments": {"idempotency_key": "k"}}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], -32602, "{body}");
}
